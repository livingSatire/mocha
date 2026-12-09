//! Search & replace, in-file and across the project. Plain substring by
//! default; optional regex mode (Alt+R in the search panel) with `$1`-style
//! capture expansion in replacements. All in-file offsets are char indices.
//! Replace-all in the editor is a single undo group.

use std::io;
use std::path::{Path, PathBuf};

use ropey::Rope;

use crate::backup;
use crate::editor::Editor;
use crate::finder;
use crate::history::Edit;

#[derive(Debug, Clone, PartialEq)]
pub struct TextMatch {
    pub start: usize, // char offset
    pub end: usize,   // char offset, exclusive
    pub line: usize,  // 0-based
}

#[derive(Debug, Clone)]
pub struct ProjectMatch {
    pub path: PathBuf,
    pub line_no: usize, // 0-based
    pub col: usize,     // char column
    pub line_text: String,
}

fn byte_to_char(text: &str, byte_idx: usize) -> usize {
    text[..byte_idx.min(text.len())].chars().count()
}

/// Compute matches plus their replacement strings for `text`.
/// Returns (matches with char offsets/lines, replacement per match).
pub fn compute_matches(
    text: &str,
    query: &str,
    replacement: &str,
    use_regex: bool,
) -> (Vec<TextMatch>, Vec<String>) {
    if query.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut matches = Vec::new();
    let mut replacements = Vec::new();
    if use_regex {
        let Ok(re) = regex::Regex::new(query) else {
            return (Vec::new(), Vec::new());
        };
        for caps in re.captures_iter(text) {
            let m = caps.get(0).unwrap();
            let mut dst = String::new();
            caps.expand(replacement, &mut dst);
            matches.push(TextMatch {
                start: byte_to_char(text, m.start()),
                end: byte_to_char(text, m.end()),
                line: text[..m.start()].matches('\n').count(),
            });
            replacements.push(dst);
        }
        return (matches, replacements);
    }
    let hay: Vec<char> = text.chars().collect();
    let needle: Vec<char> = query.chars().collect();
    if needle.is_empty() || needle.len() > hay.len() {
        return (Vec::new(), Vec::new());
    }
    let mut i = 0usize;
    let mut line = 0usize;
    // track line numbers incrementally as i advances
    let mut line_at = vec![0usize; hay.len() + 1];
    for (idx, &c) in hay.iter().enumerate() {
        line_at[idx] = line;
        if c == '\n' {
            line += 1;
        }
    }
    line_at[hay.len()] = line;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == needle[..] {
            matches.push(TextMatch {
                start: i,
                end: i + needle.len(),
                line: line_at[i],
            });
            replacements.push(replacement.to_string());
            i += needle.len().max(1);
        } else {
            i += 1;
        }
    }
    (matches, replacements)
}

pub fn find_all(rope: &Rope, query: &str, use_regex: bool) -> Vec<TextMatch> {
    let text = rope.slice(..).to_string();
    compute_matches(&text, query, "", use_regex).0
}

/// Index of the next match at/after `from` (first whose end is past
/// `from`), wrapping to the first match.
pub fn next_match_index(matches: &[TextMatch], from: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    matches
        .iter()
        .position(|m| m.end > from)
        .or(Some(0))
}

/// Index of the previous match strictly before `from`, wrapping.
pub fn prev_match_index(matches: &[TextMatch], from: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    matches
        .iter()
        .rposition(|m| m.start < from)
        .or(Some(matches.len() - 1))
}

pub fn search_project(root: &Path, query: &str, use_regex: bool) -> Vec<ProjectMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let re = if use_regex {
        match regex::Regex::new(query) {
            Ok(r) => Some(r),
            Err(_) => return Vec::new(),
        }
    } else {
        None
    };
    let mut out = Vec::new();
    for path in finder::collect_files(root) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        // skip binary files (NUL in the first chunk)
        let probe = &bytes[..bytes.len().min(8192)];
        if probe.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (line_no, line) in text.lines().enumerate() {
            let col = if let Some(re) = &re {
                re.find(line).map(|m| byte_to_char(line, m.start()))
            } else {
                line.find(query).map(|b| byte_to_char(line, b))
            };
            if let Some(col) = col {
                out.push(ProjectMatch {
                    path: path.clone(),
                    line_no,
                    col,
                    line_text: line.to_string(),
                });
                if out.len() >= 1000 {
                    return out;
                }
            }
        }
    }
    out
}

