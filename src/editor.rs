//! Per-tab editor state: cursor + selection over a `Buffer`, with undo
//! history. Every mutation goes through `apply_edit` so history, the dirty
//! flag, the version counter (highlight/LSP), and the cursor stay in sync.
//!
//! Display-column conversions over the rope: wide (CJK/emoji) characters
//! occupy 2 cells, combining/control chars 0, tabs advance to the next
//! multiple of `tab_width`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ropey::Rope;
use unicode_width::UnicodeWidthChar;

use crate::buffer::{apply_edit as rope_apply, Buffer};
use crate::history::{inverse, Edit, EditKind, History};

#[derive(Debug, Clone, Copy)]
pub struct Cursor {
    pub offset: usize,
    pub anchor: Option<usize>,
}

impl Cursor {
    pub fn new(offset: usize) -> Self {
        Self {
            offset,
            anchor: None,
        }
    }

    /// Normalized (start, end) of the selection, if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        self.anchor
            .map(|a| (a.min(self.offset), a.max(self.offset)))
    }

    pub fn has_selection(&self) -> bool {
        matches!(self.selection(), Some((s, e)) if s != e)
    }
}

pub fn char_display_width(c: char, col: usize, tab_width: usize) -> usize {
    if c == '\t' {
        let tw = tab_width.max(1);
        tw - (col % tw)
    } else {
        UnicodeWidthChar::width(c).unwrap_or(0)
    }
}

/// Display width of `s` starting at display column `start_col`.
pub fn display_width_str(s: &str, start_col: usize, tab_width: usize) -> usize {
    let mut col = start_col;
    for c in s.chars() {
        col += char_display_width(c, col, tab_width);
    }
    col - start_col
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Punct,
}

fn char_class(c: char) -> CharClass {
    if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else if c == ' ' || c == '\t' {
        CharClass::Space
    } else {
        CharClass::Punct
    }
}

/// Char range of the contiguous run (word / whitespace / punctuation)
/// containing `offset`, for double-click selection. An offset at the
/// very end selects the run before it.
pub fn word_range_at(rope: &Rope, offset: usize) -> (usize, usize) {
    let len = rope.len_chars();
    if len == 0 {
        return (0, 0);
    }
    let mut idx = offset.min(len - 1);
    if rope.char(idx) == '\n' && idx > 0 {
        idx -= 1;
    }
    let class = char_class(rope.char(idx));
    let mut start = idx;
    while start > 0 {
        let c = rope.char(start - 1);
        if c == '\n' || char_class(c) != class {
            break;
        }
        start -= 1;
    }
    let mut end = idx + 1;
    while end < len {
        let c = rope.char(end);
        if c == '\n' || char_class(c) != class {
            break;
        }
        end += 1;
    }
    (start, end)
}

pub struct Editor {
    buffer: Buffer,
    history: History,
    pub cursor: Cursor,
    pub scroll_line: usize,
    pub scroll_col: usize, // display columns
    pub viewport_rows: usize,
    pub viewport_cols: usize,
    pub tab_width: usize,
    pub scroll_margin: usize,
    /// Bumped on every content change (highlight cache + LSP sync).
    pub version: u64,
    pub last_edit_at: Instant,
    goal_display_col: Option<usize>,
}

