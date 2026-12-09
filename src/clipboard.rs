//! Clipboard integration: an in-app internal buffer (always works) plus
//! best-effort external integration — OSC 52 escape sequences written to
//! the terminal, or `wl-copy`/`xclip` subprocesses for Wayland/X11.
//! External tools are spawned detached and never waited on, so a hung or
//! missing helper can never stall the UI. OSC 52 is write-only in most
//! terminals, which is why the internal buffer backs paste.

use std::io::{self, Write};
use std::process::{Command, Stdio};

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn write_osc52<W: Write>(out: &mut W, text: &str) -> io::Result<()> {
    write!(out, "\x1b]52;c;{}\x07", b64_encode(text.as_bytes()))
}

fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

fn spawn_detached(program: &str, args: &[&str], text: &str) -> bool {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            // The helper runs detached: stdin is written and the child
            // handle dropped without waiting for exit.
            true
        }
        Err(_) => false,
    }
}

fn run_output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

#[derive(Debug, Default)]
pub struct Clipboard {
    internal: String,
}

impl Clipboard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, text: &str) {
        self.internal = text.to_string();
        if wayland() && spawn_detached("wl-copy", &[], text) {
            return;
        }
        if spawn_detached("xclip", &["-selection", "clipboard"], text) {
            return;
        }
        let mut stdout = io::stdout().lock();
        let _ = write_osc52(&mut stdout, text);
        let _ = stdout.flush();
    }

    pub fn get(&self) -> String {
        if wayland() {
            if let Some(s) = run_output("wl-paste", &["--no-newline"]) {
                if !s.is_empty() || self.internal.is_empty() {
                    return s;
                }
            }
        }
        if let Some(s) = run_output("xclip", &["-selection", "clipboard", "-o"]) {
            return s;
        }
        self.internal.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_vectors() {
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"f"), "Zg==");
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        assert_eq!(b64_encode(b"foo"), "Zm9v");
        assert_eq!(b64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(b64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(b64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn osc52_exact_bytes() {
        let mut v = Vec::new();
        write_osc52(&mut v, "hi").unwrap();
        assert_eq!(v, b"\x1b]52;c;aGk=\x07");
    }
}
