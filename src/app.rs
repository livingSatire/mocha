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
    self, Diagnostic, LspClient, LspEvent, LspPosition, LspRange, LspSeverity, TextEdit,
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
pub enum Focus {
    Editor,
    Explorer,
    Git,
    Terminal,
    Problems,
    Todo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    Terminal,
    Git,
    Problems,
    Todo,
}

/// A command-palette entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    OpenFinder,
    GotoLine,
    SaveFile,
    SaveAll,
    NewTab,
    CloseTab,
    ToggleSidebar,
    FocusExplorer,
    OpenGit,
    OpenTerminal,
    OpenProblems,
    OpenTodo,
    TogglePanel,
    GitRefresh,
    TodoRescan,
    Help,
    Hover,
    Definition,
    Completion,
    RenameSymbol,
}

impl Command {
    pub fn label(&self) -> &'static str {
        match self {
            Command::OpenFinder => "Open File Finder",
            Command::GotoLine => "Go to Line",
            Command::SaveFile => "Save File",
            Command::SaveAll => "Save All",
            Command::NewTab => "New Tab",
            Command::CloseTab => "Close Tab",
            Command::ToggleSidebar => "Toggle Explorer Sidebar",
            Command::FocusExplorer => "Focus Explorer",
            Command::OpenGit => "Open Git Panel",
            Command::OpenTerminal => "Open Terminal",
            Command::OpenProblems => "Open Problems Panel",
            Command::OpenTodo => "Open TODO Panel",
            Command::TogglePanel => "Toggle Bottom Panel",
            Command::GitRefresh => "Git: Refresh Status",
            Command::TodoRescan => "TODO: Rescan Project",
            Command::Help => "Show Shortcut Help",
            Command::Hover => "Hover (LSP)",
            Command::Definition => "Go to Definition (LSP)",
            Command::Completion => "Completion (LSP)",
            Command::RenameSymbol => "Rename Symbol (LSP)",
        }
    }

    pub fn shortcut(&self) -> &'static str {
        match self {
            Command::OpenFinder => "^P",
            Command::GotoLine => "Alt+L",
            Command::SaveFile => "^S",
            Command::SaveAll => "Alt+S",
            Command::NewTab => "^N",
            Command::CloseTab => "Alt+W",
            Command::ToggleSidebar => "^B",
            Command::FocusExplorer => "F6",
            Command::OpenGit => "Alt+G",
            Command::OpenTerminal => "Alt+T",
            Command::OpenProblems => "Alt+O",
            Command::OpenTodo => "Alt+Y",
            Command::TogglePanel => "Alt+`",
            Command::GitRefresh => "r (Git tab)",
            Command::TodoRescan => "r (TODO tab)",
            Command::Help => "^G",
            Command::Hover => "Alt+H",
            Command::Definition => "Ctrl+]",
            Command::Completion => "Ctrl+Space",
            Command::RenameSymbol => "F2",
        }
    }
}

/// Palette entries in display order: frequent actions first.
pub fn command_items() -> Vec<Command> {
    use Command::*;
    vec![
        OpenFinder,
        SaveFile,
        SaveAll,
        GotoLine,
        OpenGit,
        OpenTerminal,
        OpenProblems,
        OpenTodo,
        NewTab,
        CloseTab,
        ToggleSidebar,
        FocusExplorer,
        TogglePanel,
        GitRefresh,
        TodoRescan,
        Hover,
        Definition,
        Completion,
        RenameSymbol,
        Help,
    ]
}

/// Commands matching `query` by fuzzy score against their labels;
/// an empty query returns every command in display order.
pub fn palette_matches(query: &str) -> Vec<Command> {
    let items = command_items();
    if query.is_empty() {
        return items;
    }
    let mut scored: Vec<(i32, Command)> = items
        .iter()
        .filter_map(|c| crate::finder::fuzzy_score(query, c.label()).map(|s| (s, *c)))
        .collect();
    scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    scored.into_iter().map(|(_, c)| c).collect()
}

/// One row of the Problems panel: a diagnostic located in a file.
#[derive(Debug, Clone)]
pub struct ProblemItem {
    pub path: PathBuf,
    pub range: LspRange,
    pub severity: LspSeverity,
    pub message: String,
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
    GitDiscard {
        paths: Vec<PathBuf>,
        include_staged: bool,
    },
}

