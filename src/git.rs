//! Simple git interface backed by the `git` CLI (no libgit2): status in
//! the bottom Git panel with stage/unstage/commit/discard/diff/log.
//!
//! Format choice: `git status --porcelain=v1 -z -b` — NUL-terminated
//! records survive spaces/newlines in filenames, and the `##` header
//! carries branch + ahead/behind. Parsing is a pure function
//! (`parse_status_z`) so it is fully unit-tested; actions are thin
//! wrappers that capture output and surface the first error line.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Staged,
    Unstaged,
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitEntry {
    pub path: PathBuf, // relative to repo root
    pub orig_path: Option<PathBuf>,
    pub code: String, // two-char XY porcelain code
}

impl GitEntry {
    pub fn display_path(&self) -> String {
        match &self.orig_path {
            Some(orig) => format!("{} → {}", orig.display(), self.path.display()),
            None => self.path.display().to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub branch: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub staged: Vec<GitEntry>,
    pub unstaged: Vec<GitEntry>,
    pub untracked: Vec<GitEntry>,
}

impl GitStatus {
    pub fn total_changes(&self) -> usize {
        self.staged.len() + self.unstaged.len() + self.untracked.len()
    }

    pub fn has_staged_copy(&self, path: &Path) -> bool {
        self.staged.iter().any(|e| &e.path == path)
    }
}

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub hash: String,
    pub short: String,
    pub subject: String,
}

// ----- pure parsing -----

pub fn parse_branch_header(line: &str) -> (Option<String>, usize, usize) {
    let body = line.strip_prefix("## ").unwrap_or(line);
    if let Some(rest) = body.strip_prefix("No commits yet on ") {
        let name = rest.split_whitespace().next().unwrap_or("").to_string();
        return (if name.is_empty() { None } else { Some(name) }, 0, 0);
    }
    if body.starts_with("HEAD") {
        return (None, 0, 0); // detached HEAD
    }
    let branch = body
        .split("...")
        .next()
        .unwrap_or(body)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let num_after = |key: &str| -> usize {
        body.split(key)
            .nth(1)
            .and_then(|s| s.trim_start().split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    let branch = if branch.is_empty() { None } else { Some(branch) };
    (branch, num_after("ahead "), num_after("behind "))
}

pub fn parse_status_z(bytes: &[u8]) -> GitStatus {
    let mut status = GitStatus::default();
    let records: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    let mut i = 0usize;
    while i < records.len() {
        let rec = records[i];
        i += 1;
        if rec.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(rec).into_owned();
        if let Some(header) = text.strip_prefix("## ") {
            let (branch, ahead, behind) = parse_branch_header(&format!("## {header}"));
            status.branch = branch;
            status.ahead = ahead;
            status.behind = behind;
            continue;
        }
        if text.len() < 3 {
            continue;
        }
        let code = &text[..2];
        let path = PathBuf::from(&text[3..]);
        let mut orig_path = None;
        if code.contains('R') || code.contains('C') {
            // -z rename/copy: next NUL field is the original path
            if i < records.len() {
                orig_path = Some(PathBuf::from(
                    String::from_utf8_lossy(records[i]).into_owned(),
                ));
                i += 1;
            }
        }
        let entry = GitEntry {
            path,
            orig_path,
            code: code.to_string(),
        };
        if code == "??" {
            status.untracked.push(entry);
            continue;
        }
        let mut chars = code.chars();
        let x = chars.next().unwrap_or(' ');
        let y = chars.next().unwrap_or(' ');
        if x != ' ' && x != '?' {
            status.staged.push(entry.clone());
        }
        if y != ' ' && y != '?' {
            status.unstaged.push(entry);
        }
    }
    status
}

// ----- command runners -----

fn run_git_in(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e} (is git installed?)"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout.trim_end().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let first = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git command failed")
            .to_string();
        Err(first)
    }
}

fn run_git_paths(root: &Path, args: &[&str], paths: &[PathBuf]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .arg("--")
        .args(paths)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout.trim_end().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Err(stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git command failed")
            .to_string())
    }
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout.trim_end().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Err(stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git command failed")
            .to_string())
    }
}

pub fn discover_repo(start: &Path) -> Option<PathBuf> {
    let out = run_git_in(start, &["rev-parse", "--show-toplevel"]).ok()?;
    let p = PathBuf::from(out.trim());
    if p.as_os_str().is_empty() {
        None
    } else {
        Some(p)
    }
}

pub fn load_status(repo_root: &Path) -> Result<GitStatus, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["status", "--porcelain=v1", "-z", "-b"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git status failed")
            .to_string());
    }
    Ok(parse_status_z(&output.stdout))
}

