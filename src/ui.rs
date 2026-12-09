//! Rendering. Layout: tab bar / explorer+editor / status bar / nano-style
//! shortcut bar (plus a prompt line when an input overlay is open).
//!
//! Background discipline (spec): the editor area is never given a solid
//! background — no `Style::bg` on the editor block, paragraph, or lines —
//! leaving default-background cells unset; the terminal's own
//! transparency/blur shows through those cells. Solid fills appear only in the
//! sidebar (Mantle), the status/shortcut bars (Mantle), and selection
//! spans (Surface0). Borders and gutters use Crust as a *foreground*.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthChar;

use crate::app::{palette_matches, App, BottomTab, Focus, Overlay, SearchFocus, SearchScope};
use crate::editor::display_width_str;
use crate::git::{GitRow, Section};
use crate::lsp::{position_to_offset, LspSeverity};
use crate::theme::Theme;

/// Vertical layout slices. Pure so tiny terminals are testable:
/// the editor always keeps at least one row whenever the frame has rows
/// beyond the fixed bars.
pub struct LayoutAreas {
    pub tabs: Rect,
    pub main: Rect,
    pub bottom: Option<Rect>,
    pub prompt: Option<Rect>,
    pub status: Rect,
    pub shortcuts: Rect,
}

pub fn layout_areas(
    area: Rect,
    panel_open: bool,
    panel_height: u16,
    input_open: bool,
) -> LayoutAreas {
    let fixed = 3 + if input_open { 1 } else { 0 }; // tabs + status + shortcuts (+prompt)
    let panel_h = if panel_open {
        let desired = panel_height.clamp(4, 18);
        let max_allowed = area.height.saturating_sub(fixed + 1);
        desired.min(max_allowed.max(1))
    } else {
        0
    };
    let mut constraints: Vec<Constraint> = vec![Constraint::Length(1), Constraint::Min(0)];
    if panel_open {
        constraints.push(Constraint::Length(panel_h));
    }
    if input_open {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(1));
    constraints.push(Constraint::Length(1));
    let chunks = Layout::vertical(constraints).split(area);
    let mut idx = 2usize;
    let bottom = if panel_open {
        let r = chunks[idx];
        idx += 1;
        Some(r)
    } else {
        None
    };
    let prompt = if input_open {
        let r = chunks[idx];
        idx += 1;
        Some(r)
    } else {
        None
    };
    LayoutAreas {
        tabs: chunks[0],
        main: chunks[1],
        bottom,
        prompt,
        status: chunks[idx],
        shortcuts: chunks[idx + 1],
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let theme = app.theme.clone();
    let area = frame.area();
    let input_open = matches!(app.overlay, Overlay::Input(_));
    let areas = layout_areas(area, app.bottom_open, app.panel_height, input_open);

    draw_tabbar(frame, areas.tabs, app, &theme);

    let show_sidebar = app.sidebar_visible && areas.main.width >= 56;
    let editor_area = if show_sidebar {
        let parts =
            Layout::horizontal([Constraint::Length(28), Constraint::Min(0)]).split(areas.main);
        draw_sidebar(frame, parts[0], app, &theme);
        parts[1]
    } else {
        areas.main
    };
    draw_editor(frame, editor_area, app, &theme);
    if let Some(bottom) = areas.bottom {
        draw_bottom_panel(frame, bottom, app, &theme);
    }
    if let Some(prompt) = areas.prompt {
        draw_input_prompt(frame, prompt, app, &theme);
    }
    draw_statusbar(frame, areas.status, app, &theme);
    draw_shortcuts(frame, areas.shortcuts, app, &theme);
    draw_overlay(frame, area, app, &theme);
}

fn draw_tabbar(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    let infos: Vec<(String, bool, bool)> = app
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| (t.title(), t.is_dirty(), i == app.active))
        .collect();
    app.last_tab_rects.clear();
    app.last_tab_close_rects.clear();
    let mut spans: Vec<Span> = Vec::new();
    let mut x = area.x;
    let right = area.x + area.width;
    for (title, dirty, is_active) in &infos {
        let dirty_part = if *dirty { " ●" } else { "" };
        let label = format!(" {title}{dirty_part} × ");
        let w = display_width_str(&label, 0, 4) as u16;
        if x + w > right {
            if *is_active {
                // active tab itself doesn't fit: still register a 1-cell rect
                app.last_tab_rects
                    .push(Rect::new(x.min(right.saturating_sub(1)), area.y, 1, 1));
                app.last_tab_close_rects.push(None);
            }
            break;
        }
        let close_x = x + w.saturating_sub(2);
        app.last_tab_rects.push(Rect::new(x, area.y, w, 1));
        app.last_tab_close_rects
            .push(Some(Rect::new(close_x, area.y, 1, 1)));
        let style = if *is_active {
            Style::default()
                .fg(theme.cursor_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.secondary_text())
        };
        spans.push(Span::styled(label, style));
        x += w;
    }
    if spans.is_empty() {
        spans.push(Span::raw(""));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_sidebar(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    app.last_sidebar_area = Some(area);
    let active_path = app.active_editor().path().map(|p| p.to_path_buf());
    let visible: Vec<(String, String, bool, bool, usize)> = app
        .tree
        .visible_with_depth()
        .iter()
        .map(|(n, d)| {
            (
                n.name.clone(),
                n.path.to_string_lossy().into_owned(),
                n.is_dir,
                n.expanded,
                *d,
            )
        })
        .collect();
    let rows = area.height.saturating_sub(2) as usize;
    if rows > 0 {
        if app.tree.selected < app.tree_scroll {
            app.tree_scroll = app.tree.selected;
        } else if app.tree.selected >= app.tree_scroll + rows {
            app.tree_scroll = app.tree.selected + 1 - rows;
        }
    }
    let start = app.tree_scroll.min(visible.len());
    app.last_tree_start = start;
    let mut lines: Vec<Line> = Vec::new();
    for (i, (name, path_str, is_dir, expanded, depth)) in
        visible.iter().enumerate().skip(start).take(rows)
    {
        let indent = "  ".repeat(*depth);
        let marker = if *is_dir {
            if *expanded {
                "▾ "
            } else {
                "▸ "
            }
        } else {
            "  "
        };
        let label = format!("{indent}{marker}{name}{}", if *is_dir { "/" } else { "" });
        let mut style = if *is_dir {
            Style::default().fg(theme.blue)
        } else {
            Style::default().fg(theme.text)
        };
        if i == app.tree.selected {
            style = style.bg(theme.selection_bg()).add_modifier(Modifier::BOLD);
        } else if Some(path_str.as_str())
            == active_path.as_deref().map(|p| p.to_str().unwrap_or(""))
        {
            style = style.bg(theme.inactive_selection_bg());
        }
        lines.push(Line::from(Span::styled(label, style)));
    }
    let border_color = if app.focus == Focus::Explorer {
        theme.cursor_color()
    } else {
        theme.border_color()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" EXPLORER ")
        .title_style(Style::default().fg(theme.secondary_text()))
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.sidebar_bg()).fg(theme.text));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_bottom_panel(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    if area.height < 2 || area.width < 8 {
        // too small to render meaningfully; still record no areas
        app.last_bottom_tab_rects.clear();
        app.last_panel_close_rect = None;
        return;
    }
    let border_color = if matches!(
        app.focus,
        Focus::Git | Focus::Terminal | Focus::Problems | Focus::Todo
    ) {
        theme.cursor_color()
    } else {
        theme.border_color()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(inner);
    let (header, content) = (parts[0], parts[1]);

    // Header: pane tabs on the left, a summary on the right, close at the edge.
    let tabs: [(&str, BottomTab); 4] = [
        (" Terminal ", BottomTab::Terminal),
        (" Git ", BottomTab::Git),
        (" Problems ", BottomTab::Problems),
        (" TODO ", BottomTab::Todo),
    ];
    let mut header_spans: Vec<Span> = Vec::new();
    let mut used: u16 = 0;
    app.last_bottom_tab_rects.clear();
    for (label, tab) in tabs {
        let w = display_width_str(label, 0, 4) as u16;
        let clipped = w.min(header.width.saturating_sub(used));
        app.last_bottom_tab_rects
            .push(Rect::new(header.x + used, header.y, clipped, 1));
        let style = if app.bottom_tab == tab {
            Style::default()
                .fg(theme.cursor_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.secondary_text())
        };
        header_spans.push(Span::styled(label, style));
        used += w;
    }
    let close_x = header.x + header.width.saturating_sub(1);
    app.last_panel_close_rect = Some(Rect::new(close_x, header.y, 1, 1));
    let right_text = match app.bottom_tab {
        BottomTab::Git => match (&app.git.error, &app.git.status) {
            (Some(_), None) => "not a repository".to_string(),
            (_, Some(s)) => {
                let mut t = s
                    .branch
                    .clone()
                    .unwrap_or_else(|| "(detached HEAD)".to_string());
                if s.ahead > 0 {
                    t.push_str(&format!(" ↑{}", s.ahead));
                }
                if s.behind > 0 {
                    t.push_str(&format!(" ↓{}", s.behind));
                }
                t
            }
            _ => String::new(),
        },
        BottomTab::Terminal => match &app.term {
            Some(t) => t.shell_name.clone(),
            None => "shell".to_string(),
        },
        BottomTab::Problems => {
            let n = app.problems().len();
            if n == 0 {
                "no problems".to_string()
            } else {
                format!("{n} problem(s)")
            }
        }
        BottomTab::Todo => format!("{} marker(s)", app.todo_matches.len()),
    };
    let right_w = display_width_str(&right_text, 0, 4) as u16;
    if header.width > used + right_w + 2 {
        let pad = header.width - used - right_w - 1;
        header_spans.push(Span::raw(" ".repeat(pad as usize)));
        header_spans.push(Span::styled(
            right_text,
            Style::default().fg(theme.secondary_text()),
        ));
        header_spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), header);

    match app.bottom_tab {
        BottomTab::Git => draw_git_panel(frame, content, app, theme),
        BottomTab::Terminal => draw_terminal_panel(frame, content, app, theme),
        BottomTab::Problems => draw_problems_panel(frame, content, app, theme),
        BottomTab::Todo => draw_todo_panel(frame, content, app, theme),
    }
}

fn draw_problems_panel(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    app.last_problems_area = Some(area);
    if area.height == 0 {
        return;
    }
    let items = app.problems();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No problems",
                Style::default().fg(theme.green),
            ))),
            area,
        );
        app.last_problems_start = 0;
        return;
    }
    let root = app.project_root.clone();
    let labels: Vec<(String, String, crate::lsp::LspSeverity)> = items
        .iter()
        .map(|p| {
            let rel = match p.path.strip_prefix(&root) {
                Ok(r) => r.display().to_string(),
                Err(_) => p.path.display().to_string(),
            };
            (
                format!(
                    "{}:{}:{}",
                    rel,
                    p.range.start.line + 1,
                    p.range.start.character + 1
                ),
                p.message.clone(),
                p.severity,
            )
        })
        .collect();
    if app.problems_selected >= labels.len() {
        app.problems_selected = labels.len() - 1;
    }
    let visible = area.height as usize;
    if app.problems_selected < app.problems_scroll {
        app.problems_scroll = app.problems_selected;
    } else if visible > 0 && app.problems_selected >= app.problems_scroll + visible {
        app.problems_scroll = app.problems_selected + 1 - visible;
    }
    let start = app.problems_scroll.min(labels.len().saturating_sub(1));
    app.last_problems_start = start;
    let mut lines: Vec<Line> = Vec::with_capacity(visible);
    for (i, (loc, msg, sev)) in labels.iter().enumerate().skip(start).take(visible) {
        let (icon, color) = match sev {
            crate::lsp::LspSeverity::Error => ("✗", theme.error_color()),
            crate::lsp::LspSeverity::Warning => ("⚠", theme.warning_color()),
            crate::lsp::LspSeverity::Information => ("ℹ", theme.info_color()),
            crate::lsp::LspSeverity::Hint => ("💡", theme.info_color()),
        };
        let selected = i == app.problems_selected;
        let sev_style = if selected {
            Style::default().fg(theme.text).bg(theme.selection_bg())
        } else {
            Style::default().fg(color)
        };
        let text_style = if selected {
            Style::default()
                .fg(theme.text)
                .bg(theme.selection_bg())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        let msg_style = if selected {
            text_style
        } else {
            Style::default().fg(theme.secondary_text())
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{icon} "), sev_style),
            Span::styled(format!("{loc}  "), text_style),
            Span::styled(msg.clone(), msg_style),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_todo_panel(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    app.last_todo_area = Some(area);
    if area.height == 0 {
        return;
    }
    if app.todo_matches.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No TODO/FIXME/HACK/XXX markers in the project",
                Style::default().fg(theme.comment_color()),
            ))),
            area,
        );
        app.last_todo_start = 0;
        return;
    }
    let root = app.project_root.clone();
    let labels: Vec<String> = app
        .todo_matches
        .iter()
        .map(|m| {
            let rel = match m.path.strip_prefix(&root) {
                Ok(r) => r.display().to_string(),
                Err(_) => m.path.display().to_string(),
            };
            format!(
                "{}:{}:{}  {}",
                rel,
                m.line_no + 1,
                m.col + 1,
                m.line_text.trim()
            )
        })
        .collect();
    if app.todo_selected >= labels.len() {
        app.todo_selected = labels.len() - 1;
    }
    let visible = area.height as usize;
    if app.todo_selected < app.todo_scroll {
        app.todo_scroll = app.todo_selected;
    } else if visible > 0 && app.todo_selected >= app.todo_scroll + visible {
        app.todo_scroll = app.todo_selected + 1 - visible;
    }
    let start = app.todo_scroll.min(labels.len().saturating_sub(1));
    app.last_todo_start = start;
    let mut lines: Vec<Line> = Vec::with_capacity(visible);
    for (i, label) in labels.iter().enumerate().skip(start).take(visible) {
        let style = if i == app.todo_selected {
            Style::default()
                .fg(theme.text)
                .bg(theme.selection_bg())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.secondary_text())
        };
        lines.push(Line::from(Span::styled(label.clone(), style)));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_git_panel(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    app.last_git_area = Some(area);
    if area.height == 0 {
        return;
    }
    if app.git.status.is_none() {
        let msg = app
            .git
            .error
            .clone()
            .unwrap_or_else(|| "Not a git repository".to_string());
        let lines = vec![
            Line::from(Span::styled(
                msg,
                Style::default().fg(theme.warning_color()),
            )),
            Line::from(Span::styled(
                "Tip: run `git init` in the integrated terminal (Alt+T).",
                Style::default().fg(theme.comment_color()),
            )),
        ];
        frame.render_widget(Paragraph::new(lines), area);
        app.last_git_start = 0;
        return;
    }
    let Some(status) = app.git.status.as_ref() else {
        app.last_git_start = 0;
        return;
    };
    let rows_data: Vec<(GitRow, Option<(String, String)>)> = {
        let rows = app.git.rows();
        rows.iter()
            .map(|r| {
                let info = match r {
                    GitRow::Entry { section, path } => {
                        let list = match section {
                            Section::Staged => &status.staged,
                            Section::Unstaged => &status.unstaged,
                            Section::Untracked => &status.untracked,
                        };
                        list.iter()
                            .find(|e| &e.path == path)
                            .map(|e| (e.code.clone(), e.display_path()))
                    }
                    _ => None,
                };
                (r.clone(), info)
            })
            .collect()
    };
    if rows_data.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Working tree clean",
                Style::default().fg(theme.green),
            ))),
            area,
        );
        app.last_git_start = 0;
        return;
    }
    let visible = area.height as usize;
    if app.git.selected < app.git.scroll {
        app.git.scroll = app.git.selected;
    } else if visible > 0 && app.git.selected >= app.git.scroll + visible {
        app.git.scroll = app.git.selected + 1 - visible;
    }
    let start = app.git.scroll.min(rows_data.len().saturating_sub(1));
    app.last_git_start = start;
    let mut lines: Vec<Line> = Vec::with_capacity(visible);
    for (i, (row, info)) in rows_data.iter().enumerate().skip(start).take(visible) {
        let selected = i == app.git.selected;
        let line = match row {
            GitRow::StagedHeader(n) => Line::from(Span::styled(
                format!("Staged changes ({n})"),
                Style::default()
                    .fg(theme.secondary_text())
                    .add_modifier(Modifier::BOLD),
            )),
            GitRow::UnstagedHeader(n) => Line::from(Span::styled(
                format!("Changes ({n})"),
                Style::default()
                    .fg(theme.secondary_text())
                    .add_modifier(Modifier::BOLD),
            )),
            GitRow::UntrackedHeader(n) => Line::from(Span::styled(
                format!("Untracked ({n})"),
                Style::default()
                    .fg(theme.secondary_text())
                    .add_modifier(Modifier::BOLD),
            )),
            GitRow::Entry { section, .. } => {
                let (code, label) = info.clone().unwrap_or_default();
                let code_style = match section {
                    Section::Staged => Style::default().fg(theme.green),
                    Section::Unstaged => Style::default().fg(theme.yellow),
                    Section::Untracked => Style::default().fg(theme.comment_color()),
                };
                let text_style = if selected {
                    Style::default()
                        .fg(theme.text)
                        .bg(theme.selection_bg())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.text)
                };
                Line::from(vec![
                    Span::styled(
                        format!("  {code} "),
                        if selected { text_style } else { code_style },
                    ),
                    Span::styled(label, text_style),
                ])
            }
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_terminal_panel(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    app.last_term_area = Some(area);
    if area.width == 0 || area.height == 0 {
        return;
    }
    app.ensure_terminal(area.width, area.height);
    if let Some(err) = &app.term_error {
        let lines = vec![
            Line::from(Span::styled(
                format!("Terminal unavailable: {err}"),
                Style::default().fg(theme.error_color()),
            )),
            Line::from(Span::styled(
                "Press Alt+T to retry after fixing $SHELL.",
                Style::default().fg(theme.comment_color()),
            )),
        ];
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }
    let Some(term) = app.term.as_ref() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Starting terminal…",
                Style::default().fg(theme.comment_color()),
            ))),
            area,
        );
        return;
    };
    let mut lines = term.screen_lines();
    let exited_msg = term.exited.clone();
    if let Some(msg) = &exited_msg {
        let status_line = format!(" [{msg} — press Enter or r to restart] ");
        let w = area.width as usize;
        let padded = format!("{status_line:<w$}");
        if lines.len() >= area.height as usize && !lines.is_empty() {
            lines.truncate(lines.len() - 1);
        }
        lines.push(Line::from(Span::styled(
            padded,
            Style::default().fg(theme.warning_color()),
        )));
    }
    frame.render_widget(Paragraph::new(lines), area);
    if app.focus == Focus::Terminal && exited_msg.is_none() {
        let (col, row) = term.cursor_position();
        if col < area.width && row < area.height {
            frame.set_cursor_position((area.x + col, area.y + row));
        }
    }
}