#[derive(Debug, Clone)]
pub enum InputKind {
    SaveAs,
    NewFile,
    NewFolder,
    RenamePath(PathBuf),
    LspRename,
    GitCommit,
    CheckoutBranch,
    GotoLine,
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
            InputKind::GitCommit => "Commit message",
            InputKind::CheckoutBranch => "Checkout branch",
            InputKind::GotoLine => "Go to line (:col)",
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
    GitDiff {
        title: String,
        text: String,
        scroll: usize,
    },
    GitLog {
        commits: Vec<crate::git::CommitInfo>,
        selected: usize,
    },
    Palette {
        query: String,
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
    pub focus: Focus,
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
    // bottom panel (git + integrated terminal)
    pub bottom_open: bool,
    pub bottom_tab: BottomTab,
    pub panel_height: u16,
    pub git: crate::git::GitState,
    pub term: Option<crate::terminal::TerminalPanel>,
    pub term_error: Option<String>,
    pub last_term_cols: u16,
    pub last_term_rows: u16,
    pub last_bottom_tab_rects: Vec<Rect>,
    pub last_panel_close_rect: Option<Rect>,
    pub last_git_area: Option<Rect>,
    pub last_git_start: usize,
    pub last_term_area: Option<Rect>,
    pub problems_selected: usize,
    pub problems_scroll: usize,
    pub todo_matches: Vec<ProjectMatch>,
    pub todo_selected: usize,
    pub todo_scroll: usize,
    last_todo_refresh: Instant,
    pub last_problems_area: Option<Rect>,
    pub last_problems_start: usize,
    pub last_todo_area: Option<Rect>,
    pub last_todo_start: usize,
    last_click: Option<(Instant, u16, u16)>,
    pub recent_files: Vec<PathBuf>,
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
            focus: Focus::Editor,
            sidebar_visible: true,
            tree,
            overlay: Overlay::None,
            status: config_warning,
            status_until: Some(Instant::now() + Duration::from_secs(10)),
            clipboard: Clipboard::new(),
            should_quit: false,
            recent_files: load_recent_files(&state_dir),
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
            bottom_open: false,
            bottom_tab: BottomTab::Git,
            panel_height: 12,
            git: crate::git::GitState::new(),
            term: None,
            term_error: None,
            last_term_cols: 80,
            last_term_rows: 24,
            last_bottom_tab_rects: Vec::new(),
            last_panel_close_rect: None,
            last_git_area: None,
            last_git_start: 0,
            last_term_area: None,
            problems_selected: 0,
            problems_scroll: 0,
            todo_matches: Vec::new(),
            todo_selected: 0,
            todo_scroll: 0,
            last_todo_refresh: Instant::now(),
            last_problems_area: None,
            last_problems_start: 0,
            last_todo_area: None,
            last_todo_start: 0,
            last_click: None,
        };
        app.git.refresh(&app.project_root.clone());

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
        self.record_recent(&abs);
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
        self.focus = Focus::Editor;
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
        if !self.sidebar_visible && self.focus == Focus::Explorer {
            self.focus = Focus::Editor;
        }
    }

    pub fn focus_explorer(&mut self) {
        if self.sidebar_visible {
            self.focus = Focus::Explorer;
        }
    }

    pub fn focus_editor(&mut self) {
        self.focus = Focus::Editor;
    }

    // ----- bottom panel (git + terminal) -----

    fn focus_for(tab: BottomTab) -> Focus {
        match tab {
            BottomTab::Git => Focus::Git,
            BottomTab::Terminal => Focus::Terminal,
            BottomTab::Problems => Focus::Problems,
            BottomTab::Todo => Focus::Todo,
        }
    }

    pub fn toggle_bottom_panel(&mut self, tab: Option<BottomTab>) {
        if let Some(t) = tab {
            self.bottom_tab = t;
        }
        if self.bottom_open && tab.is_none() {
            self.bottom_open = false;
            if matches!(
                self.focus,
                Focus::Git | Focus::Terminal | Focus::Problems | Focus::Todo
            ) {
                self.focus = Focus::Editor;
            }
            return;
        }
        self.bottom_open = true;
        self.focus = Self::focus_for(self.bottom_tab);
        if self.bottom_tab == BottomTab::Git {
            self.refresh_git();
        }
        if self.bottom_tab == BottomTab::Todo
            && self.last_todo_refresh.elapsed() > Duration::from_secs(10)
        {
            self.refresh_todos();
        }
    }

    pub fn open_bottom(&mut self, tab: BottomTab) {
        self.bottom_tab = tab;
        self.bottom_open = true;
        self.focus = Self::focus_for(tab);
        if tab == BottomTab::Git {
            self.refresh_git();
        }
        if tab == BottomTab::Todo
            && self.last_todo_refresh.elapsed() > Duration::from_secs(10)
        {
            self.refresh_todos();
        }
        if tab == BottomTab::Terminal {
            self.term_error = None;
        }
    }

    /// F8: cycle Editor → Explorer → Git → Terminal → Problems → TODO,
    /// skipping the explorer while the sidebar is hidden.
    pub fn cycle_focus(&mut self) {
        let order = [
            Focus::Editor,
            Focus::Explorer,
            Focus::Git,
            Focus::Terminal,
            Focus::Problems,
            Focus::Todo,
        ];
        let cur = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        for step in 1..=order.len() {
            let next = order[(cur + step) % order.len()];
            match next {
                Focus::Explorer if !self.sidebar_visible => continue,
                Focus::Git => {
                    self.open_bottom(BottomTab::Git);
                    return;
                }
                Focus::Terminal => {
                    self.open_bottom(BottomTab::Terminal);
                    return;
                }
                Focus::Problems => {
                    self.open_bottom(BottomTab::Problems);
                    return;
                }
                Focus::Todo => {
                    self.open_bottom(BottomTab::Todo);
                    return;
                }
                _ => {
                    self.focus = next;
                    return;
                }
            }
        }
    }

    /// All current diagnostics, sorted by path then position.
    pub fn problems(&self) -> Vec<ProblemItem> {
        problems_from(&self.diagnostics)
    }

    pub fn refresh_todos(&mut self) {
        self.todo_matches = search::search_project(
            &self.project_root.clone(),
            r"\b(TODO|FIXME|HACK|XXX)\b",
            true,
        );
        self.last_todo_refresh = Instant::now();
        let len = self.todo_matches.len();
        if len == 0 {
            self.todo_selected = 0;
        } else if self.todo_selected >= len {
            self.todo_selected = len - 1;
        }
    }

    fn move_problems(&mut self, delta: i32) {
        let len = self.problems().len();
        if len == 0 {
            self.problems_selected = 0;
            return;
        }
        let cur = self.problems_selected.min(len - 1) as i64;
        self.problems_selected = (cur + delta as i64).clamp(0, len as i64 - 1) as usize;
    }

    fn move_todo(&mut self, delta: i32) {
        let len = self.todo_matches.len();
        if len == 0 {
            self.todo_selected = 0;
            return;
        }
        let cur = self.todo_selected.min(len - 1) as i64;
        self.todo_selected = (cur + delta as i64).clamp(0, len as i64 - 1) as usize;
    }

    pub fn jump_to_problem(&mut self, index: usize) {
        let Some(item) = self.problems().get(index).cloned() else {
            return;
        };
        self.problems_selected = index;
        self.open_file(&item.path);
        let off = lsp::position_to_offset(self.active_editor().rope(), item.range.start);
        self.active_editor_mut().place_cursor(off, false);
        self.focus = Focus::Editor;
    }

    pub fn jump_to_todo(&mut self, index: usize) {
        let Some(m) = self.todo_matches.get(index).cloned() else {
            return;
        };
        self.open_file(&m.path);
        let off = self
            .active_editor()
            .buffer()
            .line_col_to_offset(m.line_no, m.col);
        self.active_editor_mut().place_cursor(off, false);
        self.focus = Focus::Editor;
    }

    fn problems_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.move_problems(-1),
            KeyCode::Down => self.move_problems(1),
            KeyCode::PageUp => self.move_problems(-10),
            KeyCode::PageDown => self.move_problems(10),
            KeyCode::Home => self.problems_selected = 0,
            KeyCode::End => {
                let len = self.problems().len();
                self.problems_selected = len.saturating_sub(1);
            }
            KeyCode::Enter => {
                let idx = self.problems_selected;
                self.jump_to_problem(idx);
            }
            KeyCode::Esc => self.focus = Focus::Editor,
            _ => {}
        }
    }

    fn todo_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.move_todo(-1),
            KeyCode::Down => self.move_todo(1),
            KeyCode::PageUp => self.move_todo(-10),
            KeyCode::PageDown => self.move_todo(10),
            KeyCode::Home => self.todo_selected = 0,
            KeyCode::End => {
                self.todo_selected = self.todo_matches.len().saturating_sub(1);
            }
            KeyCode::Enter => {
                let idx = self.todo_selected;
                self.jump_to_todo(idx);
            }
            KeyCode::Char('r') => self.refresh_todos(),
            KeyCode::Esc => self.focus = Focus::Editor,
            _ => {}
        }
    }

    pub fn refresh_git(&mut self) {
        let root = self.project_root.clone();
        self.git.refresh(&root);
    }

    fn repo_root(&self) -> Option<PathBuf> {
        self.git.repo_root.clone()
    }

    fn git_action_result(&mut self, result: Result<String, String>, ok_msg: &str) {
        match result {
            Ok(out) => {
                self.refresh_git();
                let first = out.lines().next().unwrap_or("").trim();
                if first.is_empty() {
                    self.set_status(ok_msg.to_string());
                } else {
                    self.set_status(format!("{ok_msg}: {first}"));
                }
            }
            Err(e) => self.set_status(format!("git: {e}")),
        }
    }

    pub fn git_stage_selected(&mut self, toggle: bool) {
        let Some((section, entry)) = self.git.selected_entry() else {
            return;
        };
        let Some(root) = self.repo_root() else { return };
        match section {
            crate::git::Section::Staged => {
                if toggle {
                    let r = crate::git::unstage_paths(&root, std::slice::from_ref(&entry.path));
                    self.git_action_result(r, "Unstaged");
                } else {
                    self.set_status("Already staged (u unstages)");
                }
            }
            _ => {
                let r = crate::git::stage_paths(&root, std::slice::from_ref(&entry.path));
                self.git_action_result(r, "Staged");
            }
        }
    }

    pub fn git_unstage_selected(&mut self) {
        let Some((section, entry)) = self.git.selected_entry() else {
            return;
        };
        if section != crate::git::Section::Staged {
            self.set_status("Nothing staged for this entry");
            return;
        }
        let Some(root) = self.repo_root() else { return };
        let r = crate::git::unstage_paths(&root, std::slice::from_ref(&entry.path));
        self.git_action_result(r, "Unstaged");
    }

    pub fn git_stage_all(&mut self) {
        let Some(root) = self.repo_root() else {
            self.set_status("Not a git repository");
            return;
        };
        let r = crate::git::stage_all(&root);
        self.git_action_result(r, "Staged all changes");
    }

    /// Returns true when a clean open tab was reloaded from disk.
    pub fn reload_path_if_clean(&mut self, path: &Path) -> bool {
        let Some(idx) = self.tab_index_for_path(path) else {
            return false;
        };
        if self.tabs[idx].is_dirty() {
            return false;
        }
        if self.tabs[idx].editor.reload_from_disk().is_ok() {
            self.tabs[idx].lsp_synced_editor_version = u64::MAX;
            self.hl_cache = None;
            true
        } else {
            false
        }
    }

    fn git_discard_execute(&mut self, paths: Vec<PathBuf>, include_staged: bool) {
        let Some(root) = self.repo_root() else { return };
        // refuse when an affected tab has unsaved changes
        for p in &paths {
            if let Some(idx) = self.tab_index_for_path(&root.join(p)) {
                if self.tabs[idx].is_dirty() {
                    self.set_status(format!(
                        "{} has unsaved changes — save or discard in the editor first",
                        self.tabs[idx].title()
                    ));
                    return;
                }
            }
        }
        let r = crate::git::discard_paths(&root, &paths, include_staged);
        let abs_paths: Vec<PathBuf> = paths.iter().map(|p| root.join(p)).collect();
        self.git_action_result(r, "Discarded changes");
        for p in &abs_paths {
            self.reload_path_if_clean(p);
        }
    }

    pub fn git_commit_submit(&mut self, message: &str) -> Result<(), String> {
        let msg = message.trim();
        if msg.is_empty() {
            return Err("commit message is empty".to_string());
        }
        let root = self.repo_root().ok_or("not a git repository")?;
        match crate::git::commit_staged(&root, msg) {
            Ok(out) => {
                let first = out.lines().next().unwrap_or("committed").trim().to_string();
                self.refresh_git();
                self.set_status(format!("Committed: {first}"));
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn git_checkout_submit(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() || name.starts_with('-') || name.chars().any(|c| c.is_whitespace()) {
            return Err("invalid branch name".to_string());
        }
        if self.tabs.iter().any(|t| t.is_dirty()) {
            return Err("save all tabs before switching branches".to_string());
        }
        let root = self.repo_root().ok_or("not a git repository")?;
        if let Ok(branches) = crate::git::list_branches(&root) {
            if !branches.iter().any(|b| b == name) {
                let known: Vec<&str> = branches.iter().take(5).map(|s| s.as_str()).collect();
                return Err(format!(
                    "no such branch '{name}' (have: {})",
                    known.join(", ")
                ));
            }
        }
        match crate::git::checkout_branch(&root, name) {
            Ok(_) => {
                let paths: Vec<PathBuf> = self
                    .tabs
                    .iter()
                    .filter_map(|t| t.path().map(|p| p.to_path_buf()))
                    .collect();
                for p in paths {
                    self.reload_path_if_clean(&p);
                }
                let _ = self.tree.refresh();
                self.refresh_git();
                self.set_status(format!("Checked out {name}"));
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn git_open_selected(&mut self) {
        let Some((_, entry)) = self.git.selected_entry() else {
            return;
        };
        let Some(root) = self.repo_root() else { return };
        let abs = root.join(&entry.path);
        if abs.is_dir() {
            // untracked directory: reveal it in the explorer instead
            self.tree.reveal(&abs);
            self.focus = Focus::Explorer;
            self.sidebar_visible = true;
            return;
        }
        self.open_file(&abs);
        self.focus = Focus::Editor;
    }

    pub fn git_show_diff(&mut self) {
        let Some((section, entry)) = self.git.selected_entry() else {
            return;
        };
        let Some(root) = self.repo_root() else { return };
        match crate::git::diff_for_entry(&root, &entry, section) {
            Ok(text) => {
                let text = cap_chars(&text, 200_000);
                self.overlay = Overlay::GitDiff {
                    title: format!("Diff — {}", entry.display_path()),
                    text,
                    scroll: 0,
                };
            }
            Err(e) => self.set_status(format!("git diff: {e}")),
        }
    }

    pub fn git_open_log(&mut self) {
        let Some(root) = self.repo_root() else {
            self.set_status("Not a git repository");
            return;
        };
        match crate::git::log_oneline(&root, 50) {
            Ok(commits) if commits.is_empty() => {
                self.set_status("No commits yet");
            }
            Ok(commits) => {
                self.overlay = Overlay::GitLog {
                    commits,
                    selected: 0,
                };
            }
            Err(e) => self.set_status(format!("git log: {e}")),
        }
    }

    fn git_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => self.git.move_selection(-1),
            KeyCode::Down => self.git.move_selection(1),
            KeyCode::PageUp => self.git.move_selection(-10),
            KeyCode::PageDown => self.git.move_selection(10),
            KeyCode::Home => {
                if let Some(idx) = self
                    .git
                    .rows()
                    .iter()
                    .position(|r| matches!(r, crate::git::GitRow::Entry { .. }))
                {
                    self.git.selected = idx;
                }
            }
            KeyCode::End => {
                let len = self.git.rows().len();
                self.git.selected = len.saturating_sub(1);
            }
            KeyCode::Enter => self.git_open_selected(),
            KeyCode::Char(' ') => self.git_stage_selected(true),
            KeyCode::Char('s') if !ctrl => self.git_stage_selected(false),
            KeyCode::Char('u') if !ctrl => self.git_unstage_selected(),
            KeyCode::Char('a') if !ctrl => self.git_stage_all(),
            KeyCode::Char('d') if !ctrl => self.git_show_diff(),
            KeyCode::Char('c') if !ctrl => {
                self.overlay = Overlay::Input(InputState {
                    kind: InputKind::GitCommit,
                    value: String::new(),
                });
            }
            KeyCode::Char('b') if !ctrl => {
                self.overlay = Overlay::Input(InputState {
                    kind: InputKind::CheckoutBranch,
                    value: String::new(),
                });
            }
            KeyCode::Char('l') if !ctrl => self.git_open_log(),
            KeyCode::Char('r') if !ctrl => self.refresh_git(),
            KeyCode::Char('x') if !ctrl => {
                if let Some((section, entry)) = self.git.selected_entry() {
                    let Some(root) = self.repo_root() else { return };
                    if section == crate::git::Section::Untracked {
                        self.overlay = Overlay::Confirm {
                            prompt: format!("Delete untracked {}?", entry.display_path()),
                            action: ConfirmAction::DeletePath(root.join(&entry.path)),
                        };
                    } else {
                        let include_staged =
                            self.git.status.as_ref().is_some_and(|s| s.has_staged_copy(&entry.path));
                        self.overlay = Overlay::Confirm {
                            prompt: format!(
                                "Discard changes to {}?{}",
                                entry.display_path(),
                                if include_staged { " (staged and unstaged)" } else { "" }
                            ),
                            action: ConfirmAction::GitDiscard {
                                paths: vec![entry.path.clone()],
                                include_staged,
                            },
                        };
                    }
                }
            }
            KeyCode::Esc => self.focus = Focus::Editor,
            _ => {}
        }
    }

    // ----- integrated terminal -----

    pub fn ensure_terminal(&mut self, cols: u16, rows: u16) {
        self.last_term_cols = cols;
        self.last_term_rows = rows;
        if self.term.is_none() {
            if self.term_error.is_some() {
                return;
            }
            let shell = crate::terminal::default_shell();
            match crate::terminal::TerminalPanel::spawn(&shell, &self.project_root.clone(), cols, rows) {
                Ok(t) => {
                    self.term = Some(t);
                }
                Err(e) => {
                    self.term_error = Some(e);
                }
            }
        } else if let Some(t) = self.term.as_mut() {
            t.resize(cols, rows);
        }
    }

    pub fn poll_terminal(&mut self) {
        if let Some(t) = self.term.as_mut() {
            t.poll();
        }
    }

    pub fn shutdown_terminal(&mut self) {
        if let Some(mut t) = self.term.take() {
            t.kill();
        }
    }

    fn restart_terminal(&mut self) {
        self.term = None;
        self.term_error = None;
        let (c, r) = (self.last_term_cols, self.last_term_rows);
        self.ensure_terminal(c, r);
        if self.term.is_some() {
            self.set_status("Terminal restarted");
        }
    }

    fn terminal_key(&mut self, key: KeyEvent) {
        if self.term.is_none() {
            if matches!(key.code, KeyCode::Enter) || key.code == KeyCode::Char('r') {
                self.restart_terminal();
            }
            return;
        }
        let exited = self.term.as_ref().is_some_and(|t| t.is_exited());
        if exited {
            if matches!(key.code, KeyCode::Enter) || key.code == KeyCode::Char('r') {
                self.restart_terminal();
            }
            return;
        }
        if let Some(bytes) = crate::terminal::key_to_bytes(&key) {
            if let Some(t) = self.term.as_mut() {
                let _ = t.write_bytes(&bytes);
                t.set_scrollback(0); // typing jumps back to the live prompt
            }
        }
    }

    /// Keys intercepted even when the terminal pane is focused.
    fn handle_terminal_escape(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // Alt+` (ESC prefix) is distinguishable; Ctrl+` alone sends the
            // same byte as a plain backtick in non-kitty terminals.
            KeyCode::Char('`') if ctrl || alt => {
                self.toggle_bottom_panel(None);
                true
            }
            KeyCode::F(6) => {
                self.focus = Focus::Editor;
                true
            }
            KeyCode::F(8) => {
                self.cycle_focus();
                true
            }
            KeyCode::Char('g') if alt => {
                self.open_bottom(BottomTab::Git);
                true
            }
            KeyCode::Char('o') if alt => {
                self.open_bottom(BottomTab::Problems);
                true
            }
            KeyCode::Char('y') if alt => {
                self.open_bottom(BottomTab::Todo);
                true
            }
            KeyCode::Char('p') if alt => {
                self.overlay = Overlay::Palette {
                    query: String::new(),
                    selected: 0,
                };
                true
            }
            KeyCode::Char('t') if alt => true, // already in terminal
            _ => false,
        }
    }

    fn record_recent(&mut self, path: &Path) {
        let abs = backup::absolute_lexical(path);
        self.recent_files.retain(|p| p != &abs);
        self.recent_files.insert(0, abs);
        self.recent_files.truncate(20);
        write_recent_files(&self.state_dir.clone(), &self.recent_files.clone());
    }

    /// Save every tab that has a path; untitled tabs are skipped and counted.
    pub fn save_all(&mut self) {
        let mut saved = 0usize;
        let mut skipped = 0usize;
        let mut first_err: Option<String> = None;
        for idx in 0..self.tabs.len() {
            if self.tabs[idx].path().is_none() {
                skipped += 1;
                continue;
            }
            self.flush_lsp(idx);
            match self.tabs[idx].editor.save() {
                Ok(()) => {
                    saved += 1;
                    let p = self.tabs[idx].path().unwrap().to_path_buf();
                    backup::clear_backup(&self.state_dir, &p);
                    if let Some(client) = &self.lsp {
                        client.did_save(&lsp::uri_from_path(&p));
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e.to_string());
                    }
                }
            }
        }
        match first_err {
            Some(e) => self.set_status(format!("Save all: {saved} saved, then failed: {e}")),
            None if saved == 0 && skipped > 0 => {
                self.set_status("Save all: no named files (untitled tabs skipped)")
            }
            None => {
                let suffix = if skipped > 0 {
                    format!(" ({skipped} untitled skipped)")
                } else {
                    String::new()
                };
                self.set_status(format!("Saved all ({saved} file(s)){suffix}"));
            }
        }
    }

    pub fn open_goto_line(&mut self) {
        let cur = self.active_editor().cursor_line_col().0 + 1;
        self.overlay = Overlay::Input(InputState {
            kind: InputKind::GotoLine,
            value: format!("{cur}:"),
        });
    }

    /// Parse `line`, `line:col`, or `:col` (1-based) and move the cursor there.
    pub fn goto_line_submit(&mut self, input: &str) -> Result<(), String> {
        let s = input.trim();
        if s.is_empty() {
            return Err("enter a line number".to_string());
        }
        let current_line = self.active_editor().cursor_line_col().0 + 1;
        let (line_part, col_part) = match s.split_once(':') {
            Some((a, b)) => (a.trim(), Some(b.trim())),
            None => (s, None),
        };
        let line_no: usize = if line_part.is_empty() {
            current_line
        } else {
            line_part
                .parse()
                .map_err(|_| format!("invalid line number '{line_part}'"))?
        };
        if line_no == 0 {
            return Err("line numbers start at 1".to_string());
        }
        let col_no: usize = match col_part {
            Some("") | None => 1,
            Some(c) => c
                .parse()
                .map_err(|_| format!("invalid column '{c}'"))?,
        };
        if col_no == 0 {
            return Err("columns start at 1".to_string());
        }
        let editor = self.active_editor_mut();
        let off = editor
            .buffer()
            .line_col_to_offset(line_no - 1, col_no - 1);
        editor.place_cursor(off, false);
        self.focus = Focus::Editor;
        Ok(())
    }

    pub fn execute_command(&mut self, cmd: Command) {
        match cmd {
            Command::OpenFinder => {
                self.overlay = Overlay::Finder(FinderState::new_with_recent(
                    &self.project_root.clone(),
                    &self.recent_files.clone(),
                ));
            }
            Command::GotoLine => self.open_goto_line(),
            Command::SaveFile => self.save_current(),
            Command::SaveAll => self.save_all(),
            Command::NewTab => self.new_untitled_tab(),
            Command::CloseTab => self.close_active_tab(),
            Command::ToggleSidebar => self.toggle_sidebar(),
            Command::FocusExplorer => {
                self.sidebar_visible = true;
                self.focus_explorer();
            }
            Command::OpenGit => self.open_bottom(BottomTab::Git),
            Command::OpenTerminal => self.open_bottom(BottomTab::Terminal),
            Command::OpenProblems => self.open_bottom(BottomTab::Problems),
            Command::OpenTodo => self.open_bottom(BottomTab::Todo),
            Command::TogglePanel => self.toggle_bottom_panel(None),
            Command::GitRefresh => {
                self.refresh_git();
                self.set_status("Git status refreshed");
            }
            Command::TodoRescan => {
                self.refresh_todos();
                self.set_status(format!(
                    "TODO scan: {} marker(s)",
                    self.todo_matches.len()
                ));
            }
            Command::Help => {
                self.overlay = Overlay::Help;
            }
            Command::Hover => self.request_hover(),
            Command::Definition => self.request_definition(),
            Command::Completion => self.request_completion(),
            Command::RenameSymbol => {
                if self.lsp.is_some() && self.active_editor().path().is_some() {
                    self.overlay = Overlay::Input(InputState {
                        kind: InputKind::LspRename,
                        value: String::new(),
                    });
                } else {
                    self.set_status("Rename needs rust-analyzer and a saved file");
                }
            }
        }
    }

    /// Palette keys. Always consumed; the overlay is restored unless a
    /// command ran (which may replace it) or the app is quitting.
    fn palette_key(&mut self, mut query: String, mut selected: usize, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {}
            KeyCode::Char('q') if ctrl => {
                self.request_quit();
            }
            KeyCode::Up => {
                selected = selected.saturating_sub(1);
                self.overlay = Overlay::Palette { query, selected };
            }
            KeyCode::Down => {
                let len = palette_matches(&query).len();
                if len > 0 {
                    selected = (selected + 1).min(len - 1);
                }
                self.overlay = Overlay::Palette { query, selected };
            }
            KeyCode::Enter => {
                let found = palette_matches(&query).get(selected).copied();
                if let Some(cmd) = found {
                    self.execute_command(cmd);
                }
            }
            KeyCode::Backspace => {
                query.pop();
                self.overlay = Overlay::Palette {
                    query,
                    selected: 0,
                };
            }
            KeyCode::Char('u') if ctrl => {
                self.overlay = Overlay::Palette {
                    query: String::new(),
                    selected: 0,
                };
            }
            KeyCode::Char(c)
                if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                query.push(c);
                self.overlay = Overlay::Palette {
                    query,
                    selected: 0,
                };
            }
            _ => {
                self.overlay = Overlay::Palette { query, selected };
            }
        }
        true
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
        self.poll_terminal();
        self.sync_active_lsp(now);
        if self.bottom_open
            && self.bottom_tab == BottomTab::Git
            && matches!(self.overlay, Overlay::None)
            && self.git.needs_refresh(now, 5)
        {
            self.refresh_git();
        }
        if self.bottom_open
            && self.bottom_tab == BottomTab::Todo
            && matches!(self.overlay, Overlay::None)
            && now.duration_since(self.last_todo_refresh) >= Duration::from_secs(10)
        {
            self.refresh_todos();
        }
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
        self.focus = Focus::Editor;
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
                self.refresh_git();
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
                    &mut self.tabs[idx].editor,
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
                if self.focus == Focus::Terminal {
                    if let Some(t) = self.term.as_mut() {
                        if !t.is_exited() {
                            let wrapped = format!("\x1b[200~{text}\x1b[201~");
                            let _ = t.write_bytes(wrapped.as_bytes());
                        }
                    }
                } else if self.focus == Focus::Editor {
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
            Overlay::Palette { query, selected } => {
                if self.palette_key(query, selected, key) {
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
            Overlay::GitDiff {
                title,
                text,
                mut scroll,
            } => {
                let total = text.lines().count();
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('q') if ctrl => {
                        self.request_quit();
                        return;
                    }
                    KeyCode::Esc | KeyCode::Char('q') => return,
                    KeyCode::Up => scroll = scroll.saturating_sub(1),
                    KeyCode::Down => scroll = scroll.saturating_add(1).min(total.saturating_sub(1)),
                    KeyCode::PageUp => scroll = scroll.saturating_sub(10),
                    KeyCode::PageDown => {
                        scroll = scroll.saturating_add(10).min(total.saturating_sub(1))
                    }
                    KeyCode::Home => scroll = 0,
                    KeyCode::End => scroll = total.saturating_sub(1),
                    _ => {}
                }
                self.overlay = Overlay::GitDiff { title, text, scroll };
                return;
            }
            Overlay::GitLog {
                commits,
                mut selected,
            } => {
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        self.overlay = Overlay::GitLog { commits, selected };
                    }
                    KeyCode::Down => {
                        if selected + 1 < commits.len() {
                            selected += 1;
                        }
                        self.overlay = Overlay::GitLog { commits, selected };
                    }
                    KeyCode::PageUp => {
                        selected = selected.saturating_sub(10);
                        self.overlay = Overlay::GitLog { commits, selected };
                    }
                    KeyCode::PageDown => {
                        selected = (selected + 10).min(commits.len().saturating_sub(1));
                        self.overlay = Overlay::GitLog { commits, selected };
                    }
                    KeyCode::Enter => {
                        let Some(commit) = commits.get(selected).cloned() else {
                            self.overlay = Overlay::GitLog { commits, selected };
                            return;
                        };
                        match self.repo_root() {
                            Some(root) => {
                                match crate::git::show_commit(&root, &commit.hash) {
                                    Ok(text) => {
                                        self.overlay = Overlay::GitDiff {
                                            title: format!(
                                                "{} — {}",
                                                commit.short, commit.subject
                                            ),
                                            text: cap_chars(&text, 200_000),
                                            scroll: 0,
                                        };
                                    }
                                    Err(e) => {
                                        self.set_status(format!("git show: {e}"));
                                        self.overlay = Overlay::GitLog { commits, selected };
                                    }
                                }
                            }
                            None => {
                                self.set_status("Not a git repository");
                                self.overlay = Overlay::GitLog { commits, selected };
                            }
                        }
                    }
                    _ => {
                        self.overlay = Overlay::GitLog { commits, selected };
                    }
                }
                return;
            }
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
                    self.focus = Focus::Editor;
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
                    InputKind::GotoLine => self.goto_line_submit(&value),
                    InputKind::GitCommit => self.git_commit_submit(&value),
                    InputKind::CheckoutBranch => self.git_checkout_submit(&value),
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
                    self.focus = Focus::Editor;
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
                ConfirmAction::GitDiscard { paths, include_staged } => {
                    self.git_discard_execute(paths, include_staged)
                }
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
                self.overlay = Overlay::Finder(FinderState::new_with_recent(
                    &self.project_root.clone(),
                    &self.recent_files.clone(),
                ));
                true
            }
            KeyCode::Char('s') if alt => {
                self.save_all();
                true
            }
            KeyCode::Char('p') if alt => {
                self.overlay = Overlay::Palette {
                    query: String::new(),
                    selected: 0,
                };
                true
            }
            KeyCode::Char('n') if ctrl => {
                self.new_untitled_tab();
                true
            }
            KeyCode::Char('`') if ctrl || alt => {
                self.toggle_bottom_panel(None);
                true
            }
            KeyCode::Char('t') if alt => {
                self.open_bottom(BottomTab::Terminal);
                true
            }
            KeyCode::Char('g') if alt => {
                self.open_bottom(BottomTab::Git);
                true
            }
            KeyCode::Char('o') if alt => {
                self.open_bottom(BottomTab::Problems);
                true
            }
            KeyCode::Char('y') if alt => {
                self.open_bottom(BottomTab::Todo);
                true
            }
            KeyCode::F(8) => {
                self.cycle_focus();
                true
            }
            KeyCode::F(6) => {
                match self.focus {
                    Focus::Explorer => self.focus_editor(),
                    Focus::Editor => {
                        self.sidebar_visible = true;
                        self.focus_explorer();
                    }
                    Focus::Git
                    | Focus::Terminal
                    | Focus::Problems
                    | Focus::Todo => self.focus_editor(),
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
        if self.focus == Focus::Terminal {
            if !self.handle_terminal_escape(key) {
                self.terminal_key(key);
            }
            return;
        }
        if self.handle_global(key) {
            return;
        }
        match self.focus {
            Focus::Explorer => self.explorer_key(key),
            Focus::Editor => self.editor_key(key),
            Focus::Git => self.git_key(key),
            Focus::Terminal => self.terminal_key(key), // unreachable (handled above)
            Focus::Problems => self.problems_key(key),
            Focus::Todo => self.todo_key(key),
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
                    self.focus = Focus::Editor;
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
            KeyCode::Esc => self.focus = Focus::Editor,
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
                        'l' => self.open_goto_line(),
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
            MouseEventKind::Drag(MouseButton::Left) => self.mouse_drag_left(mouse),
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
        // bottom panel: close button, then Terminal/Git tabs
        if self.bottom_open {
            if let Some(r) = self.last_panel_close_rect {
                if mouse.column >= r.x
                    && mouse.column < r.x + r.width
                    && mouse.row == r.y
                {
                    self.bottom_open = false;
                    if matches!(self.focus, Focus::Git | Focus::Terminal) {
                        self.focus = Focus::Editor;
                    }
                    return;
                }
            }
            for (idx, r) in self.last_bottom_tab_rects.iter().enumerate() {
                if mouse.column >= r.x && mouse.column < r.x + r.width && mouse.row == r.y {
                    match idx {
                        0 => self.open_bottom(BottomTab::Terminal),
                        1 => self.open_bottom(BottomTab::Git),
                        2 => self.open_bottom(BottomTab::Problems),
                        _ => self.open_bottom(BottomTab::Todo),
                    }
                    return;
                }
            }
            if self.bottom_tab == BottomTab::Git {
                if let Some(area) = self.last_git_area {
                    if mouse.column >= area.x
                        && mouse.column < area.x + area.width
                        && mouse.row >= area.y
                        && mouse.row < area.y + area.height
                    {
                        self.focus = Focus::Git;
                        let idx = self.last_git_start + (mouse.row - area.y) as usize;
                        if idx < self.git.rows().len() {
                            self.git.selected = idx;
                        }
                        return;
                    }
                }
            }
            if self.bottom_tab == BottomTab::Terminal {
                if let Some(area) = self.last_term_area {
                    if mouse.column >= area.x
                        && mouse.column < area.x + area.width
                        && mouse.row >= area.y
                        && mouse.row < area.y + area.height
                    {
                        self.focus = Focus::Terminal;
                        return;
                    }
                }
            }
            if self.bottom_tab == BottomTab::Problems {
                if let Some(area) = self.last_problems_area {
                    if mouse.column >= area.x
                        && mouse.column < area.x + area.width
                        && mouse.row >= area.y
                        && mouse.row < area.y + area.height
                    {
                        self.focus = Focus::Problems;
                        let idx = self.last_problems_start + (mouse.row - area.y) as usize;
                        self.jump_to_problem(idx);
                        return;
                    }
                }
            }
            if self.bottom_tab == BottomTab::Todo {
                if let Some(area) = self.last_todo_area {
                    if mouse.column >= area.x
                        && mouse.column < area.x + area.width
                        && mouse.row >= area.y
                        && mouse.row < area.y + area.height
                    {
                        self.focus = Focus::Todo;
                        let idx = self.last_todo_start + (mouse.row - area.y) as usize;
                        self.jump_to_todo(idx);
                        return;
                    }
                }
            }
        }
        // explorer sidebar
        if self.sidebar_visible {
            if let Some(area) = self.last_sidebar_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row > area.y
                    && mouse.row < area.y + area.height
                {
                    self.focus = Focus::Explorer;
                    let row_in = (mouse.row - area.y - 1) as usize;
                    let idx = self.last_tree_start + row_in;
                    if idx < self.tree.visible().len() {
                        self.tree.selected = idx;
                        if let Some(p) = self.tree.toggle_or_open() {
                            self.open_file(&p);
                            self.focus = Focus::Editor;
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
                self.focus = Focus::Editor;
                let is_double = matches!(
                    self.last_click,
                    Some((t, c, r))
                        if c == mouse.column
                            && r == mouse.row
                            && t.elapsed() <= Duration::from_millis(400)
                );
                if is_double {
                    self.last_click = None;
                    let editor = self.active_editor_mut();
                    let line = editor.scroll_line + (mouse.row - area.y) as usize;
                    let disp = editor.scroll_col + (mouse.column - area.x) as usize;
                    let off = editor.offset_at_display_col(line, disp);
                    let (s, e) = crate::editor::word_range_at(editor.rope(), off);
                    editor.place_cursor(e, false);
                    editor.cursor.anchor = Some(s);
                    editor.history_break();
                } else {
                    self.last_click = Some((Instant::now(), mouse.column, mouse.row));
                    let editor = self.active_editor_mut();
                    let line = editor.scroll_line + (mouse.row - area.y) as usize;
                    let disp = editor.scroll_col + (mouse.column - area.x) as usize;
                    let off = editor.offset_at_display_col(line, disp);
                    editor.place_cursor(off, mouse.modifiers.contains(KeyModifiers::SHIFT));
                }
            }
        }
    }

    /// Dragging in the editor extends the selection from the click point.
    fn mouse_drag_left(&mut self, mouse: MouseEvent) {
        if self.focus != Focus::Editor {
            return;
        }
        let Some(area) = self.last_editor_area else {
            return;
        };
        if mouse.column >= area.x
            && mouse.column < area.x + area.width
            && mouse.row >= area.y
            && mouse.row < area.y + area.height
        {
            let editor = self.active_editor_mut();
            let line = editor.scroll_line + (mouse.row - area.y) as usize;
            let disp = editor.scroll_col + (mouse.column - area.x) as usize;
            let off = editor.offset_at_display_col(line, disp);
            editor.place_cursor(off, true);
        }
    }

    fn mouse_scroll(&mut self, mouse: MouseEvent, delta: i32) {
        if self.bottom_open && self.bottom_tab == BottomTab::Problems {
            if let Some(area) = self.last_problems_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row >= area.y
                    && mouse.row < area.y + area.height
                {
                    self.move_problems(delta);
                    return;
                }
            }
        }
        if self.bottom_open && self.bottom_tab == BottomTab::Todo {
            if let Some(area) = self.last_todo_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row >= area.y
                    && mouse.row < area.y + area.height
                {
                    self.move_todo(delta);
                    return;
                }
            }
        }
        if self.bottom_open && self.bottom_tab == BottomTab::Git {
            if let Some(area) = self.last_git_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row >= area.y
                    && mouse.row < area.y + area.height
                {
                    self.git.move_selection(delta);
                    return;
                }
            }
        }
        if self.bottom_open && self.bottom_tab == BottomTab::Terminal {
            if let Some(area) = self.last_term_area {
                if mouse.column >= area.x
                    && mouse.column < area.x + area.width
                    && mouse.row >= area.y
                    && mouse.row < area.y + area.height
                {
                    self.focus = Focus::Terminal;
                    if let Some(t) = self.term.as_mut() {
                        let cur = t.scrollback();
                        let target = if delta < 0 {
                            cur + (-delta as usize)
                        } else {
                            cur.saturating_sub(delta as usize)
                        };
                        t.set_scrollback(target.min(t.scrollback_len()));
                    }
                    return;
                }
            }
        }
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

/// Flatten a diagnostics map into panel rows sorted by path/position.
pub fn problems_from(map: &HashMap<String, Vec<Diagnostic>>) -> Vec<ProblemItem> {
    let mut out: Vec<ProblemItem> = Vec::new();
    for (uri, diags) in map {
        let Some(path) = lsp::path_from_uri(uri) else {
            continue;
        };
        for d in diags {
            out.push(ProblemItem {
                path: path.clone(),
                range: d.range,
                severity: d.severity,
                message: d.message.clone(),
            });
        }
    }
    out.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.range.start.line.cmp(&b.range.start.line))
            .then(a.range.start.character.cmp(&b.range.start.character))
    });
    out
}