/// Replace every match in the editor as a single undo group.
/// Returns the number of replacements.
pub fn replace_all_in_editor(
    editor: &mut Editor,
    query: &str,
    replacement: &str,
    use_regex: bool,
) -> usize {
    let text = editor.buffer().to_string_all();
    let (matches, replacements) = compute_matches(&text, query, replacement, use_regex);
    if matches.is_empty() {
        return 0;
    }
    // Char offsets must never be used to slice a String by bytes on
    // multibyte text; rebuild the removed strings from a char vec.
    let chars: Vec<char> = text.chars().collect();
    let mut edits = Vec::with_capacity(matches.len());
    for (m, repl) in matches.iter().zip(replacements.iter()).rev() {
        edits.push(Edit {
            start: m.start,
            removed: chars[m.start..m.end].iter().collect(),
            inserted: repl.clone(),
        });
    }
    let cursor_after = matches
        .first()
        .map(|m| m.start + replacements[0].chars().count())
        .unwrap_or(0);
    editor.apply_edits_group(edits, cursor_after);
    matches.len()
}

/// Replace every match in a file on disk (backing up the original into the
/// state dir first). Returns the replacement count.
pub fn replace_in_file_on_disk(
    path: &Path,
    state_dir: &Path,
    query: &str,
    replacement: &str,
    use_regex: bool,
) -> io::Result<usize> {
    let text = std::fs::read_to_string(path)?;
    let (matches, replacements) = compute_matches(&text, query, replacement, use_regex);
    if matches.is_empty() {
        return Ok(0);
    }
    backup::write_backup(state_dir, path, &text)?;
    let mut chars: Vec<char> = text.chars().collect();
    // apply back-to-front so earlier offsets stay valid
    let mut pairs: Vec<(usize, usize, String)> = matches
        .iter()
        .zip(replacements.iter())
        .map(|(m, r)| (m.start, m.end, r.clone()))
        .collect();
    pairs.reverse();
    for (s, e, repl) in pairs {
        let tail: Vec<char> = chars.drain(e..).collect();
        chars.truncate(s);
        chars.extend(repl.chars());
        chars.extend(tail);
    }
    let new_text: String = chars.into_iter().collect();
    let tmp = path.with_extension("mocha-replace-tmp");
    std::fs::write(&tmp, &new_text)?;
    std::fs::rename(&tmp, path)?;
    Ok(matches.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Buffer;

    #[test]
    fn plain_find_non_overlapping() {
        let rope = Rope::from_str("aaa aaa");
        let m = find_all(&rope, "aa", false);
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].start, m[0].end), (0, 2));
        assert_eq!((m[1].start, m[1].end), (4, 6));
        assert!(find_all(&rope, "", false).is_empty());
    }

    #[test]
    fn next_prev_wrap() {
        let rope = Rope::from_str("x x x");
        let m = find_all(&rope, "x", false);
        assert_eq!(next_match_index(&m, 0), Some(0));
        assert_eq!(next_match_index(&m, 3), Some(2));
        assert_eq!(next_match_index(&m, 99), Some(0));
        assert_eq!(prev_match_index(&m, 0), Some(2));
        assert_eq!(prev_match_index(&m, 3), Some(1));
    }

    #[test]
    fn replace_all_single_undo() {
        let mut e = Editor::new(Buffer::from_text(None, "one two one".to_string()));
        let n = replace_all_in_editor(&mut e, "one", "1", false);
        assert_eq!(n, 2);
        assert_eq!(e.buffer().to_string_all(), "1 two 1");
        e.undo(); // one group undoes both
        assert_eq!(e.buffer().to_string_all(), "one two one");
    }

    #[test]
    fn replace_all_multibyte_safe() {
        let mut e = Editor::new(Buffer::from_text(None, "あ い あ".to_string()));
        let n = replace_all_in_editor(&mut e, "あ", "x", false);
        assert_eq!(n, 2);
        assert_eq!(e.buffer().to_string_all(), "x い x");
    }

    #[test]
    fn regex_capture_expansion() {
        let mut e = Editor::new(Buffer::from_text(None, "foo-1 bar-2".to_string()));
        let n = replace_all_in_editor(&mut e, r"([a-z]+)-([0-9])", "$2$1", true);
        assert_eq!(n, 2);
        assert_eq!(e.buffer().to_string_all(), "1foo 2bar");
    }

    #[test]
    fn project_search_skips_binary() {
        let root = std::env::temp_dir().join(format!("mocha-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "hello\nworld hello\n").unwrap();
        std::fs::write(root.join("b.bin"), [0u8, 1, 2]).unwrap();
        let hits = search_project(&root, "hello", false);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].line_no, 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