/// Colourised diff lines: `+` green, `-` red, `@@` sapphire, headers dim.
pub fn diff_lines(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|l| {
            let style = if l.starts_with('+') && !l.starts_with("+++") {
                Style::default().fg(Color::Rgb(0xa6, 0xe3, 0xa1))
            } else if l.starts_with('-') && !l.starts_with("---") {
                Style::default().fg(Color::Rgb(0xf3, 0x8b, 0xa8))
            } else if l.starts_with("@@") {
                Style::default().fg(Color::Rgb(0x74, 0xc7, 0xec))
            } else if l.starts_with("diff ")
                || l.starts_with("index ")
                || l.starts_with("+++")
                || l.starts_with("---")
            {
                Style::default().fg(Color::Rgb(0xa6, 0xad, 0xc8))
            } else {
                Style::default().fg(Color::Rgb(0xcd, 0xd6, 0xf4))
            };
            Line::from(Span::styled(l.to_string(), style))
        })
        .collect()
}

struct EditorSnapshot {
    scroll_line: usize,
    scroll_col: usize,
    line_count: usize,
    cursor_line: usize,
    cursor_disp: usize,
    // per visible line: (disp_start, disp_end) selection segment
    selection_segs: Vec<Option<(usize, usize)>>,
    // (line, disp_start, disp_end, color)
    diag_segs: Vec<(usize, usize, usize, Color)>,
}

