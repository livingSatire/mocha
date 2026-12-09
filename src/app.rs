//! Application state machine: tabs, explorer focus, overlays (finder,
//! search, prompts, completion…), key/mouse dispatch, autosave backups,
//! and LSP synchronisation. Rendering lives in `ui.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::backup;
use crate::buffer::Buffer;
use crate::clipboard::Clipboard;
use crate::config::{self, Config};
use crate::editor::Editor;
use crate::filetree::FileTree;
use crate::finder::FinderState;
use crate::highlight::Highlighter;
use crate::history::Edit;
use crate::lsp::{
    self, Diagnostic, LspClient, LspEvent, LspPosition, LspSeverity, TextEdit,
};
use crate::search::{self, ProjectMatch, TextMatch};
use crate::theme::Theme;

pub struct Tab {
    pub id: u64,
    pub editor: Editor,
    pub lsp_open: bool,
    pub lsp_version: i64,
    pub lsp_synced_editor_version: u64,
}

impl Tab {
    pub fn title(&self) -> String {
        self.editor.title()
    }
    pub fn path(&self) -> Option<&Path> {
        self.editor.path()
    }
    pub fn is_dirty(&self) -> bool {
        self.editor.is_dirty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneFocus {
    Editor,
    Explorer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFocus {
    Query,
    Replacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    File,
    Project,
}

pub struct SearchState {
    pub query: String,
    pub replacement: String,
    pub focus: SearchFocus,
    pub scope: SearchScope,
    pub use_regex: bool,
    pub matches: Vec<TextMatch>,
    pub current: usize,
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    QuitApp,
    CloseTab(u64),
    DeletePath(PathBuf),
}

#[derive(Debug, Clone)]
pub enum InputKind {
    SaveAs,
    NewFile,
    NewFolder,
    RenamePath(PathBuf),
    LspRename,
}

#[derive(Debug, Clone)]
pub struct InputState {
    pub kind: InputKind,
    pub value: String,
}

impl InputState {
    pub fn prompt_label(&self) -> &'static str {
        match self.kind {
            InputKind::SaveAs => "Save as",
            InputKind::NewFile => "New file",
            InputKind::NewFolder => "New folder",
            InputKind::RenamePath(_) => "Rename to",
            InputKind::LspRename => "Rename symbol to",
        }
    }
}

pub enum Overlay {
    None,
    Finder(FinderState),
    Search(SearchState),
    ProjectResults {
        state: SearchState,
        matches: Vec<ProjectMatch>,
        selected: usize,
    },
    Confirm {
        prompt: String,
        action: ConfirmAction,
    },
    Help,
    Hover {
        text: String,
    },
    Completion {
        items: Vec<lsp::CompletionItem>,
        selected: usize,
    },
    Input(InputState),
}

pub struct App {
    pub config: Config,
    pub theme: Theme,
    pub project_root: PathBuf,
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_tab_id: u64,
    next_untitled: u32,
    pub focus: PaneFocus,
    pub sidebar_visible: bool,
    pub tree: FileTree,
    pub overlay: Overlay,
    pub status: Option<String>,
    status_until: Option<Instant>,
    pub clipboard: Clipboard,
    pub should_quit: bool,
    pub state_dir: PathBuf,
    highlighter: Highlighter,
    hl_cache: Option<(u64, u64, usize, usize, usize, Vec<Line<'static>>)>,
    pub lsp: Option<LspClient>,
    pub diagnostics: HashMap<String, Vec<Diagnostic>>,
    last_search_query: String,
    last_backup_check: Instant,
    // written by ui::draw for mouse hit-testing
    pub last_tab_rects: Vec<Rect>,
    pub last_tab_close_rects: Vec<Option<Rect>>,
    pub last_sidebar_area: Option<Rect>,
    pub last_editor_area: Option<Rect>,
    pub last_tree_start: usize,
    pub tree_scroll: usize,
    pub last_cursor_rect: Option<Rect>,
}

impl App {
    pub fn new(
        paths: Vec<PathBuf>,
        config: Config,
        theme: Theme,
        config_warning: Option<String>,
    ) -> Self {
        let state_dir = config::ensure_state_dirs().unwrap_or_else(|_| config::state_dir());
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        // Project root: first directory argument, else first file's parent,
        // else cwd.
        let mut root: Option<PathBuf> = None;
        for p in &paths {
            if p.is_dir() {
                root = Some(backup::absolute_lexical(p));
                break;
            }
        }
        if root.is_none() {
            for p in &paths {
                let abs = backup::absolute_lexical(p);
                if let Some(parent) = abs.parent() {
                    root = Some(parent.to_path_buf());
                    break;
                }
            }
        }
        let project_root = root.unwrap_or(cwd);

        let tree = FileTree::build(&project_root).unwrap_or_else(|_| FileTree {
            root: project_root.clone(),
            nodes: Vec::new(),
            selected: 0,
        });

        let mut app = Self {
            config,
            theme,
            project_root,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            next_untitled: 1,
            focus: PaneFocus::Editor,
            sidebar_visible: true,
            tree,
            overlay: Overlay::None,
            status: config_warning,
            status_until: Some(Instant::now() + Duration::from_secs(10)),
            clipboard: Clipboard::new(),
            should_quit: false,
            state_dir,
            highlighter: Highlighter::new(),
            hl_cache: None,
            lsp: None,
            diagnostics: HashMap::new(),
            last_search_query: String::new(),
            last_backup_check: Instant::now(),
            last_tab_rects: Vec::new(),
            last_tab_close_rects: Vec::new(),
            last_sidebar_area: None,
            last_editor_area: None,
            last_tree_start: 0,
            tree_scroll: 0,
            last_cursor_rect: None,
        };

        let mut recovery_status: Option<String> = None;
        for p in &paths {
            if p.is_dir() {
                continue;
            }
            if app.open_file(p) {
                recovery_status = Some(format!(
                    "Recovered autosave backup for {} (unsaved changes restored)",
                    p.display()
                ));
            }
        }
        if app.tabs.is_empty() {
            app.new_untitled_tab();
        }
        app.active = 0;

        // Start rust-analyzer if configured; failure is a status note only.
        let server = app.config.lsp.server_path.clone();
        let log_path = config::lsp_log_path();
        match LspClient::spawn(&server, &log_path) {
            Ok(client) => {
                let root_uri = lsp::uri_from_path(&app.project_root);
                client.initialize(&root_uri);
                app.lsp = Some(client);
            }
            Err(e) => {
                app.set_status(format!("LSP unavailable: {e}"));
            }
        }
        // Recovery news outranks the LSP startup note.
        if let Some(msg) = recovery_status {
            app.set_status(msg);
        }
        app
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status = Some(msg.into());
        self.status_until = Some(Instant::now() + Duration::from_secs(6));
    }

    fn make_editor(&self, buffer: Buffer) -> Editor {
        let mut e = Editor::new(buffer);
        e.tab_width = self.config.editor.tab_width;
        e.scroll_margin = self.config.editor.scroll_margin;
        e
    }

    fn buffer_for_path(&self, path: &Path) -> (Buffer, bool) {
        let abs = backup::absolute_lexical(path);
        if backup::backup_is_newer(&self.state_dir, &abs) {
            if let Some(text) = backup::read_backup(&self.state_dir, &abs) {
                let disk = std::fs::read_to_string(&abs).unwrap_or_default();
                if text != disk {
                    return (Buffer::from_recovered(abs, text), true);
                }
            }
        }
        match Buffer::open(&abs) {
            Ok(b) => (b, false),
            Err(_) => (Buffer::from_text(Some(abs), String::new()), false),
        }
    }

    /// Open a file in a tab (activating it if already open).
    /// Returns true when an autosave backup was recovered.
    pub fn open_file(&mut self, path: &Path) -> bool {
        let abs = backup::absolute_lexical(path);
        if let Some(idx) = self.tab_index_for_path(&abs) {
            self.activate_tab(idx);
            return false;
        }
        let (buffer, recovered) = self.buffer_for_path(&abs);
        let editor = self.make_editor(buffer);
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(Tab {
            id,
            editor,
            lsp_open: false,
            lsp_version: 0,
            lsp_synced_editor_version: u64::MAX,
        });
        self.active = self.tabs.len() - 1;
        self.tree.reveal(&abs);
        let idx = self.active;
        self.ensure_lsp_open(idx);
        recovered
    }

    pub fn new_untitled_tab(&mut self) {
        let label = format!("Untitled-{}", self.next_untitled);
        self.next_untitled += 1;
        let mut buffer = Buffer::untitled();
        buffer.set_untitled_label(label);
        let editor = self.make_editor(buffer);
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(Tab {
            id,
            editor,
            lsp_open: false,
            lsp_version: 0,
            lsp_synced_editor_version: u64::MAX,
        });
        self.active = self.tabs.len() - 1;
    }

    pub fn tab_index_for_path(&self, path: &Path) -> Option<usize> {
        let abs = backup::absolute_lexical(path);
        self.tabs
            .iter()
            .position(|t| t.path().is_some_and(|p| backup::absolute_lexical(p) == abs))
    }

    pub fn activate_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active {
            if index < self.tabs.len() {
                self.active = index;
            }
            return;
        }
        self.flush_lsp(self.active);
        self.active = index;
        self.focus = PaneFocus::Editor;
        let path = self.tabs[self.active].path().map(|p| p.to_path_buf());
        if let Some(p) = path {
            self.tree.reveal(&p);
        }
        self.ensure_lsp_open(self.active);
    }

    pub fn next_tab(&mut self) {
        if self.tabs.len() > 1 {
            let n = (self.active + 1) % self.tabs.len();
            self.activate_tab(n);
        }
    }

    pub fn previous_tab(&mut self) {
        if self.tabs.len() > 1 {
            let n = if self.active == 0 {
                self.tabs.len() - 1
            } else {
                self.active - 1
            };
            self.activate_tab(n);
        }
    }

    pub fn close_active_tab(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        let tab = &self.tabs[self.active];
        if tab.is_dirty() {
            let title = tab.title();
            let id = tab.id;
            self.overlay = Overlay::Confirm {
                prompt: format!("Close {title} with unsaved changes?"),
                action: ConfirmAction::CloseTab(id),
            };
        } else {
            let idx = self.active;
            self.close_tab_force(idx);
        }
    }

    pub fn close_tab_force(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.flush_lsp(index);
        let tab = self.tabs.remove(index);
        if tab.lsp_open {
            if let (Some(client), Some(p)) = (&self.lsp, tab.path()) {
                client.did_close(&lsp::uri_from_path(p));
            }
        }
        if self.tabs.is_empty() {
            self.new_untitled_tab();
            return;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        self.ensure_lsp_open(self.active);
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active.min(self.tabs.len().saturating_sub(1))]
    }

    pub fn active_editor(&self) -> &Editor {
        &self.active_tab().editor
    }

    pub fn active_editor_mut(&mut self) -> &mut Editor {
        let idx = self.active;
        &mut self.tabs[idx].editor
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
        if !self.sidebar_visible && self.focus == PaneFocus::Explorer {
            self.focus = PaneFocus::Editor;
        }
    }

    pub fn focus_explorer(&mut self) {
        if self.sidebar_visible {
            self.focus = PaneFocus::Explorer;
        }
    }

    pub fn focus_editor(&mut self) {
        self.focus = PaneFocus::Editor;
    }

    // ----- save / quit -----

    pub fn save_current(&mut self) {
        let idx = self.active;
        if self.tabs[idx].path().is_none() {
            self.overlay = Overlay::Input(InputState {
                kind: InputKind::SaveAs,
                value: String::new(),
            });
            return;
        }
        self.flush_lsp(idx);
        match self.tabs[idx].editor.save() {
            Ok(()) => {
                let p = self.tabs[idx].path().unwrap().to_path_buf();
                backup::clear_backup(&self.state_dir, &p);
                if let Some(client) = &self.lsp {
                    client.did_save(&lsp::uri_from_path(&p));
                }
                self.set_status(format!("Saved {}", p.display()));
            }
            Err(e) => self.set_status(format!("Save failed: {e}")),
        }
    }

    fn save_as_submit(&mut self, raw: &str) -> Result<(), String> {
        let name = raw.trim();
        if name.is_empty() {
            return Err("file name is empty".to_string());
        }
        let target = resolve_relative(&self.project_root, Path::new(name));
        let idx = self.active;
        let old_path = self.tabs[idx].path().map(|p| p.to_path_buf());
        self.tabs[idx]
            .editor
            .save_as(target.clone())
            .map_err(|e| format!("save failed: {e}"))?;
        backup::clear_backup(&self.state_dir, &target);
        if let Some(client) = &self.lsp {
            if let Some(old) = &old_path {
                if *old != target && self.tabs[idx].lsp_open {
                    client.did_close(&lsp::uri_from_path(old));
                    self.tabs[idx].lsp_open = false;
                }
            }
            client.did_save(&lsp::uri_from_path(&target));
        }
        self.tree.reveal(&target);
        self.ensure_lsp_open(idx);
        Ok(())
    }

    pub fn request_quit(&mut self) {
        let dirty: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.is_dirty())
            .map(|t| t.title())
            .collect();
        if dirty.is_empty() {
            self.should_quit = true;
        } else {
            self.overlay = Overlay::Confirm {
                prompt: format!(
                    "Unsaved changes in {} — quit anyway?",
                    dirty.join(", ")
                ),
                action: ConfirmAction::QuitApp,
            };
        }
    }

    pub fn shutdown_lsp(&mut self) {
        if let Some(client) = self.lsp.take() {
            client.shutdown();
        }
    }

    // ----- LSP -----

    fn ensure_lsp_open(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let (uri, text, version) = {
            let tab = &self.tabs[idx];
            if tab.lsp_open {
                return;
            }
            let Some(path) = tab.path() else { return };
            (
                lsp::uri_from_path(path),
                tab.editor.buffer().to_string_all(),
                tab.editor.version,
            )
        };
        if let Some(client) = &self.lsp {
            client.did_open(&uri, 1, &text);
            self.tabs[idx].lsp_open = true;
            self.tabs[idx].lsp_version = 1;
            self.tabs[idx].lsp_synced_editor_version = version;
        }
    }

    fn flush_lsp(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let (uri, text, ev) = {
            let tab = &self.tabs[idx];
            if !tab.lsp_open || tab.lsp_synced_editor_version == tab.editor.version {
                return;
            }
            let Some(path) = tab.path() else { return };
            (
                lsp::uri_from_path(path),
                tab.editor.buffer().to_string_all(),
                tab.editor.version,
            )
        };
        if let Some(client) = &self.lsp {
            self.tabs[idx].lsp_version += 1;
            let v = self.tabs[idx].lsp_version;
            client.did_change(&uri, v, &text);
            self.tabs[idx].lsp_synced_editor_version = ev;
        }
    }

    fn sync_active_lsp(&mut self, now: Instant) {
        let idx = self.active;
        if idx >= self.tabs.len() {
            return;
        }
        let tab = &self.tabs[idx];
        if tab.lsp_open
            && tab.lsp_synced_editor_version != tab.editor.version
            && now.duration_since(tab.editor.last_edit_at) >= Duration::from_millis(300)
        {
            self.flush_lsp(idx);
        }
    }

    fn poll_lsp(&mut self) {
        let events: Vec<LspEvent> = match &self.lsp {
            Some(c) => c.poll(),
            None => Vec::new(),
        };
        for ev in events {
            match ev {
                LspEvent::Initialized => {
                    for i in 0..self.tabs.len() {
                        self.ensure_lsp_open(i);
                    }
                }
                LspEvent::Diagnostics { uri, diagnostics } => {
                    self.diagnostics.insert(uri, diagnostics);
                }
                LspEvent::Hover { text } => {
                    if let Some(t) = text.filter(|s| !s.trim().is_empty()) {
                        self.overlay = Overlay::Hover { text: t };
                    }
                }
                LspEvent::Definition { locations } => {
                    if let Some(loc) = locations.first() {
                        if let Some(path) = lsp::path_from_uri(&loc.uri) {
                            self.open_file(&path);
                            let off = lsp::position_to_offset(
                                self.active_editor().rope(),
                                loc.range.start,
                            );
                            self.active_editor_mut().place_cursor(off, false);
                            self.set_status(format!("Definition: {}", path.display()));
                        }
                    } else {
                        self.set_status("No definition found");
                    }
                }
                LspEvent::Completion { items } => {
                    if items.is_empty() {
                        self.set_status("No completions");
                    } else {
                        self.overlay = Overlay::Completion {
                            items,
                            selected: 0,
                        };
                    }
                }
                LspEvent::RenameEdits { edits } => self.apply_rename_edits(edits),
                LspEvent::ServerExited(msg) => {
                    self.lsp = None;
                    for t in self.tabs.iter_mut() {
                        t.lsp_open = false;
                    }
                    self.set_status(format!(
                        "Language server exited ({msg}); editing continues without LSP"
                    ));
                }
            }
        }
    }

    fn apply_rename_edits(&mut self, edits: Vec<(String, Vec<TextEdit>)>) {
        let mut changed = 0usize;
        for (uri, tedits) in edits {
            let Some(path) = lsp::path_from_uri(&uri) else {
                continue;
            };
            if let Some(idx) = self.tab_index_for_path(&path) {
                let mut hist_edits: Vec<Edit> = Vec::new();
                {
                    let editor = &self.tabs[idx].editor;
                    for te in &tedits {
                        let s = lsp::position_to_offset(editor.rope(), te.range.start);
                        let e = lsp::position_to_offset(editor.rope(), te.range.end);
                        hist_edits.push(Edit {
                            start: s,
                            removed: editor.buffer().text_range(s, e),
                            inserted: te.new_text.clone(),
                        });
                    }
                }
                let cursor = self.tabs[idx].editor.cursor_offset();
                self.tabs[idx].editor.apply_edits_group(hist_edits, cursor);
                changed += 1;
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let rope = ropey::Rope::from_str(&text);
                let pairs: Vec<(usize, usize, String)> = tedits
                    .iter()
                    .map(|te| {
                        (
                            lsp::position_to_offset(&rope, te.range.start),
                            lsp::position_to_offset(&rope, te.range.end),
                            te.new_text.clone(),
                        )
                    })
                    .collect();
                let _ = backup::write_backup(&self.state_dir, &path, &text);
                let new_text = apply_edits_to_text(&text, pairs);
                if std::fs::write(&path, new_text).is_ok() {
                    changed += 1;
                }
            }
        }
        if changed > 0 {
            self.set_status(format!("Renamed in {changed} file(s)"));
        } else {
            self.set_status("Rename applied to no files");
        }
    }

    fn current_uri_pos(&self) -> Option<(String, LspPosition)> {
        let editor = self.active_editor();
        let path = editor.path()?;
        Some((
            lsp::uri_from_path(path),
            lsp::offset_to_position(editor.rope(), editor.cursor_offset()),
        ))
    }

    fn request_hover(&mut self) {
        match (self.lsp.as_ref(), self.current_uri_pos()) {
            (Some(client), Some((uri, pos))) => client.hover(&uri, pos),
            _ => self.set_status("Hover unavailable (no LSP / no file)"),
        }
    }

    fn request_definition(&mut self) {
        match (self.lsp.as_ref(), self.current_uri_pos()) {
            (Some(client), Some((uri, pos))) => client.definition(&uri, pos),
            _ => self.set_status("Go-to-definition unavailable (no LSP / no file)"),
        }
    }

    fn request_completion(&mut self) {
        match (self.lsp.as_ref(), self.current_uri_pos()) {
            (Some(client), Some((uri, pos))) => client.completion(&uri, pos),
            _ => self.set_status("Completion unavailable (no LSP / no file)"),
        }
    }

    fn apply_completion(&mut self, item: &lsp::CompletionItem) {
        let text = item
            .new_text
            .clone()
            .or_else(|| item.insert_text.clone())
            .unwrap_or_else(|| item.label.clone());
        let editor = self.active_editor_mut();
        let (start, end) = if let Some(range) = item.range {
            (
                lsp::position_to_offset(editor.rope(), range.start),
                lsp::position_to_offset(editor.rope(), range.end),
            )
        } else {
            // word prefix before the cursor
            let cur = editor.cursor_offset();
            let rope = editor.rope();
            let mut s = cur;
            while s > 0 {
                let c = rope.char(s - 1);
                if c.is_alphanumeric() || c == '_' {
                    s -= 1;
                } else {
                    break;
                }
            }
            (s, cur)
        };
        editor.replace_range(start, end, &text, crate::history::EditKind::Other);
    }

    pub fn diagnostic_counts_for_active(&self) -> (usize, usize, usize, usize) {
        let mut counts = (0usize, 0usize, 0usize, 0usize); // err warn info hint
        if let Some(path) = self.active_editor().path() {
            if let Some(diags) = self.diagnostics.get(&lsp::uri_from_path(path)) {
                for d in diags {
                    match d.severity {
                        LspSeverity::Error => counts.0 += 1,
                        LspSeverity::Warning => counts.1 += 1,
                        LspSeverity::Information => counts.2 += 1,
                        LspSeverity::Hint => counts.3 += 1,
                    }
                }
            }
        }
        counts
    }

    pub fn diagnostics_for_active(&self) -> Vec<Diagnostic> {
        if let Some(path) = self.active_editor().path() {
            self.diagnostics
                .get(&lsp::uri_from_path(path))
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    // ----- backups / tick -----

    pub fn on_tick(&mut self, now: Instant) {
        self.poll_lsp();
        self.sync_active_lsp(now);
        if now.duration_since(self.last_backup_check) >= Duration::from_secs(1) {
            self.last_backup_check = now;
            let state_dir = self.state_dir.clone();
            for tab in self.tabs.iter() {
                if !tab.is_dirty() {
                    continue;
                }
                let Some(path) = tab.path() else { continue };
                let text = tab.editor.buffer().to_string_all();
                if backup::read_backup(&state_dir, path).as_deref() != Some(text.as_str()) {
                    let _ = backup::write_backup(&state_dir, path, &text);
                }
            }
        }
        if let Some(until) = self.status_until {
            if now >= until {
                self.status = None;
                self.status_until = None;
            }
        }
    }

    // ----- highlight cache (called from ui::draw) -----

    pub fn visible_lines(&mut self, first: usize, count: usize) -> Vec<Line<'static>> {
        let (tab_id, version, tab_width) = {
            let tab = self.active_tab();
            (tab.id, tab.editor.version, tab.editor.tab_width)
        };
        if let Some((id, ver, f, c, tw, lines)) = &self.hl_cache {
            if *id == tab_id && *ver == version && *f == first && *c == count && *tw == tab_width
            {
                return lines.clone();
            }
        }
        let (rope, path) = {
            let editor = self.active_editor();
            (editor.rope().clone(), editor.path().map(|p| p.to_path_buf()))
        };
        let lines = self.highlighter.highlight_lines(
            &rope,
            path.as_deref(),
            first,
            count,
            tab_width,
            &self.theme,
        );
        self.hl_cache = Some((tab_id, version, first, count, tab_width, lines.clone()));
        lines
    }

    // ----- explorer operations -----

    fn explorer_parent_for_new(&self) -> PathBuf {
        match self.tree.selected_path() {
            Some(p) if p.is_dir() => p,
            Some(p) => p
                .parent()
                .map(|x| x.to_path_buf())
                .unwrap_or_else(|| self.project_root.clone()),
            None => self.project_root.clone(),
        }
    }

    fn explorer_submit_new_file(&mut self, name: &str) -> Result<(), String> {
        let parent = self.explorer_parent_for_new();
        let target = resolve_explorer_target(&parent, name)?;
        if target.exists() {
            return Err(format!("{} already exists", target.display()));
        }
        if let Some(p) = target.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        std::fs::File::create(&target)
            .map_err(|e| format!("cannot create file: {e}"))?;
        self.tree.refresh().map_err(|e| e.to_string())?;
        self.open_file(&target);
        self.focus = PaneFocus::Editor;
        Ok(())
    }

    fn explorer_submit_new_folder(&mut self, name: &str) -> Result<(), String> {
        let parent = self.explorer_parent_for_new();
        let target = resolve_explorer_target(&parent, name)?;
        if target.exists() {
            return Err(format!("{} already exists", target.display()));
        }
        std::fs::create_dir_all(&target).map_err(|e| format!("cannot create folder: {e}"))?;
        self.tree.refresh().map_err(|e| e.to_string())?;
        Ok(())
    }

    fn explorer_submit_rename(&mut self, old: &Path, name: &str) -> Result<(), String> {
        let parent = old
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.project_root.clone());
        let target = resolve_explorer_target(&parent, name)?;
        if target.exists() {
            return Err(format!("{} already exists", target.display()));
        }
        std::fs::rename(old, &target).map_err(|e| format!("rename failed: {e}"))?;
        // re-point any open tabs at the new path (prefix for directories)
        for tab in self.tabs.iter_mut() {
            if let Some(p) = tab.path() {
                if let Ok(rest) = p.strip_prefix(old) {
                    let newp = target.join(rest);
                    let was_open = tab.lsp_open;
                    tab.editor.set_path(newp.clone());
                    if was_open {
                        tab.lsp_open = false;
                        tab.lsp_synced_editor_version = u64::MAX;
                    }
                }
            }
        }
        let idx = self.active;
        self.ensure_lsp_open(idx);
        self.tree.refresh().map_err(|e| e.to_string())?;
        self.tree.reveal(&target);
        Ok(())
    }

    fn delete_path_now(&mut self, path: &Path) {
        let result = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        match result {
            Ok(()) => {
                // close tabs pointing at (or inside) the deleted path
                let mut idxs: Vec<usize> = Vec::new();
                for (i, t) in self.tabs.iter().enumerate() {
                    if let Some(p) = t.path() {
                        if p == path || p.starts_with(path) {
                            idxs.push(i);
                        }
                    }
                }
                for i in idxs.into_iter().rev() {
                    self.close_tab_force(i);
                }
                backup::clear_backup(&self.state_dir, path);
                let _ = self.tree.refresh();
                self.set_status(format!("Deleted {}", path.display()));
            }
            Err(e) => self.set_status(format!("Delete failed: {e}")),
        }
    }

    pub fn refresh_tree(&mut self) {
        match self.tree.refresh() {
            Ok(()) => self.set_status("Explorer refreshed"),
            Err(e) => self.set_status(format!("Refresh failed: {e}")),
        }
    }

    // ----- search -----

    fn open_search(&mut self, focus: SearchFocus, scope: SearchScope) {
        let mut state = SearchState {
            query: self.last_search_query.clone(),
            replacement: String::new(),
            focus,
            scope,
            use_regex: false,
            matches: Vec::new(),
            current: 0,
        };
        state.matches = self.search_matches_for(&state.query, false);
        state.current = search::next_match_index(
            &state.matches,
            self.active_editor().cursor_offset(),
        )
        .unwrap_or(0);
        self.overlay = Overlay::Search(state);
    }

    fn search_matches_for(&self, query: &str, use_regex: bool) -> Vec<TextMatch> {
        search::find_all(self.active_editor().rope(), query, use_regex)
    }

    fn jump_to_match(&mut self, m: &TextMatch) {
        let editor = self.active_editor_mut();
        editor.place_cursor(m.end, false);
        editor.cursor.anchor = Some(m.start);
        editor.history_break();
    }

    fn search_replace_current(&mut self, state: &mut SearchState) {
        let text = self.active_editor().buffer().to_string_all();
        let (matches, replacements) =
            search::compute_matches(&text, &state.query, &state.replacement, state.use_regex);
        if matches.is_empty() {
            state.matches = Vec::new();
            state.current = 0;
            return;
        }
        let idx = state.current.min(matches.len() - 1);
        let m = matches[idx].clone();
        self.active_editor_mut()
            .replace_range(m.start, m.end, &replacements[idx], crate::history::EditKind::Other);
        state.matches = search::find_all(
            self.active_editor().rope(),
            &state.query,
            state.use_regex,
        );
        state.current = idx.min(state.matches.len().saturating_sub(1));
    }

    fn search_replace_all(&mut self, state: &mut SearchState) -> usize {
        let n = search::replace_all_in_editor(
            self.active_editor_mut(),
            &state.query,
            &state.replacement,
            state.use_regex,
        );
        state.matches =
            self.search_matches_for(&state.query, state.use_regex);
        state.current = 0;
        n
    }

    fn project_replace_all(&mut self, query: &str, replacement: &str, use_regex: bool) -> usize {
        let hits = search::search_project(&self.project_root, query, use_regex);
        let mut files: Vec<PathBuf> = Vec::new();
        for h in &hits {
            if !files.contains(&h.path) {
                files.push(h.path.clone());
            }
        }
        let mut total = 0usize;
        for f in files {
            if let Some(idx) = self.tab_index_for_path(&f) {
                total += search::replace_all_in_editor(
                    {
                        let idx2 = idx;
                        &mut self.tabs[idx2].editor
                    },
                    query,
                    replacement,
                    use_regex,
                );
            } else if let Ok(n) = search::replace_in_file_on_disk(
                &f,
                &self.state_dir.clone(),
                query,
                replacement,
                use_regex,
            ) {
                total += n;
            }
        }
        total
    }

    // ----- input / paste -----

    pub fn on_paste(&mut self, text: String) {
        let single_line: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        match std::mem::replace(&mut self.overlay, Overlay::None) {
            Overlay::Finder(mut st) => {
                let q = format!("{}{single_line}", st.query);
                st.set_query(&q);
                self.overlay = Overlay::Finder(st);
            }
            Overlay::Input(mut st) => {
                st.value.push_str(&single_line);
                self.overlay = Overlay::Input(st);
            }
            Overlay::Search(mut st) => {
                match st.focus {
                    SearchFocus::Query => st.query.push_str(&single_line),
                    SearchFocus::Replacement => st.replacement.push_str(&single_line),
                }
                if st.scope == SearchScope::File {
                    st.matches = self.search_matches_for(&st.query, st.use_regex);
                    st.current = 0;
                }
                self.overlay = Overlay::Search(st);
            }
            other => {
                self.overlay = other;
                if self.focus == PaneFocus::Editor {
                    self.active_editor_mut().insert_str(&text);
                }
            }
        }
    }

    // ----- key dispatch -----

    fn take_overlay(&mut self) -> Overlay {
        std::mem::replace(&mut self.overlay, Overlay::None)
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        match self.take_overlay() {
            Overlay::None => {}
            Overlay::Hover { .. } => {
                if key.code == KeyCode::Esc {
                    return;
                }
                // any other key closes the popup and falls through
            }
            Overlay::Finder(state) => {
                if self.finder_key(state, key) {
                    return;
                }
            }
            Overlay::Input(state) => {
                if self.input_key(state, key) {
                    return;
                }
            }
            Overlay::Search(state) => {
                if self.search_key(state, key) {
                    return;
                }
            }
            Overlay::ProjectResults {
                state,
                matches,
                selected,
            } => {
                if self.project_results_key(state, matches, selected, key) {
                    return;
                }
            }
            Overlay::Confirm { prompt, action } => {
                self.confirm_key(prompt, action, key);
                return;
            }
            Overlay::Help => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return,
                KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL) => return,
                _ => return, // swallow other keys while help is open
            },
            Overlay::Completion { items, mut selected } => {
                let consumed = match key.code {
                    KeyCode::Esc => true,
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        self.overlay = Overlay::Completion { items, selected };
                        true
                    }
                    KeyCode::Down => {
                        if selected + 1 < items.len() {
                            selected += 1;
                        }
                        self.overlay = Overlay::Completion { items, selected };
                        true
                    }
                    KeyCode::Enter => {
                        if let Some(item) = items.get(selected).cloned() {
                            self.apply_completion(&item);
                        }
                        true
                    }
                    _ => false,
                };
                if consumed {
                    return;
                }
                // fall through: typed char inserts, popup already closed
            }
        }
        self.dispatch_key(key);
    }

    /// Returns true when the key was consumed by the finder.
    fn finder_key(&mut self, mut state: FinderState, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => true,
            KeyCode::Enter => {
                if let Some(p) = state.selected_path().cloned() {
                    self.open_file(&p);
                    self.focus = PaneFocus::Editor;
                }
                true
            }
            KeyCode::Up => {
                state.move_selection(-1);
                self.overlay = Overlay::Finder(state);
                true
            }
            KeyCode::Down => {
                state.move_selection(1);
                self.overlay = Overlay::Finder(state);
                true
            }
            KeyCode::Backspace => {
                state.query.pop();
                let q = state.query.clone();
                state.set_query(&q);
                self.overlay = Overlay::Finder(state);
                true
            }
            KeyCode::Char('u') if ctrl => {
                state.set_query("");
                self.overlay = Overlay::Finder(state);
                true
            }
            KeyCode::Char('n') if ctrl => {
                state.move_selection(1);
                self.overlay = Overlay::Finder(state);
                true
            }
            KeyCode::Char('p') if ctrl => {
                state.move_selection(-1);
                self.overlay = Overlay::Finder(state);
                true
            }
            KeyCode::Char('q') if ctrl => {
                self.overlay = Overlay::Finder(state);
                self.request_quit();
                true
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                let q = format!("{}{c}", state.query);
                state.set_query(&q);
                self.overlay = Overlay::Finder(state);
                true
            }
            _ => {
                self.overlay = Overlay::Finder(state);
                true
            }
        }
    }

    /// Returns true when consumed.
    fn input_key(&mut self, mut state: InputState, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => true,
            KeyCode::Char('g') if ctrl => true,
            KeyCode::Backspace => {
                state.value.pop();
                self.overlay = Overlay::Input(state);
                true
            }
            KeyCode::Char('u') if ctrl => {
                state.value.clear();
                self.overlay = Overlay::Input(state);
                true
            }
            KeyCode::Enter => {
                let value = state.value.clone();
                let result = match &state.kind {
                    InputKind::SaveAs => self.save_as_submit(&value),
                    InputKind::NewFile => self.explorer_submit_new_file(&value),
                    InputKind::NewFolder => self.explorer_submit_new_folder(&value),
                    InputKind::RenamePath(old) => {
                        let old = old.clone();
                        self.explorer_submit_rename(&old, &value)
                    }
                    InputKind::LspRename => {
                        match self.current_uri_pos() {
                            Some((uri, pos)) => {
                                if let Some(client) = &self.lsp {
                                    client.rename(&uri, pos, value.trim());
                                    self.set_status("Rename requested…");
                                } else {
                                    self.set_status("No LSP server for rename");
                                }
                                Ok(())
                            }
                            None => Err("rename needs a saved file".to_string()),
                        }
                    }
                };
                match result {
                    Ok(()) => true,
                    Err(e) => {
                        self.set_status(e);
                        self.overlay = Overlay::Input(state);
                        true
                    }
                }
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                state.value.push(c);
                self.overlay = Overlay::Input(state);
                true
            }
            _ => {
                self.overlay = Overlay::Input(state);
                true
            }
        }
    }

    fn search_key(&mut self, mut state: SearchState, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                self.last_search_query = state.query.clone();
                true
            }
            KeyCode::Char('q') if ctrl => {
                self.request_quit();
                true
            }
            KeyCode::Tab => {
                state.focus = match state.focus {
                    SearchFocus::Query => SearchFocus::Replacement,
                    SearchFocus::Replacement => SearchFocus::Query,
                };
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Char('t') if alt => {
                state.scope = match state.scope {
                    SearchScope::File => SearchScope::Project,
                    SearchScope::Project => SearchScope::File,
                };
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Char('r') if alt => {
                state.use_regex = !state.use_regex;
                if state.scope == SearchScope::File {
                    state.matches = self.search_matches_for(&state.query, state.use_regex);
                    state.current = 0;
                }
                self.set_status(if state.use_regex {
                    "Search: regex on"
                } else {
                    "Search: plain text"
                });
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Char('n') if alt => {
                // next match (also F3 below)
                if state.scope == SearchScope::File {
                    if let Some(idx) = search::next_match_index(
                        &state.matches,
                        self.active_editor().cursor_offset(),
                    ) {
                        state.current = idx;
                        if let Some(m) = state.matches.get(idx).cloned() {
                            self.jump_to_match(&m);
                        }
                    }
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Char('p') if alt => {
                // previous match
                if state.scope == SearchScope::File {
                    if let Some(idx) = search::prev_match_index(
                        &state.matches,
                        self.active_editor().cursor_offset(),
                    ) {
                        state.current = idx;
                        if let Some(m) = state.matches.get(idx).cloned() {
                            self.jump_to_match(&m);
                        }
                    }
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::F(3) => {
                // refresh matches then advance
                if state.scope == SearchScope::File {
                    state.matches = self.search_matches_for(&state.query, state.use_regex);
                    if let Some(idx) = search::next_match_index(
                        &state.matches,
                        self.active_editor().cursor_offset(),
                    ) {
                        state.current = idx;
                        if let Some(m) = state.matches.get(idx).cloned() {
                            self.jump_to_match(&m);
                        }
                    }
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Enter if ctrl => {
                // replace all
                if state.scope == SearchScope::File {
                    let n = self.search_replace_all(&mut state);
                    self.set_status(format!("Replaced {n} occurrence(s)"));
                } else {
                    let n = self.project_replace_all(
                        &state.query.clone(),
                        &state.replacement.clone(),
                        state.use_regex,
                    );
                    self.set_status(format!("Replaced {n} occurrence(s) in project"));
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Enter => {
                match state.scope {
                    SearchScope::File => match state.focus {
                        SearchFocus::Query => {
                            state.matches =
                                self.search_matches_for(&state.query, state.use_regex);
                            if let Some(idx) = search::next_match_index(
                                &state.matches,
                                self.active_editor().cursor_offset(),
                            ) {
                                state.current = idx;
                                if let Some(m) = state.matches.get(idx).cloned() {
                                    self.jump_to_match(&m);
                                }
                            } else {
                                self.set_status("No matches");
                            }
                        }
                        SearchFocus::Replacement => {
                            self.search_replace_current(&mut state);
                            self.set_status("Replaced one occurrence (Ctrl+Enter = all)");
                        }
                    },
                    SearchScope::Project => {
                        let matches = search::search_project(
                            &self.project_root.clone(),
                            &state.query,
                            state.use_regex,
                        );
                        if matches.is_empty() {
                            self.set_status("No project matches");
                            self.overlay = Overlay::Search(state);
                        } else {
                            self.overlay = Overlay::ProjectResults {
                                state,
                                matches,
                                selected: 0,
                            };
                        }
                        return true;
                    }
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Backspace => {
                match state.focus {
                    SearchFocus::Query => {
                        state.query.pop();
                    }
                    SearchFocus::Replacement => {
                        state.replacement.pop();
                    }
                }
                if state.scope == SearchScope::File {
                    state.matches = self.search_matches_for(&state.query, state.use_regex);
                    state.current = 0;
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Char('u') if ctrl => {
                match state.focus {
                    SearchFocus::Query => state.query.clear(),
                    SearchFocus::Replacement => state.replacement.clear(),
                }
                if state.scope == SearchScope::File {
                    state.matches = self.search_matches_for(&state.query, state.use_regex);
                    state.current = 0;
                }
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                match state.focus {
                    SearchFocus::Query => state.query.push(c),
                    SearchFocus::Replacement => state.replacement.push(c),
                }
                if state.scope == SearchScope::File {
                    state.matches = self.search_matches_for(&state.query, state.use_regex);
                    state.current = 0;
                }
                self.overlay = Overlay::Search(state);
                true
            }
            _ => {
                self.overlay = Overlay::Search(state);
                true
            }
        }
    }

    fn project_results_key(
        &mut self,
        state: SearchState,
        matches: Vec<ProjectMatch>,
        mut selected: usize,
        key: KeyEvent,
    ) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.overlay = Overlay::Search(state);
                true
            }
            KeyCode::Up => {
                selected = selected.saturating_sub(1);
                self.overlay = Overlay::ProjectResults {
                    state,
                    matches,
                    selected,
                };
                true
            }
            KeyCode::Down => {
                if selected + 1 < matches.len() {
                    selected += 1;
                }
                self.overlay = Overlay::ProjectResults {
                    state,
                    matches,
                    selected,
                };
                true
            }
            KeyCode::Enter => {
                if let Some(m) = matches.get(selected).cloned() {
                    self.open_file(&m.path);
                    let off = self
                        .active_editor()
                        .buffer()
                        .line_col_to_offset(m.line_no, m.col);
                    self.active_editor_mut().place_cursor(off, false);
                    self.focus = PaneFocus::Editor;
                }
                true
            }
            _ => {
                self.overlay = Overlay::ProjectResults {
                    state,
                    matches,
                    selected,
                };
                true
            }
        }
    }

    fn confirm_key(&mut self, _prompt: String, action: ConfirmAction, key: KeyEvent) {
        let confirmed = matches!(
            key.code,
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y')
        );
        if confirmed {
            match action {
                ConfirmAction::QuitApp => {
                    self.should_quit = true;
                }
                ConfirmAction::CloseTab(id) => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
                        self.close_tab_force(idx);
                    }
                }
                ConfirmAction::DeletePath(p) => self.delete_path_now(&p),
            }
        }
        // n / N / Esc / anything else cancels (overlay already taken)
    }

    /// Global keys valid in editor and explorer focus. True = consumed.
    fn handle_global(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('q') if ctrl => {
                self.request_quit();
                true
            }
            KeyCode::Char('s') | KeyCode::Char('o') if ctrl => {
                self.save_current();
                true
            }
            KeyCode::Char('b') if ctrl => {
                self.toggle_sidebar();
                true
            }
            KeyCode::Char('p') if ctrl => {
                self.overlay =
                    Overlay::Finder(FinderState::new(&self.project_root.clone()));
                true
            }
            KeyCode::Char('n') if ctrl => {
                self.new_untitled_tab();
                true
            }
            KeyCode::F(6) => {
                match self.focus {
                    PaneFocus::Explorer => self.focus_editor(),
                    PaneFocus::Editor => {
                        self.sidebar_visible = true;
                        self.focus_explorer();
                    }
                }
                true
            }
            KeyCode::Char(c) if alt && c.is_ascii_digit() && c != '0' => {
                let idx = (c as u32 - '0' as u32 - 1) as usize;
                if idx < self.tabs.len() {
                    self.activate_tab(idx);
                }
                true
            }
            KeyCode::Char(',') if alt => {
                self.previous_tab();
                true
            }
            KeyCode::Char('.') if alt => {
                self.next_tab();
                true
            }
            KeyCode::PageDown if ctrl => {
                self.next_tab();
                true
            }
            KeyCode::PageUp if ctrl => {
                self.previous_tab();
                true
            }
            _ => false,
        }
    }

    fn dispatch_key(&mut self, key: KeyEvent) {
        if self.handle_global(key) {
            return;
        }
        match self.focus {
            PaneFocus::Explorer => self.explorer_key(key),
            PaneFocus::Editor => self.editor_key(key),
        }
    }

    fn explorer_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Up => self.tree.move_selection(-1),
            KeyCode::Down => self.tree.move_selection(1),
            KeyCode::PageUp => self.tree.move_selection(-10),
            KeyCode::PageDown => self.tree.move_selection(10),
            KeyCode::Home => self.tree.selected = 0,
            KeyCode::End => {
                let len = self.tree.visible().len();
                self.tree.selected = len.saturating_sub(1);
            }
            KeyCode::Right => {
                let vis = self.tree.visible();
                if let Some(node) = vis.get(self.tree.selected) {
                    if node.is_dir && !node.expanded {
                        self.tree.toggle_or_open();
                    }
                }
            }
            KeyCode::Left => {
                let vis = self.tree.visible();
                let parent_target = vis.get(self.tree.selected).and_then(|n| {
                    if n.is_dir && n.expanded {
                        Some((n.path.clone(), true))
                    } else {
                        n.path
                            .parent()
                            .map(|p| (p.to_path_buf(), false))
                    }
                });
                match parent_target {
                    Some((_, true)) => {
                        self.tree.toggle_or_open();
                    }
                    Some((parent, false)) => {
                        let vis2 = self.tree.visible();
                        if let Some(idx) =
                            vis2.iter().position(|n| n.path == parent)
                        {
                            self.tree.selected = idx;
                        }
                    }
                    None => {}
                }
            }
            KeyCode::Enter => {
                if let Some(p) = self.tree.toggle_or_open() {
                    self.open_file(&p);
                    self.focus = PaneFocus::Editor;
                }
            }
            KeyCode::F(2) => {
                if let Some(p) = self.tree.selected_path() {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.overlay = Overlay::Input(InputState {
                        kind: InputKind::RenamePath(p),
                        value: name,
                    });
                }
            }
            KeyCode::Delete => {
                if let Some(p) = self.tree.selected_path() {
                    self.overlay = Overlay::Confirm {
                        prompt: format!("Delete {}?", p.display()),
                        action: ConfirmAction::DeletePath(p),
                    };
                }
            }
            KeyCode::Char('n') if !ctrl && !shift => {
                self.overlay = Overlay::Input(InputState {
                    kind: InputKind::NewFile,
                    value: String::new(),
                });
            }
            KeyCode::Char('N') if !ctrl => {
                self.overlay = Overlay::Input(InputState {
                    kind: InputKind::NewFolder,
                    value: String::new(),
                });
            }
            KeyCode::Char('r') if !ctrl => self.refresh_tree(),
            KeyCode::Esc => self.focus = PaneFocus::Editor,
            _ => {}
        }
    }

    fn editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Null => {
                if ctrl {
                    self.request_completion();
                }
            }
            KeyCode::Char(c) => {
                let lc = c.to_ascii_lowercase();
                if ctrl {
                    match lc {
                        'f' | 'w' => self.open_search(SearchFocus::Query, SearchScope::File),
                        'r' => self.open_search(SearchFocus::Replacement, SearchScope::File),
                        'g' => {
                            self.overlay = Overlay::Help;
                        }
                        'c' => {
                            if let Some(t) = self.active_editor().copy_text() {
                                self.clipboard.set(&t);
                                self.set_status("Copied");
                            }
                        }
                        'x' => {
                            if let Some(t) = self.active_editor_mut().cut_text() {
                                self.clipboard.set(&t);
                                self.set_status("Cut");
                            }
                        }
                        'v' | 'u' => {
                            let t = self.clipboard.get();
                            if !t.is_empty() {
                                self.active_editor_mut().insert_str(&t);
                            }
                        }
                        'k' => {
                            if let Some(t) =
                                self.active_editor_mut().cut_line_or_selection()
                            {
                                self.clipboard.set(&t);
                                self.set_status("Cut line");
                            }
                        }
                        'z' => self.active_editor_mut().undo(),
                        'y' => self.active_editor_mut().redo(),
                        'a' => {
                            if shift {
                                self.active_editor_mut().select_all();
                            } else {
                                self.active_editor_mut().line_start(false);
                            }
                        }
                        'e' => self.active_editor_mut().line_end(false),
                        ' ' => self.request_completion(),
                        ']' => self.request_definition(),
                        _ => {}
                    }
                } else if alt {
                    match lc {
                        'h' => self.request_hover(),
                        'a' => self.active_editor_mut().select_all(),
                        'w' => self.close_active_tab(),
                        _ => {}
                    }
                } else if !c.is_control() {
                    self.active_editor_mut().insert_char(c);
                }
            }
            KeyCode::Backspace => {
                if ctrl || alt {
                    self.delete_word_left();
                } else {
                    self.active_editor_mut().backspace();
                }
            }
            KeyCode::Delete => {
                if ctrl || alt {
                    self.delete_word_right();
                } else {
                    self.active_editor_mut().delete_forward();
                }
            }
            KeyCode::Enter => {
                let indent = {
                    let e = self.active_editor();
                    let (line, _) = e.cursor_line_col();
                    let s = e.buffer().line_start_char(line);
                    let mut ind = String::new();
                    let mut off = s;
                    while off < e.buffer().len_chars() {
                        let ch = e.rope().char(off);
                        if ch == ' ' || ch == '\t' {
                            ind.push(ch);
                            off += 1;
                        } else {
                            break;
                        }
                    }
                    ind
                };
                self.active_editor_mut().insert_str(&format!("\n{indent}"));
            }
            KeyCode::Tab => {
                self.active_editor_mut().insert_char('\t');
            }
            KeyCode::BackTab => {
                // outdent current line by one level
                let e = self.active_editor_mut();
                let (line, _) = e.cursor_line_col();
                let start = e.buffer().line_start_char(line);
                let tw = e.tab_width;
                let mut remove = 0usize;
                let mut off = start;
                while off < e.buffer().len_chars() && remove < tw {
                    let ch = e.rope().char(off);
                    if ch == ' ' || ch == '\t' {
                        remove += 1;
                        off += 1;
                    } else {
                        break;
                    }
                }
                if remove > 0 {
                    e.replace_range(start, start + remove, "", crate::history::EditKind::Other);
                }
            }
            KeyCode::Left => {
                if ctrl {
                    self.active_editor_mut().move_word_left(shift);
                } else {
                    self.active_editor_mut().move_left(shift);
                }
            }
            KeyCode::Right => {
                if ctrl {
                    self.active_editor_mut().move_word_right(shift);
                } else {
                    self.active_editor_mut().move_right(shift);
                }
            }
            KeyCode::Up => self.active_editor_mut().move_up(shift),
            KeyCode::Down => self.active_editor_mut().move_down(shift),
            KeyCode::Home => {
                if ctrl {
                    self.active_editor_mut().doc_start(shift);
                } else {
                    self.active_editor_mut().line_start(shift);
                }
            }
            KeyCode::End => {
                if ctrl {
                    self.active_editor_mut().doc_end(shift);
                } else {
                    self.active_editor_mut().line_end(shift);
                }
            }
            KeyCode::PageUp => self.active_editor_mut().page_up(shift),
            KeyCode::PageDown => self.active_editor_mut().page_down(shift),
            KeyCode::F(1) => {
                self.overlay = Overlay::Help;
            }
            KeyCode::F(2) => {
                if self.lsp.is_some() && self.active_editor().path().is_some() {
                    self.overlay = Overlay::Input(InputState {
                        kind: InputKind::LspRename,
                        value: String::new(),
                    });
                } else {
                    self.set_status("Rename needs rust-analyzer and a saved file");
                }
            }
            KeyCode::F(3) => {
                self.open_search(SearchFocus::Query, SearchScope::File);
            }
            KeyCode::Esc => {
                self.active_editor_mut().clear_selection();
            }
            _ => {}
        }
    }

    fn delete_word_left(&mut self) {
        let (target, cur) = {
            let e = self.active_editor();
            let cur = e.cursor_offset();
            let rope = e.rope();
            let mut off = cur;
            while off > 0 && !is_word_char(rope.char(off - 1)) {
                off -= 1;
            }
            while off > 0 && is_word_char(rope.char(off - 1)) {
                off -= 1;
            }
            (off, cur)
        };
        if target < cur {
            self.active_editor_mut()
                .replace_range(target, cur, "", crate::history::EditKind::Other);
        }
    }

    fn delete_word_right(&mut self) {
        let (target, cur) = {
            let e = self.active_editor();
            let cur = e.cursor_offset();
            let rope = e.rope();
            let len = rope.len_chars();
            let mut off = cur;
            while off < len && !is_word_char(rope.char(off)) {
                off += 1;
            }
            while off < len && is_word_char(rope.char(off)) {
                off += 1;
            }
            (off, cur)
        };
        if target > cur {
            self.active_editor_mut()
                .replace_range(cur, target, "", crate::history::EditKind::Other);
        }
    }

    // ----- mouse -----

    pub fn on_mouse(&mut self, mouse: MouseEvent) {
        let pos = mouse.column == 0 && mouse.row == 0 && mouse.kind == MouseEventKind::Moved;
        let _ = pos;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.mouse_down_left(mouse),
            MouseEventKind::Down(MouseButton::Middle) => {
                if let Some(idx) = self.tab_at(mouse.column, mouse.row) {
                    let on_close = self
                        .last_tab_close_rects
                        .get(idx)
                        .copied()
                        .flatten()
                        .is_some_and(|r| {
                            mouse.column >= r.x
                                && mouse.column < r.x + r.width
                                && mouse.row == r.y
                        });
                    if on_close {
                        self.activate_tab(idx);
                        self.close_active_tab();
                    }
                }
            }
            MouseEventKind::ScrollUp => self.mouse_scroll(mouse, -3),
            MouseEventKind::ScrollDown => self.mouse_scroll(mouse, 3),
            _ => {}
        }
    }

    fn tab_at(&self, col: u16, row: u16) -> Option<usize> {
        self.last_tab_rects
            .iter()
            .position(|r| col >= r.x && col < r.x + r.width && row == r.y)
    }

    fn mouse_down_left(&mut self, mouse: MouseEvent) {
        // tab bar
        if let Some(idx) = self.tab_at(mouse.column, mouse.row) {
            let close_clicked = self.last_tab_close_rects.get(idx).copied().flatten().is_some_and(|r| {
                mouse.column >= r.x && mouse.column < r.x + r.width && mouse.row == r.y
            });
            if close_clicked {
                if self.tabs[idx].is_dirty() {
                    let id = self.tabs[idx].id;
                    let title = self.tabs[idx].title();
                    self.overlay = Overlay::Confirm {
                        prompt: format!("Close {title} with unsaved changes?"),
                        action: ConfirmAction::CloseTab(id),
                    };
                } else {
                    self.close_tab_force(idx);
                }
            } else {
                self.activate_tab(idx);
            }
            return;
        }
        // explorer sidebar
        if self.sidebar_visible {
            if let Some(area) = self.last_sidebar_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row > area.y
                    && mouse.row < area.y + area.height
                {
                    self.focus = PaneFocus::Explorer;
                    let row_in = (mouse.row - area.y - 1) as usize;
                    let idx = self.last_tree_start + row_in;
                    if idx < self.tree.visible().len() {
                        self.tree.selected = idx;
                        if let Some(p) = self.tree.toggle_or_open() {
                            self.open_file(&p);
                            self.focus = PaneFocus::Editor;
                        }
                    }
                    return;
                }
            }
        }
        // editor
        if let Some(area) = self.last_editor_area {
            if mouse.column >= area.x
                && mouse.column < area.x + area.width
                && mouse.row >= area.y
                && mouse.row < area.y + area.height
            {
                self.focus = PaneFocus::Editor;
                let editor = self.active_editor_mut();
                let line = editor.scroll_line + (mouse.row - area.y) as usize;
                let disp = editor.scroll_col + (mouse.column - area.x) as usize;
                let off = editor.offset_at_display_col(line, disp);
                editor.place_cursor(off, mouse.modifiers.contains(KeyModifiers::SHIFT));
            }
        }
    }

    fn mouse_scroll(&mut self, mouse: MouseEvent, delta: i32) {
        if self.sidebar_visible {
            if let Some(area) = self.last_sidebar_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row >= area.y
                    && mouse.row < area.y + area.height
                {
                    self.tree.move_selection(delta);
                    return;
                }
            }
        }
        self.active_editor_mut().scroll_by_lines(delta);
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn resolve_relative(base: &Path, name: &Path) -> PathBuf {
    if name.is_absolute() {
        backup::absolute_lexical(name)
    } else {
        backup::absolute_lexical(&base.join(name))
    }
}

/// Validate a user-typed relative name for explorer creation/rename:
/// rejects empty, absolute, and any `..` component.
pub fn resolve_explorer_target(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("name is empty".to_string());
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err("path must be relative to the selected folder".to_string());
    }
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err("path escapes the project".to_string());
            }
            _ => {}
        }
    }
    Ok(parent.join(p))
}

