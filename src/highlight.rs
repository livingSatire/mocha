//! Syntax highlighting with tree-sitter: Rust, Bash, and Markdown grammars.
//! Highlight queries come from the grammar crates themselves; capture names
//! are mapped to colours through `Theme::capture_color`, so the mapping is
//! fully configurable via the theme/config.
//!
//! The Bash grammar also serves POSIX shell (`.sh` files and `sh`
//! shebangs). Difference to be aware of: tree-sitter's bash grammar accepts
//! bashisms in those files instead of enforcing POSIX mode, and `sh`-specific
//! constructs highlight like bash. Highlighting is purely cosmetic, so this
//! has no semantic effect — recorded here and in the README.

use std::collections::HashMap;
use std::path::Path;

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ropey::Rope;
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

use crate::editor::char_display_width;
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageKind {
    Rust,
    Bash,
    Markdown,
    Plain,
}

pub fn detect_language(path: Option<&Path>, first_line: &str) -> LanguageKind {
    if let Some(kind) = shebang_language(first_line) {
        return kind;
    }
    match path
        .and_then(|p| p.extension())
        .map(|e| e.to_string_lossy().to_lowercase())
        .as_deref()
    {
        Some("rs") => LanguageKind::Rust,
        Some("md") | Some("markdown") => LanguageKind::Markdown,
        Some("sh") | Some("bash") | Some("zsh") => LanguageKind::Bash,
        _ => LanguageKind::Plain,
    }
}

fn shebang_language(first_line: &str) -> Option<LanguageKind> {
    let rest = first_line.strip_prefix("#!")?;
    let mut parts = rest.split_whitespace();
    let first = parts.next()?;
    let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let mut prog = base(first);
    if prog == "env" {
        // `#!/usr/bin/env bash`, possibly with flags/assignments
        prog = parts
            .find(|p| !p.starts_with('-') && !p.contains('='))
            .map(base)?;
    }
    match prog.as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" => Some(LanguageKind::Bash),
        _ => None,
    }
}

fn language_and_query(kind: LanguageKind) -> Option<(Language, &'static str)> {
    match kind {
        LanguageKind::Rust => Some((
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::HIGHLIGHTS_QUERY,
        )),
        LanguageKind::Bash => Some((
            tree_sitter_bash::LANGUAGE.into(),
            tree_sitter_bash::HIGHLIGHT_QUERY,
        )),
        LanguageKind::Markdown => Some((
            tree_sitter_md::LANGUAGE.into(),
            tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
        )),
        LanguageKind::Plain => None,
    }
}