impl Editor {
    pub fn new(buffer: Buffer) -> Self {
        Self {
            buffer,
            history: History::new(),
            cursor: Cursor::new(0),
            scroll_line: 0,
            scroll_col: 0,
            viewport_rows: 24,
            viewport_cols: 80,
            tab_width: 4,
            scroll_margin: 2,
            version: 0,
            last_edit_at: Instant::now(),
            goal_display_col: None,
        }
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    pub fn rope(&self) -> &Rope {
        self.buffer.rope()
    }

    pub fn path(&self) -> Option<&Path> {
        self.buffer.path()
    }

    pub fn set_path(&mut self, path: PathBuf) {
        self.buffer.set_path(path);
    }

    pub fn title(&self) -> String {
        self.buffer.title()
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.is_dirty()
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn cursor_offset(&self) -> usize {
        self.cursor.offset
    }

    /// 0-based (line, char column) — for the status bar.
    pub fn cursor_line_col(&self) -> (usize, usize) {
        self.buffer.offset_to_line_col(self.cursor.offset)
    }

    pub fn save(&mut self) -> io::Result<()> {
        self.buffer.save()
    }

    pub fn save_as(&mut self, path: PathBuf) -> io::Result<()> {
        self.buffer.save_as(path)
    }

    /// Reload content from disk (after git discard/checkout), preserving
    /// viewport/cursor position as far as possible and clearing history.
    pub fn reload_from_disk(&mut self) -> io::Result<()> {
        let path = self
            .path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "untitled"))?
            .to_path_buf();
        let cursor = self.cursor.offset;
        self.buffer = Buffer::open(&path)?;
        self.history = History::new();
        self.cursor = Cursor::new(cursor.min(self.buffer.len_chars()));
        self.version += 1;
        self.last_edit_at = Instant::now();
        self.goal_display_col = None;
        self.ensure_cursor_visible();
        Ok(())
    }

    // ----- display-column helpers -----

    pub fn display_col_of_offset(&self, offset: usize) -> usize {
        let (line, _) = self.buffer.offset_to_line_col(offset);
        let start = self.buffer.line_start_char(line);
        let seg = self
            .buffer
            .text_range(start, offset.min(self.buffer.len_chars()));
        display_width_str(&seg, 0, self.tab_width)
    }

    pub fn cursor_display_col(&self) -> usize {
        self.display_col_of_offset(self.cursor.offset)
    }

    /// Char offset within `line` for a display column (mouse clicks,
    /// up/down goal column). Clicking either cell of a wide char
    /// selects that char.
    pub fn offset_at_display_col(&self, line: usize, display_col: usize) -> usize {
        let start = self.buffer.line_start_char(line);
        let end = self.buffer.line_end_char(line);
        let mut col = 0usize;
        let mut off = start;
        while off < end {
            let c = self.rope().char(off);
            let w = char_display_width(c, col, self.tab_width);
            if display_col < col + w {
                return off;
            }
            col += w;
            off += 1;
            if col > display_col {
                return (off - 1).max(start);
            }
        }
        end
    }

    /// Record the visible size without moving the scroll position.
    /// Movement keys call `ensure_cursor_visible`; wheel scrolling can
    /// therefore move the viewport away from the cursor.
    pub fn set_viewport(&mut self, rows: usize, cols: usize) {
        self.viewport_rows = rows.max(1);
        self.viewport_cols = cols.max(1);
    }

    pub fn ensure_cursor_visible(&mut self) {
        let (line, _) = self.cursor_line_col();
        let rows = self.viewport_rows.max(1);
        let margin = self.scroll_margin.min(rows.saturating_sub(1) / 2);
        if line < self.scroll_line + margin {
            self.scroll_line = line.saturating_sub(margin);
        } else if line + margin >= self.scroll_line + rows {
            self.scroll_line = (line + margin + 1).saturating_sub(rows);
        }
        let col = self.cursor_display_col();
        let cols = self.viewport_cols.max(1);
        if col < self.scroll_col {
            self.scroll_col = col;
        } else if col >= self.scroll_col + cols {
            self.scroll_col = col + 1 - cols;
        }
    }

    fn clamp_cursor(&mut self) {
        self.cursor.offset = self.cursor.offset.min(self.buffer.len_chars());
        if let Some(a) = self.cursor.anchor {
            self.cursor.anchor = Some(a.min(self.buffer.len_chars()));
        }
    }

    fn maybe_anchor(&mut self, extend: bool) {
        if extend && self.cursor.anchor.is_none() {
            self.cursor.anchor = Some(self.cursor.offset);
        }
    }

