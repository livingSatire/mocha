//! Integrated terminal: a real PTY (`portable-pty`) running `$SHELL`,
//! with `vt100` emulating the screen. A reader thread pumps output bytes
//! over mpsc; the app's tick drains them into the parser. Input is raw
//! bytes translated from crossterm key events (`key_to_bytes`).

use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::thread;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use vt100::{Color as VtColor, Parser};

pub fn default_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string())
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).unwrap_or(NonZeroU16::MIN)
}

pub struct TerminalPanel {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    parser: Parser,
    events: Receiver<Vec<u8>>,
    pub cols: u16,
    pub rows: u16,
    pub shell_name: String,
    pub exited: Option<String>,
    reader_done: bool,
}

impl TerminalPanel {
    pub fn spawn(shell: &str, cwd: &Path, cols: u16, rows: u16) -> Result<Self, String> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let system = portable_pty::native_pty_system();
        let pair = system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("openpty failed: {e}"))?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("clone pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("take pty writer: {e}"))?;
        let mut cmd = CommandBuilder::new(shell);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("failed to start shell {shell}: {e}"))?;
        drop(pair.slave);

        let (tx, rx) = channel::<Vec<u8>>();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        let shell_name = Path::new(shell)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| shell.to_string());
        Ok(Self {
            master: pair.master,
            writer,
            child,
            parser: Parser::new(nz(rows), nz(cols), 1000),
            events: rx,
            cols,
            rows,
            shell_name,
            exited: None,
            reader_done: false,
        })
    }

    pub fn poll(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(bytes) => self.parser.process(&bytes),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.reader_done = true;
                    break;
                }
            }
        }
        if self.exited.is_none() {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exited = Some(if status.success() {
                    "shell exited cleanly".to_string()
                } else if let Some(sig) = status.signal() {
                    format!("shell terminated by {sig}")
                } else {
                    format!("shell exited with code {}", status.exit_code())
                });
            } else if self.reader_done {
                self.exited = Some("shell output closed".to_string());
            }
        }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.exited.is_some() {
            return Ok(());
        }
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        self.parser.set_size(nz(rows), nz(cols));
    }

    /// Scroll the view into scrollback (rows from top; 0 = live).
    pub fn set_scrollback(&mut self, rows: usize) {
        self.parser.screen_mut().set_scrollback(rows);
    }

    pub fn scrollback(&self) -> usize {
        self.parser.screen().scrollback()
    }

    pub fn scrollback_len(&self) -> usize {
        self.parser.screen().scrollback_len()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        if self.exited.is_none() {
            self.exited = Some("shell killed".to_string());
        }
    }

    pub fn is_exited(&self) -> bool {
        self.exited.is_some()
    }

    /// (col, row) of the terminal cursor within the grid.
    pub fn cursor_position(&self) -> (u16, u16) {
        let (row, col) = self.parser.screen().cursor_position();
        (col, row)
    }

    /// Render the current grid as ratatui lines (one per row).
    pub fn screen_lines(&self) -> Vec<Line<'static>> {
        let screen = self.parser.screen();
        let mut out = Vec::with_capacity(self.rows as usize);
        for row in 0..self.rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut cur_style: Option<Style> = None;
            let mut cur_text = String::new();
            let mut col = 0u16;
            while col < self.cols {
                let Some(cell) = screen.cell(row, col) else {
                    col += 1;
                    continue;
                };
                if cell.is_wide_continuation() {
                    col += 1;
                    continue;
                }
                let style = cell_style(cell);
                if cur_style != Some(style) {
                    if !cur_text.is_empty() {
                        spans.push(Span::styled(
                            std::mem::take(&mut cur_text),
                            cur_style.unwrap(),
                        ));
                    }
                    cur_style = Some(style);
                }
                if cell.has_contents() {
                    cur_text.push_str(cell.contents());
                } else {
                    cur_text.push(' ');
                }
                col += if cell.is_wide() { 2 } else { 1 };
            }
            if !cur_text.is_empty() {
                spans.push(Span::styled(cur_text, cur_style.unwrap_or_default()));
            }
            out.push(Line::from(spans));
        }
        out
    }
}

