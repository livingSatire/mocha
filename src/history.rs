//! Undo/redo history. Edits are char-index based; consecutive typing,
//! backspaces, and forward-deletes coalesce into one undo group.

#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub start: usize,
    pub removed: String,
    pub inserted: String,
}

impl Edit {
    pub fn inserted_len(&self) -> usize {
        self.inserted.chars().count()
    }
    pub fn removed_len(&self) -> usize {
        self.removed.chars().count()
    }
}

pub fn inverse(edit: &Edit) -> Edit {
    Edit {
        start: edit.start,
        removed: edit.inserted.clone(),
        inserted: edit.removed.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Backspace,
    Delete,
    Other,
}

pub struct History {
    undo_stack: Vec<Vec<Edit>>,
    redo_stack: Vec<Vec<Edit>>,
    last_kind: Option<EditKind>,
    last_end: usize,   // end offset after last typing insert
    last_start: usize, // start offset of last backspace/delete run
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    pub fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_kind: None,
            last_end: 0,
            last_start: 0,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_kind = None;
    }

    /// Break coalescing (after cursor movement, save, etc.).
    pub fn break_coalescing(&mut self) {
        self.last_kind = None;
    }

    fn coalesces(&self, edit: &Edit, kind: EditKind) -> bool {
        if self.last_kind != Some(kind) || self.undo_stack.is_empty() {
            return false;
        }
        match kind {
            EditKind::Typing => {
                // single non-whitespace, non-newline char typed right after
                // the previous typing position, where that previous char was
                // also non-whitespace (word-boundary undo granularity)
                let prev_ok = self
                    .undo_stack
                    .last()
                    .and_then(|g| g.last())
                    .map(|p| {
                        p.inserted
                            .chars()
                            .last()
                            .map(|c| !c.is_whitespace())
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                prev_ok
                    && edit.removed.is_empty()
                    && edit.start == self.last_end
                    && edit.inserted.chars().count() == 1
                    && edit
                        .inserted
                        .chars()
                        .next()
                        .map(|c| !c.is_whitespace())
                        .unwrap_or(false)
            }
            EditKind::Backspace => {
                edit.inserted.is_empty()
                    && edit.removed_len() == 1
                    && edit.removed != "\n"
                    && edit.start + 1 == self.last_start
            }
            EditKind::Delete => {
                edit.inserted.is_empty()
                    && edit.removed_len() == 1
                    && edit.removed != "\n"
                    && edit.start == self.last_start
            }
            EditKind::Other => false,
        }
    }

    pub fn push(&mut self, edit: Edit, kind: EditKind) {
        self.redo_stack.clear();
        let merge = self.coalesces(&edit, kind);
        match kind {
            EditKind::Typing => {
                self.last_end = edit.start + edit.inserted_len();
            }
            EditKind::Backspace | EditKind::Delete => {
                self.last_start = edit.start;
            }
            EditKind::Other => {}
        }
        self.last_kind = Some(kind);
        if merge {
            if let Some(top) = self.undo_stack.last_mut() {
                top.push(edit);
                return;
            }
        }
        self.undo_stack.push(vec![edit]);
    }

    /// Push a pre-built group (e.g. replace-all, LSP rename, completion)
    /// as a single undo step.
    pub fn push_group(&mut self, group: Vec<Edit>) {
        self.redo_stack.clear();
        self.last_kind = None;
        if !group.is_empty() {
            self.undo_stack.push(group);
        }
    }

    /// Pop the next undo group; caller applies inverses in reverse order.
    pub fn undo(&mut self) -> Option<Vec<Edit>> {
        let group = self.undo_stack.pop()?;
        self.redo_stack.push(group.clone());
        self.last_kind = None;
        Some(group)
    }

    pub fn redo(&mut self) -> Option<Vec<Edit>> {
        let group = self.redo_stack.pop()?;
        self.undo_stack.push(group.clone());
        self.last_kind = None;
        Some(group)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ins(start: usize, s: &str) -> Edit {
        Edit {
            start,
            removed: String::new(),
            inserted: s.to_string(),
        }
    }
    fn del(start: usize, s: &str) -> Edit {
        Edit {
            start,
            removed: s.to_string(),
            inserted: String::new(),
        }
    }

    #[test]
    fn typing_coalesces_but_space_breaks() {
        let mut h = History::new();
        h.push(ins(0, "a"), EditKind::Typing);
        h.push(ins(1, "b"), EditKind::Typing);
        h.push(ins(2, " "), EditKind::Typing);
        h.push(ins(3, "c"), EditKind::Typing);
        // groups: "ab", " ", "c"
        assert_eq!(h.undo_stack.len(), 3);
        let g = h.undo().unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].inserted, "c");
    }

    #[test]
    fn backspace_coalesces() {
        let mut h = History::new();
        h.push(del(2, "c"), EditKind::Backspace);
        h.push(del(1, "b"), EditKind::Backspace);
        assert_eq!(h.undo_stack.len(), 1);
        assert_eq!(h.undo().unwrap().len(), 2);
    }

    #[test]
    fn newline_breaks_typing() {
        let mut h = History::new();
        h.push(ins(0, "a"), EditKind::Typing);
        h.push(ins(1, "\n"), EditKind::Typing);
        h.push(ins(2, "b"), EditKind::Typing);
        assert_eq!(h.undo_stack.len(), 3);
    }

    #[test]
    fn push_after_undo_clears_redo() {
        let mut h = History::new();
        h.push(ins(0, "x"), EditKind::Other);
        let _ = h.undo();
        assert!(h.can_redo());
        h.push(ins(0, "y"), EditKind::Other);
        assert!(!h.can_redo());
        assert!(h.redo().is_none());
    }

    #[test]
    fn inverse_swaps() {
        let e = Edit {
            start: 3,
            removed: "old".into(),
            inserted: "new".into(),
        };
        let i = inverse(&e);
        assert_eq!(i.removed, "new");
        assert_eq!(i.inserted, "old");
        assert_eq!(inverse(&i), e);
    }
}