    /// Central mutation path.
    fn apply_edit(&mut self, edit: Edit, kind: EditKind, cursor_after: usize) {
        rope_apply(self.buffer.rope_mut(), &edit);
        self.buffer.set_dirty(true);
        self.history.push(edit, kind);
        self.cursor.offset = cursor_after;
        self.cursor.anchor = None;
        self.version += 1;
        self.last_edit_at = Instant::now();
        self.goal_display_col = None;
        self.clamp_cursor();
        self.ensure_cursor_visible();
    }

    fn delete_selection_if_any(&mut self) -> bool {
        if let Some((s, e)) = self.cursor.selection() {
            if s != e {
                let removed = self.buffer.text_range(s, e);
                self.apply_edit(
                    Edit {
                        start: s,
                        removed,
                        inserted: String::new(),
                    },
                    EditKind::Other,
                    s,
                );
                return true;
            }
        }
        false
    }

    // ----- insertion / deletion -----

    pub fn insert_char(&mut self, c: char) {
        if self.cursor.has_selection() {
            self.insert_str(&c.to_string());
            return;
        }
        let at = self.cursor.offset;
        self.apply_edit(
            Edit {
                start: at,
                removed: String::new(),
                inserted: c.to_string(),
            },
            EditKind::Typing,
            at + 1,
        );
    }

    pub fn insert_str(&mut self, s: &str) {
        if let Some((a, b)) = self.cursor.selection() {
            self.replace_range(a, b, s, EditKind::Other);
            return;
        }
        let at = self.cursor.offset;
        self.apply_edit(
            Edit {
                start: at,
                removed: String::new(),
                inserted: s.to_string(),
            },
            EditKind::Other,
            at + s.chars().count(),
        );
    }

    pub fn backspace(&mut self) {
        if self.delete_selection_if_any() {
            return;
        }
        if self.cursor.offset == 0 {
            return;
        }
        let at = self.cursor.offset - 1;
        let removed = self.buffer.text_range(at, at + 1);
        self.apply_edit(
            Edit {
                start: at,
                removed,
                inserted: String::new(),
            },
            EditKind::Backspace,
            at,
        );
    }

    pub fn delete_forward(&mut self) {
        if self.delete_selection_if_any() {
            return;
        }
        let at = self.cursor.offset;
        if at >= self.buffer.len_chars() {
            return;
        }
        let removed = self.buffer.text_range(at, at + 1);
        self.apply_edit(
            Edit {
                start: at,
                removed,
                inserted: String::new(),
            },
            EditKind::Delete,
            at,
        );
    }

    pub fn replace_range(&mut self, start: usize, end: usize, text: &str, kind: EditKind) {
        let start = start.min(self.buffer.len_chars());
        let end = end.min(self.buffer.len_chars()).max(start);
        let removed = self.buffer.text_range(start, end);
        self.apply_edit(
            Edit {
                start,
                removed,
                inserted: text.to_string(),
            },
            kind,
            start + text.chars().count(),
        );
    }

    /// Apply several disjoint edits as ONE undo step. The edits are
    /// collapsed into a single spanning edit (first.start..last.end), so
    /// undo/redo are correct regardless of replacement lengths.
    /// Used by replace-all and LSP rename.
    pub fn apply_edits_group(&mut self, mut edits: Vec<Edit>, cursor_after: usize) {
        if edits.is_empty() {
            return;
        }
        edits.sort_by_key(|e| std::cmp::Reverse(e.start));
        let start = edits.last().unwrap().start;
        let end = edits
            .iter()
            .map(|e| e.start + e.removed_len())
            .max()
            .unwrap_or(start);
        let removed = self.buffer.text_range(start, end);
        let mut seg: Vec<char> = removed.chars().collect();
        for e in &edits {
            let s = e.start - start;
            let en = s + e.removed_len();
            seg.splice(s..en, e.inserted.chars());
        }
        let inserted: String = seg.into_iter().collect();
        self.apply_edit(
            Edit {
                start,
                removed,
                inserted,
            },
            EditKind::Other,
            cursor_after.min(start + self.buffer.len_chars()),
        );
    }

