//! Fuzzy file finder (Ctrl+P): walks the project (skipping `.git`,
//! `target`, `node_modules`) and ranks paths with a subsequence scorer.

use std::path::{Path, PathBuf};

pub const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];

pub fn is_skipped_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

/// All files under `root`, sorted by path. Used by both the finder and
/// project search.
pub fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if !is_skipped_dir(&entry.file_name().to_string_lossy()) {
                    stack.push(path);
                }
            } else if ft.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Score `query` against `path`: the query must be a subsequence
/// (case-insensitive unless the query itself contains uppercase).
/// Bonuses for consecutive matches, path-segment boundaries, and the
/// start of the path. `None` when it is not a subsequence.
pub fn fuzzy_score(query: &str, path: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let case_sensitive = query.chars().any(|c| c.is_uppercase());
    let q: Vec<char> = query.chars().collect();
    let hay: Vec<char> = path.chars().collect();
    let mut qi = 0usize;
    let mut score: i32 = 0;
    let mut prev_matched = false;
    let mut prev_char: Option<char> = None;
    for (i, &hc) in hay.iter().enumerate() {
        if qi >= q.len() {
            break;
        }
        let qc = q[qi];
        let matches = if case_sensitive {
            hc == qc
        } else {
            hc.to_lowercase().eq(qc.to_lowercase())
        };
        if matches {
            score += 10;
            if prev_matched {
                score += 15;
            }
            if i == 0
                || matches!(prev_char, Some('/') | Some('.') | Some('_') | Some('-') | Some(' '))
            {
                score += 20;
            }
            if hc == qc {
                score += 1;
            }
            qi += 1;
            prev_matched = true;
        } else {
            prev_matched = false;
        }
        prev_char = Some(hc);
    }
    if qi == q.len() {
        Some(score)
    } else {
        None
    }
}

pub struct FinderState {
    pub query: String,
    pub items: Vec<PathBuf>,
    pub selected: usize,
    all: Vec<PathBuf>,
}

impl FinderState {
    /// Initial (empty-query) listing starts with recently opened files,
    /// followed by the remaining project files in path order.
    pub fn new_with_recent(root: &Path, recent: &[PathBuf]) -> Self {
        let all = collect_files(root);
        let mut items: Vec<PathBuf> = Vec::new();
        for p in recent {
            if all.contains(p) && !items.contains(p) {
                items.push(p.clone());
            }
        }
        for p in &all {
            if !items.contains(p) {
                items.push(p.clone());
            }
        }
        Self {
            query: String::new(),
            items,
            selected: 0,
            all,
        }
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.selected = 0;
        if query.is_empty() {
            self.items = self.all.clone();
            return;
        }
        let mut scored: Vec<(i32, PathBuf)> = self
            .all
            .iter()
            .filter_map(|p| {
                fuzzy_score(query, &p.to_string_lossy()).map(|s| (s, p.clone()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        self.items = scored.into_iter().map(|(_, p)| p).collect();
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.items.is_empty() {
            return;
        }
        let max = self.items.len() - 1;
        let cur = self.selected as i64;
        self.selected = (cur + delta as i64).clamp(0, max as i64) as usize;
    }

    pub fn selected_path(&self) -> Option<&PathBuf> {
        self.items.get(self.selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_required() {
        assert!(fuzzy_score("abc", "aXbXc").is_some());
        assert!(fuzzy_score("abc", "acb").is_none());
        assert!(fuzzy_score("zzz", "abc").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }

    #[test]
    fn consecutive_and_boundary_score_higher() {
        let scattered = fuzzy_score("ab", "axb").unwrap();
        let solid = fuzzy_score("ab", "ab").unwrap();
        assert!(solid > scattered);
        let boundary = fuzzy_score("fb", "foo/bar.rs").unwrap();
        let plain = fuzzy_score("fb", "foobar.rs").unwrap();
        assert!(boundary > plain);
    }

    #[test]
    fn case_rules() {
        assert!(fuzzy_score("main", "src/Main.rs").is_some()); // insensitive
        assert!(fuzzy_score("Main", "src/main.rs").is_none()); // sensitive
    }

    #[test]
    fn collect_skips_dirs() {
        let root =
            std::env::temp_dir().join(format!("mocha-finder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join(".git/config"), "").unwrap();
        std::fs::write(root.join("target/x"), "").unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        let files = collect_files(&root);
        assert_eq!(files.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recent_files_come_first() {
        let root =
            std::env::temp_dir().join(format!("mocha-finder3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "").unwrap();
        std::fs::write(root.join("b.txt"), "").unwrap();
        let f = FinderState::new_with_recent(&root, &[root.join("b.txt")]);
        assert_eq!(
            f.items[0].file_name().unwrap(),
            "b.txt",
            "recent file listed first"
        );
        assert_eq!(f.items.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finder_state_filters() {
        let root =
            std::env::temp_dir().join(format!("mocha-finder2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("notes.md"), "").unwrap();
        let mut f = FinderState::new_with_recent(&root, &[]);
        assert_eq!(f.items.len(), 2);
        f.set_query("notes");
        assert_eq!(f.items.len(), 1);
        assert_eq!(f.selected_path().unwrap().file_name().unwrap(), "notes.md");
        let _ = std::fs::remove_dir_all(&root);
    }
}