fn load_recent_files(state_dir: &Path) -> Vec<PathBuf> {
    match std::fs::read_to_string(state_dir.join("recent.txt")) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(20)
            .map(PathBuf::from)
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn write_recent_files(state_dir: &Path, recent: &[PathBuf]) {
    let mut out = String::new();
    for p in recent {
        out.push_str(&p.display().to_string());
        out.push('\n');
    }
    let _ = std::fs::write(state_dir.join("recent.txt"), out);
}

/// Truncate to `max` chars (diff/log payloads stay bounded).
fn cap_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("\n… (truncated)");
    out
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
        // Re-opening an already-open file activates its existing tab.
        let p = app.tabs[0].path().unwrap().to_path_buf();
        app.open_file(&p);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 0);
        assert_eq!(
            app.recent_files[0].file_name().unwrap(),
            "a.txt",
            "reopened file becomes most recent"
        );
    }

    #[test]
    fn goto_line_moves_cursor() {
        let mut app = test_app("goto");
        app.goto_line_submit("1:3").unwrap();
        assert_eq!(app.active_editor().cursor_offset(), 2);
        app.goto_line_submit("99").unwrap();
        assert_eq!(app.active_editor().cursor_line_col().0, 1); // clamped to last line
        assert!(app.goto_line_submit("0").is_err());
        assert!(app.goto_line_submit("x").is_err());
    }

    #[test]
    fn palette_matching_and_execution() {
        assert_eq!(palette_matches("").len(), command_items().len());
        let hits = palette_matches("save all");
        assert_eq!(hits.first(), Some(&Command::SaveAll));
        assert!(palette_matches("git").contains(&Command::OpenGit));
        assert!(palette_matches("zzzzqq").is_empty());

        let mut app = test_app("palette");
        app.execute_command(Command::OpenTerminal);
        assert!(app.bottom_open);
        assert_eq!(app.focus, Focus::Terminal);
        app.execute_command(Command::OpenProblems);
        assert_eq!(app.focus, Focus::Problems);
        app.execute_command(Command::NewTab);
        assert!(app.tabs.len() > 2);
    }

    #[test]
    fn problems_flattened_and_sorted() {
        let mk = |line: u32, ch: u32, msg: &str| Diagnostic {
            range: LspRange {
                start: LspPosition { line, character: ch },
                end: LspPosition { line, character: ch + 1 },
            },
            severity: LspSeverity::Error,
            message: msg.to_string(),
            source: None,
        };
        let mut map: HashMap<String, Vec<Diagnostic>> = HashMap::new();
        map.insert(
            "file:///b.rs".to_string(),
            vec![mk(0, 0, "in-b")],
        );
        map.insert(
            "file:///a.rs".to_string(),
            vec![mk(5, 0, "second"), mk(1, 2, "first")],
        );
        let items = problems_from(&map);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].message, "first");
        assert_eq!(items[2].message, "in-b");
    }

    #[test]
    fn todo_scan_finds_markers() {
        let mut app = test_app("todo");
        std::fs::write(
            app.project_root.join("markers.rs"),
            "// TODO: fix this\nfn x() {} // FIXME later\n",
        )
        .unwrap();
        app.refresh_todos();
        assert_eq!(app.todo_matches.len(), 2);
        assert_eq!(app.todo_matches[0].line_no, 0);
    }

    #[test]
    fn save_all_writes_every_named_tab() {
        let mut app = test_app("saveall");
        app.active_editor_mut().insert_char('X');
        app.activate_tab(1);
        app.active_editor_mut().insert_char('Y');
        app.save_all();
        assert!(!app.tabs[0].is_dirty());
        assert!(!app.tabs[1].is_dirty());
        let a = std::fs::read_to_string(app.tabs[0].path().unwrap()).unwrap();
        let b = std::fs::read_to_string(app.tabs[1].path().unwrap()).unwrap();
        assert!(a.starts_with('X'), "{a:?}");
        assert!(b.starts_with('Y'), "{b:?}");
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