    pub fn history_break(&mut self) {
        self.history.break_coalescing();
    }

    pub fn copy_text(&self) -> Option<String> {
        self.cursor
            .selection()
            .filter(|(s, e)| s != e)
            .map(|(s, e)| self.buffer.text_range(s, e))
    }

    pub fn cut_text(&mut self) -> Option<String> {
        let text = self.copy_text()?;
        if let Some((s, e)) = self.cursor.selection() {
            self.replace_range(s, e, "", EditKind::Other);
        }
        Some(text)
    }

    /// Nano-style cut: selection if present, else the whole current line.
    pub fn cut_line_or_selection(&mut self) -> Option<String> {
        if self.cursor.has_selection() {
            return self.cut_text();
        }
        let (line, _) = self.cursor_line_col();
        let start = self.buffer.line_start_char(line);
        // include the newline so lines join cleanly, unless it's the last line
        let mut end = self.buffer.line_end_char(line);
        if end < self.buffer.len_chars() {
            end += 1; // swallow '\n' (and a preceding '\r' stays harmless)
        }
        if start == end {
            return None;
        }
        let text = self.buffer.text_range(start, end);
        let cursor_line_start = start;
        self.replace_range(start, end, "", EditKind::Other);
        self.cursor.offset = cursor_line_start.min(self.buffer.len_chars());
        Some(text)
    }

    pub fn undo(&mut self) {
        if let Some(group) = self.history.undo() {
            for edit in group.iter().rev() {
                let inv = inverse(edit);
                rope_apply(self.buffer.rope_mut(), &inv);
            }
            if let Some(first) = group.first() {
                self.cursor.offset = first.start;
            }
            self.cursor.anchor = None;
            self.buffer.set_dirty(true);
            self.version += 1;
            self.goal_display_col = None;
            self.clamp_cursor();
            self.ensure_cursor_visible();
        }
    }

    pub fn redo(&mut self) {
        if let Some(group) = self.history.redo() {
            for edit in &group {
                rope_apply(self.buffer.rope_mut(), edit);
            }
            if let Some(last) = group.last() {
                self.cursor.offset = last.start + last.inserted_len();
            }
            self.cursor.anchor = None;
            self.buffer.set_dirty(true);
            self.version += 1;
            self.goal_display_col = None;
            self.clamp_cursor();
            self.ensure_cursor_visible();
        }
    }

    // ----- movement -----

    pub fn move_left(&mut self, extend: bool) {
        self.history.break_coalescing();
        if !extend {
            if let Some((s, _)) = self.cursor.selection() {
                if self.cursor.has_selection() {
                    self.cursor.offset = s;
                    self.cursor.anchor = None;
                    self.goal_display_col = None;
                    return;
                }
            }
        }
        self.maybe_anchor(extend);
        self.cursor.offset = self.cursor.offset.saturating_sub(1);
        self.goal_display_col = None;
        self.ensure_cursor_visible();
    }

    pub fn move_right(&mut self, extend: bool) {
        self.history.break_coalescing();
        if !extend {
            if let Some((_, e)) = self.cursor.selection() {
                if self.cursor.has_selection() {
                    self.cursor.offset = e;
                    self.cursor.anchor = None;
                    self.goal_display_col = None;
                    return;
                }
            }
        }
        self.maybe_anchor(extend);
        self.cursor.offset = (self.cursor.offset + 1).min(self.buffer.len_chars());
        self.goal_display_col = None;
        self.ensure_cursor_visible();
    }