fn draw_editor(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    let border_color = if app.focus == Focus::Editor {
        theme.cursor_color()
    } else {
        theme.border_color()
    };
    let title = {
        let tab = app.active_tab();
        let dirty = if tab.is_dirty() { " ●" } else { "" };
        match tab.path() {
            Some(p) => format!(" {}{dirty} — {} ", tab.title(), p.display()),
            None => format!(" {}{dirty} ", tab.title()),
        }
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .title_style(Style::default().fg(theme.secondary_text()))
        .border_style(Style::default().fg(border_color));
    // The editor block carries no background style; empty cells use the
    // terminal's default background.
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let line_count = app.active_editor().buffer().line_count();
    let digits = format!("{line_count}").len() as u16;
    let gutter_w = (digits + 1).max(2);
    let parts = Layout::horizontal([Constraint::Length(gutter_w), Constraint::Min(0)]).split(inner);
    let (gutter_area, text_area) = (parts[0], parts[1]);
    app.last_editor_area = Some(text_area);

    let rows = text_area.height as usize;
    app.active_editor_mut()
        .set_viewport(rows, text_area.width as usize);

    // Snapshot everything needed (immutable), then highlight (mutable).
    let snap = {
        let editor = app.active_editor();
        let scroll_line = editor.scroll_line.min(line_count.saturating_sub(1));
        let (cursor_line, _) = editor.cursor_line_col();
        let mut selection_segs = Vec::with_capacity(rows);
        for i in 0..rows {
            let line = scroll_line + i;
            selection_segs.push(if line >= line_count {
                None
            } else if let Some((s, e)) = editor.cursor.selection().filter(|(a, b)| a != b) {
                let ls = editor.buffer().line_start_char(line);
                let le = editor.buffer().line_end_char(line);
                let ss = s.max(ls);
                let se = e.min(le);
                if ss < se {
                    Some((
                        editor.display_col_of_offset(ss),
                        editor.display_col_of_offset(se),
                    ))
                } else {
                    None
                }
            } else {
                None
            });
        }
        let diags = app.diagnostics_for_active();
        let mut diag_segs = Vec::new();
        for d in &diags {
            let s_off = position_to_offset(editor.rope(), d.range.start);
            let e_off = position_to_offset(editor.rope(), d.range.end);
            let (sl, _) = editor.buffer().offset_to_line_col(s_off);
            let (_el, _) = editor.buffer().offset_to_line_col(e_off);
            let color = match d.severity {
                LspSeverity::Error => theme.error_color(),
                LspSeverity::Warning => theme.warning_color(),
                LspSeverity::Information | LspSeverity::Hint => theme.info_color(),
            };
            diag_segs.push((
                sl,
                editor.display_col_of_offset(s_off),
                editor.display_col_of_offset(e_off),
                color,
            ));
        }
        EditorSnapshot {
            scroll_line,
            scroll_col: editor.scroll_col,
            line_count,
            cursor_line,
            cursor_disp: editor.cursor_display_col(),
            selection_segs,
            diag_segs,
        }
    };

    let raw_lines = app.visible_lines(snap.scroll_line, rows);
    let mut text_lines: Vec<Line> = Vec::with_capacity(rows);
    let mut gutter_lines: Vec<Line> = Vec::with_capacity(rows);
    for i in 0..rows {
        let line_no = snap.scroll_line + i;
        if line_no >= snap.line_count {
            text_lines.push(Line::raw(""));
            gutter_lines.push(Line::raw(""));
            continue;
        }
        let raw = raw_lines.get(i).cloned().unwrap_or_else(|| Line::raw(""));
        let sel = snap.selection_segs.get(i).copied().flatten();
        let line_diags: Vec<(usize, usize, Color)> = snap
            .diag_segs
            .iter()
            .filter(|(l, _, _, _)| *l == line_no)
            .map(|(_, s, e, c)| (*s, *e, *c))
            .collect();
        let restyled = restyle_line(raw, sel, &line_diags, theme);
        text_lines.push(slice_line(
            restyled,
            snap.scroll_col,
            text_area.width as usize,
        ));
        // gutter: number + worst diagnostic marker
        let num_style = if line_no == snap.cursor_line {
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.comment_color())
        };
        let mut gspans = vec![Span::styled(
            format!("{:>width$} ", line_no + 1, width = digits as usize),
            num_style,
        )];
        if let Some((_, _, color)) = line_diags.first() {
            gspans.push(Span::styled("●", Style::default().fg(*color)));
        }
        gutter_lines.push(Line::from(gspans));
    }
    frame.render_widget(Paragraph::new(gutter_lines), gutter_area);
    frame.render_widget(Paragraph::new(text_lines), text_area);

    // terminal cursor (wide-char correct via display columns)
    if snap.cursor_line >= snap.scroll_line
        && snap.cursor_line < snap.scroll_line + rows
        && snap.cursor_disp >= snap.scroll_col
    {
        let cx = snap.cursor_disp - snap.scroll_col;
        if cx < text_area.width as usize {
            let pos = (
                text_area.x + cx as u16,
                text_area.y + (snap.cursor_line - snap.scroll_line) as u16,
            );
            app.last_cursor_rect = Some(Rect::new(pos.0, pos.1, 1, 1));
            frame.set_cursor_position(pos);
        }
    }
}