fn vt_color(c: VtColor) -> Color {
    match c {
        VtColor::Default => Color::Reset,
        VtColor::Idx(i) => Color::Indexed(i),
        VtColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn cell_style(cell: &vt100::Cell) -> Style {
    let mut style = Style::default()
        .fg(vt_color(cell.fgcolor()))
        .bg(vt_color(cell.bgcolor()));
    if cell.bold() {
        style = style.add_modifier(Modifier::BOLD);
    }
    if cell.dim() {
        style = style.add_modifier(Modifier::DIM);
    }
    if cell.italic() {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if cell.underline() {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if cell.inverse() {
        style = style.add_modifier(Modifier::REVERSED);
    }
    style
}

/// Translate a crossterm key event into the byte sequence a terminal
/// would send to the shell. Returns None for keys with no terminal
/// meaning (F-keys handled by the app, media keys, …).
pub fn key_to_bytes(key: &KeyEvent) -> Option<Vec<u8>> {
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char(c) => {
            if ctrl {
                let lc = c.to_ascii_lowercase();
                match lc {
                    'a'..='z' => Some(vec![(lc as u8) - b'a' + 1]),
                    ' ' => Some(vec![0]),
                    '@' => Some(vec![0]),
                    '[' => Some(vec![27]),
                    '\\' => Some(vec![28]),
                    ']' => Some(vec![29]),
                    '^' => Some(vec![30]),
                    '_' => Some(vec![31]),
                    '`' => Some(vec![b'`']),
                    _ => None,
                }
            } else if alt {
                let mut v = vec![27];
                v.extend_from_slice(c.encode_utf8(&mut [0u8; 4]).as_bytes());
                Some(v)
            } else if !c.is_control() {
                let mut buf = [0u8; 4];
                Some(c.encode_utf8(&mut buf).as_bytes().to_vec())
            } else {
                None
            }
        }
        KeyCode::Enter => Some(vec![b'\r']),
        KeyCode::Tab => Some(vec![b'\t']),
        KeyCode::Backspace => Some(vec![0x7f]),
        KeyCode::Esc => Some(vec![27]),
        KeyCode::Null => Some(vec![0]),
        KeyCode::Left => Some(csi_letter(b'D', mods)),
        KeyCode::Right => Some(csi_letter(b'C', mods)),
        KeyCode::Up => Some(csi_letter(b'A', mods)),
        KeyCode::Down => Some(csi_letter(b'B', mods)),
        KeyCode::Home => Some(csi_letter(b'H', mods)),
        KeyCode::End => Some(csi_letter(b'F', mods)),
        KeyCode::PageUp => Some(csi_tilde(5, mods)),
        KeyCode::PageDown => Some(csi_tilde(6, mods)),
        KeyCode::Delete => Some(csi_tilde(3, mods)),
        KeyCode::Insert => Some(csi_tilde(2, mods)),
        KeyCode::F(n) => f_key(n, mods),
        _ => None,
    }
}

fn modifier_param(mods: KeyModifiers) -> u32 {
    let mut v = 1u32;
    if mods.contains(KeyModifiers::SHIFT) {
        v += 1;
    }
    if mods.contains(KeyModifiers::ALT) {
        v += 2;
    }
    if mods.contains(KeyModifiers::CONTROL) {
        v += 4;
    }
    v
}

fn csi_letter(final_byte: u8, mods: KeyModifiers) -> Vec<u8> {
    let mp = modifier_param(mods);
    if mp == 1 {
        vec![27, b'[', final_byte]
    } else {
        format!("\x1b[1;{mp}{}", final_byte as char).into_bytes()
    }
}

fn csi_tilde(code: u32, mods: KeyModifiers) -> Vec<u8> {
    let mp = modifier_param(mods);
    if mp == 1 {
        format!("\x1b[{code}~").into_bytes()
    } else {
        format!("\x1b[{code};{mp}~").into_bytes()
    }
}

fn f_key(n: u8, mods: KeyModifiers) -> Option<Vec<u8>> {
    let mp = modifier_param(mods);
    let plain = match n {
        1 => "\x1bOP".to_string(),
        2 => "\x1bOQ".to_string(),
        3 => "\x1bOR".to_string(),
        4 => "\x1bOS".to_string(),
        5 => "\x1b[15~".to_string(),
        6 => "\x1b[17~".to_string(),
        7 => "\x1b[18~".to_string(),
        8 => "\x1b[19~".to_string(),
        9 => "\x1b[20~".to_string(),
        10 => "\x1b[21~".to_string(),
        11 => "\x1b[23~".to_string(),
        12 => "\x1b[24~".to_string(),
        _ => return None,
    };
    if mp == 1 {
        Some(plain.into_bytes())
    } else {
        let letter = match n {
            1 => Some('P'),
            2 => Some('Q'),
            3 => Some('R'),
            4 => Some('S'),
            _ => None,
        };
        let code = match n {
            5 => 15,
            6 => 17,
            7 => 18,
            8 => 19,
            9 => 20,
            10 => 21,
            11 => 23,
            12 => 24,
            _ => 0,
        };
        Some(
            match letter {
                Some(l) => format!("\x1b[1;{mp}{l}"),
                None => format!("\x1b[{code};{mp}~"),
            }
            .into_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEventKind, KeyEventState};

    fn term_text(t: &TerminalPanel) -> String {
        t.screen_lines()
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn plain_and_control_chars() {
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(vec![b'a'])
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(vec![3])
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            Some(vec![16])
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Enter, KeyModifiers::NONE)),
            Some(vec![b'\r'])
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Backspace, KeyModifiers::NONE)),
            Some(vec![0x7f])
        );
    }

    #[test]
    fn arrows_and_alt() {
        assert_eq!(
            key_to_bytes(&key(KeyCode::Up, KeyModifiers::NONE)),
            Some(vec![27, b'[', b'A'])
        );
        // fix direction letters: Left is 'D'
        assert_eq!(
            key_to_bytes(&key(KeyCode::Left, KeyModifiers::NONE)),
            Some(vec![27, b'[', b'D'])
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('b'), KeyModifiers::ALT)),
            Some(vec![27, b'b'])
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Delete, KeyModifiers::NONE)),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::F(5), KeyModifiers::NONE)),
            Some(b"\x1b[15~".to_vec())
        );
    }

    #[test]
    fn spawn_shell_echoes() {
        // /bin/sh (not $SHELL): deterministic startup, no rc-file noise.
        let dir = std::env::temp_dir();
        let shell = "/bin/sh";
        let mut term = match TerminalPanel::spawn(shell, &dir, 80, 24) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("spawn unavailable: {e}");
                return;
            }
        };
        term.write_bytes(b"echo hi-$((6*7))\n").unwrap();
        let mut found = false;
        for _ in 0..200 {
            term.poll();
            if term_text(&term).contains("hi-42") {
                found = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            found,
            "terminal output missing; screen: {:?}",
            term_text(&term)
        );
        term.kill();
    }

    #[test]
    fn resize_keeps_working() {
        let dir = std::env::temp_dir();
        let mut term = match TerminalPanel::spawn("/bin/sh", &dir, 80, 24) {
            Ok(t) => t,
            Err(_) => return,
        };
        term.resize(40, 10);
        assert_eq!((term.cols, term.rows), (40, 10));
        term.write_bytes(b"echo resized-ok\n").unwrap();
        let mut found = false;
        for _ in 0..200 {
            term.poll();
            if term_text(&term).contains("resized-ok") {
                found = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(found);
        term.kill();
    }
}
