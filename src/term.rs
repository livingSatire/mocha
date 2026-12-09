//! Terminal setup/teardown: disables XON/XOFF flow control (IXON);
//! Ctrl+S and Ctrl+Q arrive as key events without pausing output.
//! The original termios settings are restored on exit and on panic.

use std::io::{self, Write};
use std::sync::Mutex;

use crossterm::terminal::{disable_raw_mode, LeaveAlternateScreen};
use crossterm::ExecutableCommand;

static ORIGINAL: Mutex<Option<libc::termios>> = Mutex::new(None);

/// RAII guard: holds the original termios settings and restores them on drop.
pub struct TerminalGuard {
    restored: bool,
}

impl TerminalGuard {
    pub fn new() -> io::Result<Self> {
        unsafe {
            if libc::isatty(libc::STDIN_FILENO) == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "stdin is not a terminal; mocha needs an interactive TTY",
                ));
            }
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut orig) != 0 {
                return Err(io::Error::last_os_error());
            }
            if let Ok(mut slot) = ORIGINAL.lock() {
                *slot = Some(orig);
            }
            let mut raw = orig;
            raw.c_iflag &= !libc::IXON; // Ctrl+S / Ctrl+Q now reach the app
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { restored: false })
    }

    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        restore_termios();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn restore_termios() {
    let orig = match ORIGINAL.lock() {
        Ok(slot) => *slot,
        Err(poisoned) => *poisoned.into_inner(),
    };
    if let Some(orig) = orig {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &orig);
        }
    }
}

/// Restore termios + crossterm terminal state. Used on normal exit and from
/// the panic hook. Idempotent and best-effort.
pub fn restore_terminal() {
    restore_termios();
    let _ = disable_raw_mode();
    let mut out = io::stdout();
    let _ = out.execute(LeaveAlternateScreen);
    let _ = out.execute(crossterm::event::DisableMouseCapture);
    let _ = out.flush();
}

/// Install a panic hook that restores the terminal before printing the panic.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev(info);
    }));
}