/// Apply selection background and diagnostic underline/colour to a line's
/// spans, walking by display columns.
fn restyle_line(
    line: Line<'static>,
    selection: Option<(usize, usize)>,
    diags: &[(usize, usize, Color)],
    theme: &Theme,
) -> Line<'static> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut col = 0usize;
    let mut cur_text = String::new();
    let mut cur_style: Option<Style> = None;
    for span in line.spans {
        let base = span.style;
        for c in span.content.chars() {
            let mut style = base;
            if let Some((s, e)) = selection {
                if col >= s && col < e {
                    style = style.bg(theme.selection_bg());
                }
            }
            for (ds, de, color) in diags {
                if col >= *ds && col < *de {
                    style = style.fg(*color).add_modifier(Modifier::UNDERLINED);
                }
            }
            if cur_style != Some(style) {
                if !cur_text.is_empty() {
                    out.push(Span::styled(
                        std::mem::take(&mut cur_text),
                        cur_style.unwrap(),
                    ));
                }
                cur_style = Some(style);
            }
            cur_text.push(c);
            col += UnicodeWidthChar::width(c).unwrap_or(0);
        }
    }
    if !cur_text.is_empty() {
        out.push(Span::styled(cur_text, cur_style.unwrap_or_default()));
    }
    if out.is_empty() {
        out.push(Span::raw(""));
    }
    Line::from(out)
}