pub struct Highlighter {
    parser: Parser,
    compiled: HashMap<LanguageKind, (Language, Query)>,
    pub last_error: Option<String>,
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl Highlighter {
    pub fn new() -> Self {
        Self {
            parser: Parser::new(),
            compiled: HashMap::new(),
            last_error: None,
        }
    }

    fn ensure_compiled(&mut self, kind: LanguageKind) -> bool {
        if self.compiled.contains_key(&kind) {
            return true;
        }
        let Some((lang, src)) = language_and_query(kind) else {
            return false;
        };
        match Query::new(&lang, src) {
            Ok(query) => {
                self.compiled.insert(kind, (lang, query));
                true
            }
            Err(e) => {
                self.last_error = Some(format!("highlight query failed: {e:?}"));
                false
            }
        }
    }

    /// Highlight lines `first_line..first_line+count` of `rope`.
    /// Tabs are expanded to spaces here so ratatui rendering and cursor
    /// columns agree with `Editor::display_col_of_offset`.
    pub fn highlight_lines(
        &mut self,
        rope: &Rope,
        path: Option<&Path>,
        first_line: usize,
        count: usize,
        tab_width: usize,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let total_lines = rope.len_lines().max(1);
        let first_text = if total_lines > 0 {
            line_text(rope, 0)
        } else {
            String::new()
        };
        let kind = detect_language(path, &first_text);
        let text = rope.slice(..).to_string();
        // (byte_start, byte_end, capture_name)
        let mut captures: Vec<(usize, usize, String)> = Vec::new();
        if kind != LanguageKind::Plain && self.ensure_compiled(kind) {
            // Disjoint field borrows: cache (immutable) + parser (mutable).
            if let Some((lang, query)) = self.compiled.get(&kind) {
                let query_names: Vec<String> =
                    query.capture_names().iter().map(|s| s.to_string()).collect();
                if self.parser.set_language(lang).is_ok() {
                    if let Some(tree) = self.parser.parse(&text, None) {
                        let mut cursor = QueryCursor::new();
                        let mut caps =
                            cursor.captures(query, tree.root_node(), text.as_bytes());
                        while let Some((m, _)) = caps.next() {
                            for cap in m.captures() {
                                let name = &query_names[cap.index as usize];
                                captures.push((
                                    cap.node.start_byte(),
                                    cap.node.end_byte(),
                                    name.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        }

        // byte offset of each line start
        let mut line_starts: Vec<usize> = Vec::with_capacity(total_lines + 1);
        {
            let mut off = 0usize;
            line_starts.push(0);
            for c in text.chars() {
                if c == '\n' {
                    off += 1; // byte len of '\n' is 1
                    line_starts.push(off);
                } else {
                    off += c.len_utf8();
                }
            }
            line_starts.push(text.len());
        }

        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let line_idx = first_line + i;
            if line_idx >= total_lines {
                out.push(Line::raw(""));
                continue;
            }
            let bstart = line_starts[line_idx];
            let bend_incl = if line_idx + 1 < line_starts.len() {
                line_starts[line_idx + 1]
            } else {
                text.len()
            };
            let raw = &text[bstart..bend_incl];
            let content = raw.trim_end_matches(['\n', '\r']);
            let bend = bstart + content.len();
            // per-char colours for this line (most-specific capture wins)
            let chars: Vec<char> = content.chars().collect();
            // char index for each byte offset inside the line
            let byte_to_char = |b: usize| -> usize {
                content[..(b.saturating_sub(bstart)).min(content.len())]
                    .chars()
                    .count()
            };
            let mut line_caps: Vec<(usize, usize, String)> = captures
                .iter()
                .filter(|(s, e, _)| *e > bstart && *s < bend)
                .map(|(s, e, n)| {
                    (
                        byte_to_char((*s).max(bstart)),
                        byte_to_char((*e).min(bend)),
                        n.clone(),
                    )
                })
                .filter(|(s, e, _)| e > s)
                .collect();
            // shortest (most specific) first so they claim their chars
            line_caps.sort_by_key(|(s, e, _)| e - s);
            let mut colors: Vec<Option<ratatui::style::Color>> =
                vec![None; chars.len()];
            for (s, e, name) in &line_caps {
                let color = theme.capture_color(name);
                for slot in colors.iter_mut().take(*e).skip(*s) {
                    if slot.is_none() {
                        *slot = Some(color);
                    }
                }
            }
            out.push(build_line(&chars, &colors, theme, tab_width));
        }
        out
    }
}

fn line_text(rope: &Rope, line: usize) -> String {
    if line >= rope.len_lines() {
        return String::new();
    }
    let start = rope.line_to_char(line);
    let end = if line + 1 < rope.len_lines() {
        rope.line_to_char(line + 1)
    } else {
        rope.len_chars()
    };
    rope.slice(start..end).to_string()
}

fn build_line(
    chars: &[char],
    colors: &[Option<ratatui::style::Color>],
    theme: &Theme,
    tab_width: usize,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur_style: Option<ratatui::style::Color> = None;
    let mut cur_text = String::new();
    let mut col = 0usize;
    let flush = |spans: &mut Vec<Span<'static>>,
                   cur_text: &mut String,
                   cur_style: &Option<ratatui::style::Color>| {
        if !cur_text.is_empty() {
            let color = cur_style.unwrap_or(theme.text);
            spans.push(Span::styled(
                std::mem::take(cur_text),
                Style::default().fg(color),
            ));
        }
    };
    for (idx, &c) in chars.iter().enumerate() {
        let color = colors.get(idx).copied().flatten();
        if color != cur_style {
            flush(&mut spans, &mut cur_text, &cur_style);
            cur_style = color;
        }
        if c == '\t' {
            let w = char_display_width(c, col, tab_width);
            for _ in 0..w.max(1) {
                cur_text.push(' ');
            }
            col += w.max(1);
        } else {
            cur_text.push(c);
            col += char_display_width(c, col, tab_width);
        }
    }
    flush(&mut spans, &mut cur_text, &cur_style);
    if spans.is_empty() {
        spans.push(Span::raw(""));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::MAUVE;

    #[test]
    fn detect_by_extension_and_shebang() {
        assert_eq!(
            detect_language(Some(Path::new("x.rs")), ""),
            LanguageKind::Rust
        );
        assert_eq!(
            detect_language(Some(Path::new("x.md")), ""),
            LanguageKind::Markdown
        );
        assert_eq!(
            detect_language(Some(Path::new("x.sh")), ""),
            LanguageKind::Bash
        );
        assert_eq!(
            detect_language(Some(Path::new("script")), "#!/bin/sh"),
            LanguageKind::Bash
        );
        assert_eq!(
            detect_language(Some(Path::new("script")), "#!/usr/bin/env bash"),
            LanguageKind::Bash
        );
        assert_eq!(
            detect_language(Some(Path::new("script")), "#!/usr/bin/env python3"),
            LanguageKind::Plain
        );
    }

    #[test]
    fn rust_keyword_highlighted_mauve() {
        let mut h = Highlighter::new();
        let rope = Rope::from_str("fn main() { let x = 1; }\n");
        let lines = h.highlight_lines(
            &rope,
            Some(Path::new("x.rs")),
            0,
            1,
            4,
            &Theme::default(),
        );
        let has_mauve = lines[0]
            .spans
            .iter()
            .any(|s| s.style.fg == Some(MAUVE));
        assert!(has_mauve, "expected a mauve span in {:?}", lines[0]);
    }

    #[test]
    fn plain_file_all_default_text() {
        let mut h = Highlighter::new();
        let rope = Rope::from_str("hello\n");
        let lines = h.highlight_lines(
            &rope,
            Some(Path::new("x.txt")),
            0,
            1,
            4,
            &Theme::default(),
        );
        assert!(lines[0]
            .spans
            .iter()
            .all(|s| s.style.fg == Some(Theme::default().text)));
    }
}
