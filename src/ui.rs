//! Rendering. Layout: tab bar / explorer+editor / status bar / nano-style
//! shortcut bar (plus a prompt line when an input overlay is open).
//!
//! Background discipline (spec): the editor area is never given a solid
//! background — no `Style::bg` on the editor block, paragraph, or lines —
//! deliberately leaving default-background cells unset so the terminal's
//! own transparency/blur shows through. Solid fills appear only in the
//! sidebar (Mantle), the status/shortcut bars (Mantle), and selection
//! spans (Surface0). Borders and gutters use Crust as a *foreground*.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthChar;

use crate::app::{App, Overlay, PaneFocus, SearchFocus, SearchScope};
use crate::editor::display_width_str;
use crate::lsp::{LspSeverity, position_to_offset};
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let theme = app.theme.clone();
    let area = frame.area();
    let input_open = matches!(app.overlay, Overlay::Input(_));
    let constraints: &[Constraint] = if input_open {
        &[
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ]
    } else {
        &[
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ]
    };
    let chunks = Layout::vertical(constraints).split(area);
    let (tab_area, main_area, status_area, shortcut_area) = if input_open {
        (chunks[0], chunks[1], chunks[3], chunks[4])
    } else {
        (chunks[0], chunks[1], chunks[2], chunks[3])
    };

    draw_tabbar(frame, tab_area, app, &theme);

    let show_sidebar = app.sidebar_visible && main_area.width >= 56;
    let editor_area = if show_sidebar {
        let parts = Layout::horizontal([Constraint::Length(28), Constraint::Min(0)])
            .split(main_area);
        draw_sidebar(frame, parts[0], app, &theme);
        parts[1]
    } else {
        main_area
    };
    draw_editor(frame, editor_area, app, &theme);
    draw_statusbar(frame, status_area, app, &theme);
    if input_open {
        draw_input_prompt(frame, chunks[2], app, &theme);
    }
    draw_shortcuts(frame, shortcut_area, app, &theme);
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
                app.last_tab_rects.push(Rect::new(x.min(right.saturating_sub(1)), area.y, 1, 1));
                app.last_tab_close_rects.push(None);
            }
            break;
        }
        let close_x = x + w.saturating_sub(2);
        app.last_tab_rects.push(Rect::new(x, area.y, w, 1));
        app.last_tab_close_rects.push(Some(Rect::new(close_x, area.y, 1, 1)));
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
        .map(|(n, d)| (n.name.clone(), n.path.to_string_lossy().into_owned(), n.is_dir, n.expanded, *d))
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
            if *expanded { "▾ " } else { "▸ " }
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
        } else if Some(path_str.as_str()) == active_path.as_deref().map(|p| p.to_str().unwrap_or("")) {
            style = style.bg(theme.inactive_selection_bg());
        }
        lines.push(Line::from(Span::styled(label, style)));
    }
    let border_color = if app.focus == PaneFocus::Explorer {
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
    let border_color = if app.focus == PaneFocus::Editor {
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
    // NOTE: no .style(bg) anywhere in the editor — transparent by design.
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let line_count = app.active_editor().buffer().line_count();
    let digits = format!("{line_count}").len() as u16;
    let gutter_w = (digits + 1).max(2);
    let parts = Layout::horizontal([Constraint::Length(gutter_w), Constraint::Min(0)])
        .split(inner);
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
        text_lines.push(slice_line(restyled, snap.scroll_col, text_area.width as usize));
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
                    out.push(Span::styled(std::mem::take(&mut cur_text), cur_style.unwrap()));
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
        spans.push(Span::styled(" ↶", Style::default().fg(theme.secondary_text())));
    }
    if editor.can_redo() {
        spans.push(Span::styled(" ↷", Style::default().fg(theme.comment_color())));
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
        Overlay::Input(_) => "Enter Confirm   ^G Cancel   Ctrl+U Clear",
        Overlay::None => match app.focus {
            PaneFocus::Editor => {
                "^S Save   ^Q Quit   ^P Open file   ^B Explorer   ^N New tab   \
                 ^F Find   ^R Replace   ^K Cut line   ^G Help   F6 Explorer focus"
            }
            PaneFocus::Explorer => {
                "↑↓ Move   Enter Open   → Expand   ← Collapse   n New file   \
                 N New folder   F2 Rename   Del Delete   r Refresh   F6 Editor"
            }
        },
    };
    let p = Paragraph::new(text)
        .style(Style::default().bg(theme.status_bg()).fg(theme.secondary_text()));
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
        Span::styled(prefix.clone(), Style::default().fg(theme.rosewater).add_modifier(Modifier::BOLD)),
        Span::styled(state.value.clone(), Style::default().fg(theme.text)),
    ];
    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .style(Style::default().bg(theme.status_bg())),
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
                SearchScope::Project => {
                    "Enter runs project search; results list opens".to_string()
                }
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
            matches,
            selected,
            ..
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
                        format!("{}:{}:{}  {}", rel, m.line_no + 1, m.col + 1, m.line_text.trim()),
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
                Line::from(Span::styled(prompt.clone(), Style::default().fg(theme.text))),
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
            let cursor = app.last_cursor_rect.unwrap_or(Rect::new(area.x, area.y, 1, 1));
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
            let cursor = app.last_cursor_rect.unwrap_or(Rect::new(area.x, area.y, 1, 1));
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

Mouse: click tabs/explorer/editor, Shift+click extends selection,
wheel scrolls. ^B toggles the explorer at any time.
";
