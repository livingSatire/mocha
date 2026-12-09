//! Text buffer backed by a ropey `Rope`. All offsets are char indices
//! (ropey semantics); byte offsets only appear at the tree-sitter / LSP
//! boundaries, where helpers convert.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ropey::Rope;

use crate::history::Edit;

pub struct Buffer {
    rope: Rope,
    path: Option<PathBuf>,
    dirty: bool,
    untitled_label: Option<String>,
}

impl Buffer {
    pub fn open(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        Ok(Self {
            rope: Rope::from_str(&text),
            path: Some(path.to_path_buf()),
            dirty: false,
            untitled_label: None,
        })
    }

    pub fn from_text(path: Option<PathBuf>, text: String) -> Self {
        Self {
            rope: Rope::from_str(&text),
            path,
            dirty: false,
            untitled_label: None,
        }
    }

    /// Buffer loaded from an autosave backup: content differs from disk.
    pub fn from_recovered(path: PathBuf, text: String) -> Self {
        Self {
            rope: Rope::from_str(&text),
            path: Some(path),
            dirty: true,
            untitled_label: None,
        }
    }

    pub fn untitled() -> Self {
        Self {
            rope: Rope::new(),
            path: None,
            dirty: false,
            untitled_label: Some("Untitled".to_string()),
        }
    }

    pub fn set_untitled_label(&mut self, label: String) {
        if self.path.is_none() {
            self.untitled_label = Some(label);
        }
    }

    pub fn title(&self) -> String {
        match &self.path {
            Some(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string()),
            None => self
                .untitled_label
                .clone()
                .unwrap_or_else(|| "Untitled".to_string()),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Re-point the buffer at a new path without touching content
    /// (used when the explorer renames an open file).
    pub fn set_path(&mut self, path: PathBuf) {
        self.path = Some(path);
        self.untitled_label = None;
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn rope_mut(&mut self) -> &mut Rope {
        &mut self.rope
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines().max(1)
    }

    pub fn to_string_all(&self) -> String {
        self.rope.slice(..).to_string()
    }

    pub fn text_range(&self, start: usize, end: usize) -> String {
        let start = start.min(self.len_chars());
        let end = end.min(self.len_chars()).max(start);
        self.rope.slice(start..end).to_string()
    }

    pub fn line_start_char(&self, line: usize) -> usize {
        let line = line.min(self.line_count() - 1);
        self.rope.line_to_char(line)
    }

    /// Char index of the last content char of `line` (newline excluded).
    pub fn line_end_char(&self, line: usize) -> usize {
        let line = line.min(self.line_count() - 1);
        let mut end = if line + 1 < self.rope.len_lines() {
            self.rope.line_to_char(line + 1)
        } else {
            self.rope.len_chars()
        };
        let start = self.rope.line_to_char(line);
        while end > start {
            let c = self.rope.char(end - 1);
            if c == '\n' || c == '\r' {
                end -= 1;
            } else {
                break;
            }
        }
        end
    }

    /// 0-based (line, char column) for a char offset.
    pub fn offset_to_line_col(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.len_chars());
        let line = self.rope.char_to_line(offset);
        (line, offset - self.rope.line_to_char(line))
    }

    /// Char offset for a 0-based (line, char column), clamped to the line.
    pub fn line_col_to_offset(&self, line: usize, char_col: usize) -> usize {
        let line = line.min(self.line_count() - 1);
        let start = self.line_start_char(line);
        let end = self.line_end_char(line);
        (start + char_col).min(end)
    }

    pub fn save(&mut self) -> io::Result<()> {
        match &self.path {
            Some(p) => self.save_to(&p.clone()),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "untitled buffer has no path; use save_as",
            )),
        }
    }

    pub fn save_as(&mut self, path: PathBuf) -> io::Result<()> {
        self.save_to(&path.clone())?;
        self.path = Some(path);
        self.untitled_label = None;
        Ok(())
    }

    fn save_to(&mut self, path: &Path) -> io::Result<()> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            fs::create_dir_all(parent)?;
        }
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        let dir = parent.map(|p| p.to_path_buf()).unwrap_or_default();
        let tmp = dir.join(format!(".{file_name}.mocha-tmp-{}", std::process::id()));
        let result = (|| {
            fs::write(&tmp, self.to_string_all())?;
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        self.dirty = false;
        Ok(())
    }
}

/// Apply one edit to a rope (char-index based).
pub fn apply_edit(rope: &mut Rope, edit: &Edit) {
    let start = edit.start.min(rope.len_chars());
    let removed_len = edit.removed.chars().count();
    let end = (start + removed_len).min(rope.len_chars());
    if end > start {
        rope.remove(start..end);
    }
    if !edit.inserted.is_empty() {
        rope.insert(start, &edit.inserted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_col_conversions() {
        let b = Buffer::from_text(None, "ab\ncde\nf".to_string());
        assert_eq!(b.offset_to_line_col(0), (0, 0));
        assert_eq!(b.offset_to_line_col(3), (1, 0));
        assert_eq!(b.offset_to_line_col(5), (1, 2));
        assert_eq!(b.offset_to_line_col(8), (2, 1));
        assert_eq!(b.line_col_to_offset(1, 99), 6); // clamped to line end
        assert_eq!(b.line_col_to_offset(99, 0), 7);
        assert_eq!(b.line_count(), 3);
    }

    #[test]
    fn empty_buffer() {
        let b = Buffer::untitled();
        assert_eq!(b.line_count(), 1);
        assert_eq!(b.offset_to_line_col(0), (0, 0));
        assert_eq!(b.to_string_all(), "");
        assert_eq!(b.title(), "Untitled");
    }

    #[test]
    fn save_round_trip_clears_dirty() {
        let dir = std::env::temp_dir().join(format!("mocha-buf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.txt");
        let mut b = Buffer::from_text(None, "hello\n".to_string());
        b.set_dirty(true);
        b.save_as(path.clone()).unwrap();
        assert!(!b.is_dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\n");
        let b2 = Buffer::open(&path).unwrap();
        assert_eq!(b2.to_string_all(), "hello\n");
        assert_eq!(b2.title(), "x.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_untitled_errors() {
        let mut b = Buffer::untitled();
        assert!(b.save().is_err());
    }

    #[test]
    fn apply_edit_ops() {
        let mut rope = Rope::from_str("hello world");
        apply_edit(
            &mut rope,
            &Edit {
                start: 5,
                removed: " world".to_string(),
                inserted: String::new(),
            },
        );
        assert_eq!(rope.slice(..).to_string(), "hello");
        apply_edit(
            &mut rope,
            &Edit {
                start: 5,
                removed: String::new(),
                inserted: "!".to_string(),
            },
        );
        assert_eq!(rope.slice(..).to_string(), "hello!");
    }
}