pub fn stage_paths(root: &Path, paths: &[PathBuf]) -> Result<String, String> {
    if paths.is_empty() {
        return Ok(String::new());
    }
    run_git_paths(root, &["add"], paths)
}

pub fn unstage_paths(root: &Path, paths: &[PathBuf]) -> Result<String, String> {
    if paths.is_empty() {
        return Ok(String::new());
    }
    run_git_paths(root, &["restore", "--staged"], paths)
}

/// Discard worktree changes; with `include_staged`, also discards staged ones.
pub fn discard_paths(
    root: &Path,
    paths: &[PathBuf],
    include_staged: bool,
) -> Result<String, String> {
    if paths.is_empty() {
        return Ok(String::new());
    }
    let mut args: Vec<&str> = vec!["restore"];
    if include_staged {
        args.push("--staged");
    }
    args.push("--worktree");
    run_git_paths(root, &args, paths)
}

pub fn stage_all(root: &Path) -> Result<String, String> {
    run_git(root, &["add", "-A"])
}

pub fn commit_staged(root: &Path, message: &str) -> Result<String, String> {
    run_git(root, &["commit", "-m", message])
}

pub fn diff_for_entry(root: &Path, entry: &GitEntry, section: Section) -> Result<String, String> {
    match section {
        Section::Untracked => {
            // git diff --no-index exits 1 when files differ: read stdout anyway
            let output = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["diff", "--no-index", "--", "/dev/null"])
                .arg(&entry.path)
                .output()
                .map_err(|e| format!("cannot run git: {e}"))?;
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            if output.status.success() || output.status.code() == Some(1) {
                Ok(text)
            } else {
                Err("cannot diff untracked file".to_string())
            }
        }
        Section::Staged => run_git_paths(root, &["diff", "--cached"], std::slice::from_ref(&entry.path)),
        Section::Unstaged => run_git_paths(root, &["diff"], std::slice::from_ref(&entry.path)),
    }
}

pub fn log_oneline(root: &Path, limit: usize) -> Result<Vec<CommitInfo>, String> {
    let n = limit.to_string();
    let out = run_git(root, &["log", &format!("--max-count={n}"), "--format=%H %h %s"])?;
    Ok(out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.splitn(3, ' ');
            let hash = parts.next().unwrap_or("").to_string();
            let short = parts.next().unwrap_or("").to_string();
            let subject = parts.next().unwrap_or("").to_string();
            CommitInfo {
                hash,
                short,
                subject,
            }
        })
        .collect())
}

pub fn show_commit(root: &Path, hash: &str) -> Result<String, String> {
    run_git(root, &["show", "--pretty=format:%h %s", "--patch", hash])
}