    pub fn move_line_delta(&mut self, delta: i32, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        let (line, _) = self.cursor_line_col();
        let goal = match self.goal_display_col {
            Some(g) => g,
            None => {
                let g = self.cursor_display_col();
                self.goal_display_col = Some(g);
                g
            }
        };
        let total = self.buffer.line_count() as i64;
        let target = (line as i64 + delta as i64).clamp(0, total - 1) as usize;
        self.cursor.offset = self.offset_at_display_col(target, goal);
        if !extend {
            self.cursor.anchor = None;
        }
        self.clamp_cursor();
        self.ensure_cursor_visible();
    }

    pub fn move_up(&mut self, extend: bool) {
        self.move_line_delta(-1, extend);
    }

    pub fn move_down(&mut self, extend: bool) {
        self.move_line_delta(1, extend);
    }

    pub fn page_up(&mut self, extend: bool) {
        let n = (self.viewport_rows.saturating_sub(2)).max(1) as i32;
        self.move_line_delta(-n, extend);
    }

    pub fn page_down(&mut self, extend: bool) {
        let n = (self.viewport_rows.saturating_sub(2)).max(1) as i32;
        self.move_line_delta(n, extend);
    }

    fn is_word_char(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    pub fn move_word_right(&mut self, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        let mut off = self.cursor.offset;
        let len = self.buffer.len_chars();
        while off < len && !Self::is_word_char(self.rope().char(off)) {
            off += 1;
        }
        while off < len && Self::is_word_char(self.rope().char(off)) {
            off += 1;
        }
        self.cursor.offset = off;
        if !extend {
            self.cursor.anchor = None;
        }
        self.goal_display_col = None;
        self.ensure_cursor_visible();
    }

    pub fn move_word_left(&mut self, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        let mut off = self.cursor.offset;
        while off > 0 && !Self::is_word_char(self.rope().char(off - 1)) {
            off -= 1;
        }
        while off > 0 && Self::is_word_char(self.rope().char(off - 1)) {
            off -= 1;
        }
        self.cursor.offset = off;
        if !extend {
            self.cursor.anchor = None;
        }
        self.goal_display_col = None;
        self.ensure_cursor_visible();
    }

    pub fn line_start(&mut self, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        let (line, _) = self.cursor_line_col();
        self.cursor.offset = self.buffer.line_start_char(line);
        if !extend {
            self.cursor.anchor = None;
        }
        self.goal_display_col = Some(0);
        self.ensure_cursor_visible();
    }

    pub fn line_end(&mut self, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        let (line, _) = self.cursor_line_col();
        self.cursor.offset = self.buffer.line_end_char(line);
        if !extend {
            self.cursor.anchor = None;
        }
        self.goal_display_col = None;
        self.ensure_cursor_visible();
    }

    pub fn doc_start(&mut self, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        self.cursor.offset = 0;
        if !extend {
            self.cursor.anchor = None;
        }
        self.goal_display_col = Some(0);
        self.ensure_cursor_visible();
    }

    pub fn doc_end(&mut self, extend: bool) {
        self.history.break_coalescing();
        self.maybe_anchor(extend);
        self.cursor.offset = self.buffer.len_chars();
        if !extend {
            self.cursor.anchor = None;
        }
        self.goal_display_col = None;
        self.ensure_cursor_visible();
    }

    pub fn select_all(&mut self) {
        self.cursor.anchor = Some(0);
        self.cursor.offset = self.buffer.len_chars();
        self.history.break_coalescing();
    }

    pub fn clear_selection(&mut self) {
        self.cursor.anchor = None;
    }

    /// Place the cursor (mouse). `extend` keeps the anchor (shift-click).
    pub fn place_cursor(&mut self, offset: usize, extend: bool) {
        if extend {
            self.maybe_anchor(true);
        } else {
            self.cursor.anchor = None;
        }
        self.cursor.offset = offset.min(self.buffer.len_chars());
        self.goal_display_col = None;
        self.history.break_coalescing();
        self.ensure_cursor_visible();
    }

    pub fn scroll_by_lines(&mut self, delta: i32) {
        let total = self.buffer.line_count() as i64;
        let cur = self.scroll_line as i64;
        self.scroll_line = (cur + delta as i64).clamp(0, (total - 1).max(0)) as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed(s: &str) -> Editor {
        Editor::new(Buffer::from_text(None, s.to_string()))
    }

    #[test]
    fn typing_and_backspace() {
        let mut e = ed("");
        e.insert_char('h');
        e.insert_char('i');
        assert_eq!(e.buffer().to_string_all(), "hi");
        assert!(e.is_dirty());
        e.backspace();
        assert_eq!(e.buffer().to_string_all(), "h");
        assert_eq!(e.cursor_offset(), 1);
    }

    #[test]
    fn undo_redo_groups_typing() {
        let mut e = ed("");
        for c in "abc".chars() {
            e.insert_char(c);
        }
        e.undo();
        assert_eq!(e.buffer().to_string_all(), "");
        e.redo();
        assert_eq!(e.buffer().to_string_all(), "abc");
    }

    #[test]
    fn selection_replace_and_cut() {
        let mut e = ed("hello world");
        e.place_cursor(0, false);
        for _ in 0..5 {
            e.move_right(true);
        }
        assert_eq!(e.copy_text().as_deref(), Some("hello"));
        e.insert_char('X');
        assert_eq!(e.buffer().to_string_all(), "X world");
    }

    #[test]
    fn word_movement() {
        let mut e = ed("foo bar  baz");
        e.move_word_right(false);
        assert_eq!(e.cursor_offset(), 3);
        e.move_word_right(false);
        assert_eq!(e.cursor_offset(), 7);
        e.move_word_left(false);
        assert_eq!(e.cursor_offset(), 4);
    }

    #[test]
    fn up_down_keeps_goal_column() {
        let mut e = ed("abcd\nef\nghij");
        e.place_cursor(3, false); // line 0 col 3
        e.move_down(false);
        assert_eq!(e.cursor_line_col(), (1, 2)); // clamped to short line
        e.move_down(false);
        assert_eq!(e.cursor_line_col(), (2, 3)); // goal column restored
    }

    #[test]
    fn wide_char_columns() {
        // 'あ' is 2 cells wide.
        let e = ed("aあb");
        assert_eq!(e.display_col_of_offset(0), 0);
        assert_eq!(e.display_col_of_offset(1), 1);
        assert_eq!(e.display_col_of_offset(2), 3);
        assert_eq!(e.display_col_of_offset(3), 4);
        // clicking either cell of the wide char lands on it
        assert_eq!(e.offset_at_display_col(0, 1), 1);
        assert_eq!(e.offset_at_display_col(0, 2), 1);
        assert_eq!(e.offset_at_display_col(0, 3), 2);
        assert_eq!(e.offset_at_display_col(0, 99), 3);
    }

    #[test]
    fn tab_display_width() {
        let e = ed("a\tb");
        // 'a' col1, tab to col4 (tab_width 4), 'b' at col 4
        assert_eq!(e.display_col_of_offset(2), 4);
    }

    #[test]
    fn double_click_ranges() {
        let rope = Rope::from_str("foo bar-baz  qux");
        assert_eq!(word_range_at(&rope, 1), (0, 3)); // word
        assert_eq!(word_range_at(&rope, 3), (3, 4)); // space
        assert_eq!(word_range_at(&rope, 7), (7, 8)); // punctuation
        assert_eq!(word_range_at(&rope, 9), (8, 11)); // baz
        assert_eq!(word_range_at(&rope, 16), (13, 16)); // end-of-text selects the last run
    }

    #[test]
    fn cut_line() {
        let mut e = ed("one\ntwo\nthree");
        e.place_cursor(5, false); // in "two"
        let cut = e.cut_line_or_selection();
        assert_eq!(cut.as_deref(), Some("two\n"));
        assert_eq!(e.buffer().to_string_all(), "one\nthree");
    }
}