/// Horizontal slice of a line by display columns [start, start+width).
fn slice_line(line: Line<'static>, start: usize, width: usize) -> Line<'static> {
    if width == 0 {
        return Line::raw("");
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut col = 0usize;
    let end = start + width;
    let mut cur_text = String::new();
    let mut cur_style: Option<Style> = None;
    for span in line.spans {
        for c in span.content.chars() {
            let w = UnicodeWidthChar::width(c).unwrap_or(0);
            let cend = col + w;
            if cend <= start {
                col = cend;
                continue;
            }
            if col >= end {
                break;
            }
            if cur_style != Some(span.style) {
                if !cur_text.is_empty() {
                    out.push(Span::styled(
                        std::mem::take(&mut cur_text),
                        cur_style.unwrap(),
                    ));
                }
                cur_style = Some(span.style);
            }
            if w == 2 && cend > end {
                // wide char would straddle the right edge: show a space
                cur_text.push(' ');
            } else if w == 2 && col < start {
                // straddles the left edge: skip (cells are misaligned anyway)
            } else {
                cur_text.push(c);
            }
            col = cend;
        }
    }
    if !cur_text.is_empty() {
        out.push(Span::styled(cur_text, cur_style.unwrap_or_default()));
    }
    Line::from(out)
}

fn draw_statusbar(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    let (errors, warnings, infos, hints) = app.diagnostic_counts_for_active();
    let editor = app.active_editor();
    let (line, _char_col) = editor.cursor_line_col();
    let disp_col = editor.cursor_display_col();
    let path_label = match editor.path() {
        Some(p) => match p.strip_prefix(&app.project_root) {
            Ok(rel) => rel.display().to_string(),
            Err(_) => p.display().to_string(),
        },
        None => editor.title(),
    };
    let dirty_mark = if editor.is_dirty() { " ●" } else { "" };
    let tab_info = if app.tabs.len() > 1 {
        format!("  Tab {}/{} ", app.active + 1, app.tabs.len())
    } else {
        String::new()
    };
    let lsp_label = if app.lsp.is_some() {
        ("rust-analyzer ✓", theme.green)
    } else {
        ("no LSP", theme.comment_color())
    };
    let diag_text = if errors + warnings + infos + hints == 0 {
        String::new()
    } else {
        format!("  ✗{errors} ⚠{warnings} ℹ{infos} 💡{hints}")
    };
    let mut spans: Vec<Span> = Vec::new();
    if let Some(status) = &app.status {
        spans.push(Span::styled(
            status.clone(),
            Style::default().fg(theme.rosewater),
        ));
        spans.push(Span::raw("   "));
    }
    spans.push(Span::styled(
        format!("{path_label}{dirty_mark}"),
        Style::default().fg(theme.text),
    ));
    spans.push(Span::styled(
        format!("{tab_info} Ln {}, Col {} ", line + 1, disp_col + 1),
        Style::default().fg(theme.secondary_text()),
    ));
    if editor.can_undo() {
        spans.push(Span::styled(
            " ↶",
            Style::default().fg(theme.secondary_text()),
        ));
    }
    if editor.can_redo() {
        spans.push(Span::styled(
            " ↷",
            Style::default().fg(theme.comment_color()),
        ));
    }
    if !diag_text.is_empty() {
        spans.push(Span::styled(
            diag_text,
            Style::default().fg(if errors > 0 {
                theme.error_color()
            } else {
                theme.warning_color()
            }),
        ));
    }
    if let Some(status) = &app.git.status {
        let mut seg = format!(
            "  ⎇ {}",
            status
                .branch
                .clone()
                .unwrap_or_else(|| "detached".to_string())
        );
        if status.ahead > 0 {
            seg.push_str(&format!(" ↑{}", status.ahead));
        }
        if status.behind > 0 {
            seg.push_str(&format!(" ↓{}", status.behind));
        }
        let dirty = status.total_changes();
        if dirty > 0 {
            seg.push_str(&format!(" ●{dirty}"));
        }
        spans.push(Span::styled(
            seg,
            Style::default().fg(theme.secondary_text()),
        ));
    }
    spans.push(Span::styled(
        format!("  {}", lsp_label.0),
        Style::default().fg(lsp_label.1),
    ));
    let p = Paragraph::new(Line::from(spans))
        .style(Style::default().bg(theme.status_bg()).fg(theme.text));
    frame.render_widget(p, area);
}

fn draw_shortcuts(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let text: &str = match &app.overlay {
        Overlay::Finder(_) => "Type to filter   ↑↓ Choose   Enter Open   Esc Cancel",
        Overlay::Search(_) => {
            "Tab Field   Alt+T Scope   Alt+R Regex   Enter Next/Replace   Ctrl+Enter Replace all   Esc Close"
        }
        Overlay::ProjectResults { .. } => "↑↓ Choose   Enter Open   Esc Back",
        Overlay::Confirm { .. } => "Enter / y Confirm   n / Esc Cancel",
        Overlay::Completion { .. } => "↑↓ Choose   Enter Insert   Esc Cancel",
        Overlay::Hover { .. } => "Esc Close   ↑↓ Move",
        Overlay::Help => "Esc Close",
        Overlay::GitDiff { .. } => "↑↓ Scroll   PgUp/PgDn Page   Esc Close",
        Overlay::GitLog { .. } => "↑↓ Choose   Enter Show commit diff   Esc Close",
        Overlay::Palette { .. } => "Type to filter   ↑↓ Choose   Enter Run command   Esc Cancel",
        Overlay::Input(_) => "Enter Confirm   ^G Cancel   Ctrl+U Clear",
        Overlay::None => match app.focus {
            Focus::Editor => {
                "^S Save   ^Q Quit   ^P Open file   ^B Explorer   ^N New tab   \
                 ^F Find   ^R Replace   ^K Cut line   ^G Help   Alt+` Panel   F8 Focus"
            }
            Focus::Explorer => {
                "↑↓ Move   Enter Open   → Expand   ← Collapse   n New file   \
                 N New folder   F2 Rename   Del Delete   r Refresh   F6 Editor"
            }
            Focus::Git => {
                "↑↓ Move   Enter Open   Space/s Stage   u Unstage   a Stage all   \
                 d Diff   c Commit   x Discard   l Log   b Branch   r Refresh   Esc Editor"
            }
            Focus::Terminal => {
                "Terminal: keys go to shell   ^C Interrupt   Alt+` Hide panel   \
                 Alt+G Git panel   F8 Cycle focus   F6 Editor"
            }
            Focus::Problems => {
                "↑↓ Move   Enter Jump to diagnostic   Esc Editor   (diagnostics come from rust-analyzer)"
            }
            Focus::Todo => {
                "↑↓ Move   Enter Jump to marker   r Rescan   Esc Editor"
            }
        },
    };
    let p = Paragraph::new(text).style(
        Style::default()
            .bg(theme.status_bg())
            .fg(theme.secondary_text()),
    );
    frame.render_widget(p, area);
}

fn draw_input_prompt(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    let Some(Overlay::Input(state)) = (match &app.overlay {
        Overlay::Input(s) => Some(Overlay::Input(s.clone())),
        _ => None,
    }) else {
        return;
    };
    let label = state.prompt_label();
    let prefix = format!("{label}: ");
    let spans = vec![
        Span::styled(
            prefix.clone(),
            Style::default()
                .fg(theme.rosewater)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(state.value.clone(), Style::default().fg(theme.text)),
    ];
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.status_bg())),
        area,
    );
    let used = display_width_str(&prefix, 0, app.config.editor.tab_width)
        + display_width_str(&state.value, 0, app.config.editor.tab_width);
    let cx = (used as u16).min(area.width.saturating_sub(1));
    frame.set_cursor_position((area.x + cx, area.y));
}