/// Apply char-range replacements (any order) to text, back to front.
pub fn apply_edits_to_text(text: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (s, e, repl) in edits {
        let s = s.min(chars.len());
        let e = e.min(chars.len()).max(s);
        chars.splice(s..e, repl.chars());
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(tag: &str) -> App {
        let dir = std::env::temp_dir()
            .join(format!("mocha-app-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        std::fs::write(dir.join("b.txt"), "world\n").unwrap();
        let cfg = Config {
            lsp: crate::config::LspConfig {
                server_path: "/definitely/not/real-ra".to_string(),
            },
            ..Config::default()
        };
        App::new(
            vec![dir.join("a.txt"), dir.join("b.txt")],
            cfg,
            Theme::default(),
            None,
        )
    }

    #[test]
    fn tabs_open_and_switch() {
        let mut app = test_app("tabs");
        assert_eq!(app.tabs.len(), 2);
        app.activate_tab(0);
        assert_eq!(app.active_editor().buffer().to_string_all(), "hello\n");
        app.next_tab();
        assert_eq!(app.active_editor().buffer().to_string_all(), "world\n");
        // re-opening an already-open file activates instead of duplicating
        let p = app.tabs[0].path().unwrap().to_path_buf();
        app.open_file(&p);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 0);
    }

    #[test]
    fn edit_marks_dirty_and_undo_restores() {
        let mut app = test_app("edit");
        app.active_editor_mut().insert_char('X');
        assert!(app.active_tab().is_dirty());
        app.active_editor_mut().undo();
        assert_eq!(app.active_editor().buffer().to_string_all(), "hello\n");
    }

    #[test]
    fn explorer_target_validation() {
        let parent = Path::new("/proj");
        assert_eq!(
            resolve_explorer_target(parent, "src/new.rs").unwrap(),
            Path::new("/proj/src/new.rs")
        );
        assert!(resolve_explorer_target(parent, "../evil").is_err());
        assert!(resolve_explorer_target(parent, "/abs").is_err());
        assert!(resolve_explorer_target(parent, "").is_err());
        assert!(resolve_explorer_target(parent, "a/../../b").is_err());
    }

    #[test]
    fn apply_edits_to_text_descending() {
        let out = apply_edits_to_text(
            "one two one",
            vec![(0, 3, "1".into()), (8, 11, "1".into())],
        );
        assert_eq!(out, "1 two 1");
    }
}