pub fn list_branches(root: &Path) -> Result<Vec<String>, String> {
    let out = run_git(root, &["branch", "--format=%(refname:short)"])?;
    Ok(out
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

pub fn checkout_branch(root: &Path, name: &str) -> Result<String, String> {
    run_git(root, &["checkout", name])
}

// ----- panel state -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRow {
    StagedHeader(usize),
    UnstagedHeader(usize),
    UntrackedHeader(usize),
    Entry {
        section: Section,
        path: PathBuf,
    },
}

pub struct GitState {
    pub repo_root: Option<PathBuf>,
    pub status: Option<GitStatus>,
    pub error: Option<String>,
    pub selected: usize,
    pub scroll: usize,
    pub last_refresh: Instant,
}

impl Default for GitState {
    fn default() -> Self {
        Self::new()
    }
}

impl GitState {
    pub fn new() -> Self {
        Self {
            repo_root: None,
            status: None,
            error: None,
            selected: 0,
            scroll: 0,
            last_refresh: Instant::now() - std::time::Duration::from_secs(3600),
        }
    }

    pub fn refresh(&mut self, start: &Path) {
        self.last_refresh = Instant::now();
        let Some(root) = discover_repo(start) else {
            self.repo_root = None;
            self.status = None;
            self.error = Some(format!(
                "Not a git repository (from {})",
                start.display()
            ));
            self.selected = 0;
            return;
        };
        self.repo_root = Some(root.clone());
        match load_status(&root) {
            Ok(s) => {
                self.status = Some(s);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
                self.status = None;
            }
        }
        let len = self.rows().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
        // land on the first entry rather than a section header
        let rows = self.rows();
        if matches!(rows.get(self.selected), Some(GitRow::Entry { .. }) | None) {
            // already on an entry (or no rows): keep
        } else if let Some(idx) = rows.iter().position(|r| matches!(r, GitRow::Entry { .. })) {
            self.selected = idx;
        }
    }

    pub fn rows(&self) -> Vec<GitRow> {
        let mut out = Vec::new();
        if let Some(s) = &self.status {
            if !s.staged.is_empty() {
                out.push(GitRow::StagedHeader(s.staged.len()));
                for e in &s.staged {
                    out.push(GitRow::Entry {
                        section: Section::Staged,
                        path: e.path.clone(),
                    });
                }
            }
            if !s.unstaged.is_empty() {
                out.push(GitRow::UnstagedHeader(s.unstaged.len()));
                for e in &s.unstaged {
                    out.push(GitRow::Entry {
                        section: Section::Unstaged,
                        path: e.path.clone(),
                    });
                }
            }
            if !s.untracked.is_empty() {
                out.push(GitRow::UntrackedHeader(s.untracked.len()));
                for e in &s.untracked {
                    out.push(GitRow::Entry {
                        section: Section::Untracked,
                        path: e.path.clone(),
                    });
                }
            }
        }
        out
    }

    pub fn selected_entry(&self) -> Option<(Section, GitEntry)> {
        let rows = self.rows();
        match rows.get(self.selected) {
            Some(GitRow::Entry { section, path }) => {
                let status = self.status.as_ref()?;
                let list = match section {
                    Section::Staged => &status.staged,
                    Section::Unstaged => &status.unstaged,
                    Section::Untracked => &status.untracked,
                };
                list.iter()
                    .find(|e| &e.path == path)
                    .map(|e| (*section, e.clone()))
            }
            _ => None,
        }
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        self.selected_entry().map(|(_, e)| e.path)
    }

    pub fn move_selection(&mut self, delta: i32) {
        let len = self.rows().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let cur = self.selected.min(len - 1) as i64;
        self.selected = (cur + delta as i64).clamp(0, len as i64 - 1) as usize;
    }

    pub fn needs_refresh(&self, now: Instant, interval_secs: u64) -> bool {
        now.duration_since(self.last_refresh) >= std::time::Duration::from_secs(interval_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_full_status() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"## main...origin/main [ahead 1, behind 2]\0");
        bytes.extend_from_slice(b"M  staged.rs\0");
        bytes.extend_from_slice(b" M unstaged.rs\0");
        bytes.extend_from_slice(b"MM both.rs\0");
        bytes.extend_from_slice(b"?? new file.txt\0");
        bytes.extend_from_slice(b"R  renamed.rs\0old.rs\0");
        let s = parse_status_z(&bytes);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!((s.ahead, s.behind), (1, 2));
        assert_eq!(s.staged.len(), 3); // staged.rs, both.rs, renamed.rs
        assert_eq!(s.unstaged.len(), 2); // unstaged.rs, both.rs
        assert_eq!(s.untracked.len(), 1);
        assert_eq!(s.untracked[0].path, PathBuf::from("new file.txt"));
        let ren = s.staged.iter().find(|e| e.path == PathBuf::from("renamed.rs")).unwrap();
        assert_eq!(ren.orig_path, Some(PathBuf::from("old.rs")));
    }

    #[test]
    fn parse_branch_variants() {
        assert_eq!(parse_branch_header("## main"), (Some("main".into()), 0, 0));
        assert_eq!(
            parse_branch_header("## No commits yet on dev"),
            (Some("dev".into()), 0, 0)
        );
        assert_eq!(
            parse_branch_header("## HEAD (no branch)"),
            (None, 0, 0)
        );
        assert_eq!(
            parse_branch_header("## feat/x...origin/feat/x [ahead 3]"),
            (Some("feat/x".into()), 3, 0)
        );
    }

    #[test]
    fn refresh_discovers_temp_repo() {
        let dir = std::env::temp_dir().join(format!("mocha-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let init = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q"])
            .status();
        if init.is_err() {
            return; // git unavailable: skip
        }
        std::fs::write(dir.join("a.txt"), "hi\n").unwrap();
        let mut st = GitState::new();
        st.refresh(&dir);
        assert!(st.repo_root.is_some());
        let status = st.status.as_ref().expect("status loaded");
        assert_eq!(status.untracked.len(), 1);
        assert_eq!(st.selected_entry().map(|(_, e)| e.path), Some(PathBuf::from("a.txt")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_non_repo_errors() {
        let dir = std::env::temp_dir().join(format!("mocha-nogit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // ensure no parent repo: /tmp is not a repo on this machine normally;
        // if it were, discovery would find it — only assert when absent.
        if discover_repo(&dir).is_none() {
            let mut st = GitState::new();
            st.refresh(&dir);
            assert!(st.error.is_some());
            assert!(st.status.is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