fn centered(area: Rect, pct_x: u16, pct_y: u16) -> Rect {
    let w = ((area.width as u32 * pct_x as u32) / 100) as u16;
    let h = ((area.height as u32 * pct_y as u32) / 100) as u16;
    let w = w.max(10).min(area.width);
    let h = h.max(4).min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn popup_block(title: &str, theme: &Theme) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "))
        .title_style(Style::default().fg(theme.text))
        .border_style(Style::default().fg(theme.cursor_color()))
}

fn draw_overlay(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    match &app.overlay {
        Overlay::None | Overlay::Input(_) => {}
        Overlay::GitDiff {
            title,
            text,
            scroll,
        } => {
            let rect = centered(area, 86, 82);
            frame.render_widget(Clear, rect);
            let block = popup_block(title, theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let all = diff_lines(text);
            let visible: Vec<Line> = all
                .into_iter()
                .skip(*scroll)
                .take(inner.height as usize)
                .collect();
            frame.render_widget(Paragraph::new(visible), inner);
        }
        Overlay::GitLog { commits, selected } => {
            let rect = centered(area, 72, 62);
            frame.render_widget(Clear, rect);
            let block = popup_block("Git Log — Enter shows diff", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let rows = inner.height as usize;
            let start = if *selected >= rows && rows > 0 {
                *selected + 1 - rows
            } else {
                0
            };
            let lines: Vec<Line> = commits
                .iter()
                .enumerate()
                .skip(start)
                .take(rows)
                .map(|(i, c)| {
                    let style = if i == *selected {
                        Style::default().fg(theme.text).bg(theme.selection_bg())
                    } else {
                        Style::default().fg(theme.secondary_text())
                    };
                    Line::from(Span::styled(format!("{}  {}", c.short, c.subject), style))
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Overlay::Palette { query, selected } => {
            let rect = centered(area, 56, 44);
            frame.render_widget(Clear, rect);
            let block = popup_block("Commands — Alt+P", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let matches = palette_matches(query);
            let rows = inner.height.saturating_sub(1) as usize;
            let start = if *selected >= rows && rows > 0 {
                *selected + 1 - rows
            } else {
                0
            };
            let mut lines = vec![Line::from(vec![
                Span::styled("> ", Style::default().fg(theme.rosewater)),
                Span::styled(query.clone(), Style::default().fg(theme.text)),
            ])];
            for (i, cmd) in matches.iter().enumerate().skip(start).take(rows) {
                let label = cmd.label();
                let hint = cmd.shortcut();
                let lw = display_width_str(label, 0, 4);
                let hw = display_width_str(hint, 0, 4);
                let pad = (inner.width as usize).saturating_sub(lw + hw + 1);
                let base = if i == *selected {
                    Style::default().fg(theme.text).bg(theme.selection_bg())
                } else {
                    Style::default().fg(theme.secondary_text())
                };
                lines.push(Line::from(vec![
                    Span::styled(label.to_string(), base),
                    Span::styled(" ".repeat(pad), base),
                    Span::styled(
                        hint.to_string(),
                        if i == *selected {
                            base
                        } else {
                            Style::default().fg(theme.comment_color())
                        },
                    ),
                ]));
            }
            frame.render_widget(Paragraph::new(lines), inner);
            if inner.width > 0 && inner.height > 0 {
                let cx = 2u16 + (display_width_str(query, 0, 4) as u16);
                frame.set_cursor_position((
                    inner.x + cx.min(inner.width.saturating_sub(1)),
                    inner.y,
                ));
            }
        }
        Overlay::Finder(state) => {
            let rect = centered(area, 64, 40);
            frame.render_widget(Clear, rect);
            let block = popup_block("Open File — Ctrl+P", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let rows = inner.height.saturating_sub(2) as usize;
            let start = if state.selected >= rows && rows > 0 {
                state.selected + 1 - rows
            } else {
                0
            };
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("> ", Style::default().fg(theme.rosewater)),
                    Span::styled(state.query.clone(), Style::default().fg(theme.text)),
                ]),
                Line::from(Span::styled(
                    format!("{} file(s) in project", state.items.len()),
                    Style::default().fg(theme.comment_color()),
                )),
            ];
            for (i, p) in state.items.iter().enumerate().skip(start).take(rows) {
                let label = match p.strip_prefix(&app.project_root) {
                    Ok(rel) => rel.display().to_string(),
                    Err(_) => p.display().to_string(),
                };
                let style = if i == state.selected {
                    Style::default().fg(theme.text).bg(theme.selection_bg())
                } else {
                    Style::default().fg(theme.secondary_text())
                };
                lines.push(Line::from(Span::styled(label, style)));
            }
            frame.render_widget(Paragraph::new(lines), inner);
            let cx = 2u16 + (display_width_str(&state.query, 0, 4) as u16);
            if inner.width > 0 && inner.height > 0 {
                frame.set_cursor_position((
                    inner.x + cx.min(inner.width.saturating_sub(1)),
                    inner.y,
                ));
            }
        }
        Overlay::Search(state) => {
            let rect = centered(area, 72, 44);
            frame.render_widget(Clear, rect);
            let block = popup_block("Search & Replace", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let mark = |focused: bool| if focused { "› " } else { "  " };
            let count_text = match state.scope {
                SearchScope::File => {
                    if state.query.is_empty() {
                        "type to search the current file".to_string()
                    } else if state.matches.is_empty() {
                        "no matches".to_string()
                    } else {
                        format!(
                            "match {}/{} in file",
                            state.current + 1,
                            state.matches.len()
                        )
                    }
                }
                SearchScope::Project => "Enter runs project search; results list opens".to_string(),
            };
            let scope_text = match state.scope {
                SearchScope::File => "File",
                SearchScope::Project => "Project",
            };
            let lines = vec![
                Line::from(vec![
                    Span::styled(
                        format!("{}Query:    ", mark(state.focus == SearchFocus::Query)),
                        Style::default().fg(theme.secondary_text()),
                    ),
                    Span::styled(state.query.clone(), Style::default().fg(theme.text)),
                ]),
                Line::from(vec![
                    Span::styled(
                        format!(
                            "{}Replace:  ",
                            mark(state.focus == SearchFocus::Replacement)
                        ),
                        Style::default().fg(theme.secondary_text()),
                    ),
                    Span::styled(state.replacement.clone(), Style::default().fg(theme.text)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    format!(
                        "Scope: {scope_text} (Alt+T)   Regex: {} (Alt+R)   {count_text}",
                        if state.use_regex { "on" } else { "off" }
                    ),
                    Style::default().fg(theme.comment_color()),
                )),
                Line::from(Span::styled(
                    "File scope: Enter = next/replace-one, Ctrl+Enter = replace all",
                    Style::default().fg(theme.comment_color()),
                )),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Overlay::ProjectResults {
            matches, selected, ..
        } => {
            let rect = centered(area, 82, 62);
            frame.render_widget(Clear, rect);
            let block = popup_block("Project Search Results", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let rows = inner.height as usize;
            let start = if *selected >= rows && rows > 0 {
                *selected + 1 - rows
            } else {
                0
            };
            let lines: Vec<Line> = matches
                .iter()
                .enumerate()
                .skip(start)
                .take(rows)
                .map(|(i, m)| {
                    let rel = match m.path.strip_prefix(&app.project_root) {
                        Ok(r) => r.display().to_string(),
                        Err(_) => m.path.display().to_string(),
                    };
                    let style = if i == *selected {
                        Style::default().fg(theme.text).bg(theme.selection_bg())
                    } else {
                        Style::default().fg(theme.secondary_text())
                    };
                    Line::from(Span::styled(
                        format!(
                            "{}:{}:{}  {}",
                            rel,
                            m.line_no + 1,
                            m.col + 1,
                            m.line_text.trim()
                        ),
                        style,
                    ))
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Overlay::Confirm { prompt, .. } => {
            let rect = centered(area, 56, 22);
            frame.render_widget(Clear, rect);
            let block = popup_block("Confirm", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let lines = vec![
                Line::from(Span::styled(
                    prompt.clone(),
                    Style::default().fg(theme.text),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "Enter / y = confirm      n / Esc = cancel",
                    Style::default().fg(theme.secondary_text()),
                )),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        }
        Overlay::Help => {
            let rect = centered(area, 86, 86);
            frame.render_widget(Clear, rect);
            let block = popup_block("mocha — Shortcut Help (^G / F1)", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let lines: Vec<Line> = HELP_TEXT
                .lines()
                .map(|l| Line::from(Span::styled(l.to_string(), Style::default().fg(theme.text))))
                .collect();
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
        Overlay::Hover { text } => {
            let cursor = app
                .last_cursor_rect
                .unwrap_or(Rect::new(area.x, area.y, 1, 1));
            let max_w = area.width.saturating_sub(4).clamp(10, 64);
            let need_w = text
                .lines()
                .map(|l| display_width_str(l, 0, 4) as u16 + 2)
                .max()
                .unwrap_or(10)
                .min(max_w);
            // rough wrapped height
            let mut h: u16 = 0;
            for l in text.lines() {
                let w = display_width_str(l, 0, 4) as u16;
                h += (w / need_w.max(1)).max(1);
            }
            let h = (h + 2).clamp(3, area.height);
            let y = if cursor.y + 2 + h <= area.y + area.height {
                cursor.y + 2
            } else {
                cursor.y.saturating_sub(h + 1)
            };
            let x = cursor.x.min(area.x + area.width.saturating_sub(need_w));
            let rect = Rect::new(x, y, need_w, h);
            frame.render_widget(Clear, rect);
            let block = popup_block("Hover", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let lines: Vec<Line> = text
                .lines()
                .map(|l| Line::from(Span::styled(l.to_string(), Style::default().fg(theme.text))))
                .collect();
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
        Overlay::Completion { items, selected } => {
            let cursor = app
                .last_cursor_rect
                .unwrap_or(Rect::new(area.x, area.y, 1, 1));
            let w = 48u16.min(area.width.saturating_sub(2)).max(12);
            let h = ((items.len() as u16 + 2).min(12)).min(area.height);
            let y = if cursor.y + 2 + h <= area.y + area.height {
                cursor.y + 2
            } else {
                cursor.y.saturating_sub(h + 1)
            };
            let x = cursor.x.min(area.x + area.width.saturating_sub(w));
            let rect = Rect::new(x, y, w, h);
            frame.render_widget(Clear, rect);
            let block = popup_block("Completion — ↑↓ Enter", theme);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let lines: Vec<Line> = items
                .iter()
                .enumerate()
                .take(inner.height as usize)
                .map(|(i, it)| {
                    let style = if i == *selected {
                        Style::default().fg(theme.text).bg(theme.selection_bg())
                    } else {
                        Style::default().fg(theme.secondary_text())
                    };
                    Line::from(Span::styled(it.label.clone(), style))
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }
    }
}

const HELP_TEXT: &str = "\
Editing (nano-style: ^ means hold Ctrl; this list is also in the bar below)
  ^S / ^O ............ Save file (Save As prompt for untitled tabs)
  ^Q ................. Quit (asks when tabs have unsaved changes)
  ^P ................. Open file finder (fuzzy, whole project)
  ^B ................. Show/hide explorer sidebar
  F6 ................. Switch focus: editor <-> explorer
  ^N ................. New tab       Alt+1..9 jump to tab
  Alt+, / Alt+. ...... Previous / next tab   (or click a tab)
  Alt+W .............. Close tab (asks when dirty; or click the x)
  ^F or ^W ........... Find in file
  ^R ................. Search & replace panel
       Tab ........... Switch Query/Replace field
       Alt+T ......... Toggle File/Project scope
       Alt+R ......... Toggle regex mode ($1 in replacement)
       Enter ......... Next match (or replace-one in Replace field)
       Ctrl+Enter .... Replace all (one undo step)
       F3 ............ Next match
  ^K ................. Cut selection, or whole line when no selection
  ^C / ^X ............ Copy / cut selection
  ^U or ^V ........... Paste
  ^Z / ^Y ............ Undo / redo
  ^A / ^E ............ Line start / line end    Alt+A select all
  Alt+L .............. Go to line (:col)        Alt+S save all named tabs
  Alt+P .............. Command palette (fuzzy)
  Arrows/Home/End .... Move    Ctrl+Arrows word jump    Shift extend
  ^G or F1 ........... This help

Explorer (F6 to focus, then:)
  Up/Down ............ Move     Enter open / expand / collapse
  n / N .............. New file / new folder     F2 rename
  Del ................ Delete (asks first)       r refresh

LSP (rust-analyzer, when running — see status bar)
  Alt+H .............. Hover at cursor
  Ctrl+] ............. Go to definition
  Ctrl+Space ......... Completion
  F2 ................. Rename symbol (project-wide, undoable in open files)

Bottom panel — Git (Alt+G) and integrated Terminal (Alt+T):
  Alt+` .............. Show/hide bottom panel    F8 cycle pane focus
  Git: Space/s stage, u unstage, a stage all, d diff, c commit,
       x discard (asks), l log, b checkout branch, r refresh
  Terminal: every key goes to your shell ($SHELL in a real PTY);
       ^C interrupts, Alt+` hides the panel, Alt+G jumps to Git.
  Problems (Alt+O): LSP diagnostics list; Enter jumps to the location.
  TODO (Alt+Y): TODO/FIXME/HACK/XXX markers in the project; Enter jumps.
       If the shell exits, Enter or r restarts it.

Mouse: click tabs/explorer/editor/panel, drag in the editor to select,
double-click selects a word, wheel scrolls. ^B toggles the explorer.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_keeps_editor_on_tiny_terminal() {
        for (w, h) in [(40u16, 10u16), (20, 6), (120, 40)] {
            let area = Rect::new(0, 0, w, h);
            let l = layout_areas(area, true, 12, false);
            assert!(l.main.height >= 1, "main collapsed at {w}x{h}");
            assert!(l.bottom.is_some());
            // slices must tile without overflow: last row ends at h
            assert_eq!(l.shortcuts.y + l.shortcuts.height, h, "at {w}x{h}");
        }
        // absurd 10x4: must still tile without panicking (main may be 0)
        let l = layout_areas(Rect::new(0, 0, 10, 4), true, 12, false);
        assert_eq!(l.shortcuts.y + l.shortcuts.height, 4);
    }

    #[test]
    fn layout_without_panel_has_no_bottom() {
        let l = layout_areas(Rect::new(0, 0, 80, 24), false, 12, true);
        assert!(l.bottom.is_none());
        assert!(l.prompt.is_some());
        assert_eq!(l.shortcuts.y, 23);
    }

    #[test]
    fn diff_line_colours() {
        let lines = diff_lines("+added\n-removed\n@@ hunk @@\n context\ndiff --git a b");
        let fg = |i: usize| lines[i].spans[0].style.fg;
        assert_eq!(fg(0), Some(Color::Rgb(0xa6, 0xe3, 0xa1)));
        assert_eq!(fg(1), Some(Color::Rgb(0xf3, 0x8b, 0xa8)));
        assert_eq!(fg(2), Some(Color::Rgb(0x74, 0xc7, 0xec)));
    }
}
