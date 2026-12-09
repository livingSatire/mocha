//! XDG-based configuration loading.
//!
//! Settings live in `$XDG_CONFIG_HOME/mocha/config.toml`
//! (default `~/.config/mocha/config.toml`); state in
//! `$XDG_STATE_HOME/mocha/` (default `~/.local/state/mocha/`).
//! Loading never fails the editor: a missing file means defaults, a
//! malformed file means defaults plus a warning string for the status bar.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct LspConfig {
    #[serde(default = "default_lsp_server")]
    pub server_path: String,
}

fn default_lsp_server() -> String {
    "rust-analyzer".to_string()
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            server_path: default_lsp_server(),
        }
    }
}

fn default_tab_width() -> usize {
    4
}
fn default_scroll_margin() -> usize {
    2
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditorConfig {
    #[serde(default = "default_tab_width")]
    pub tab_width: usize,
    #[serde(default = "default_scroll_margin")]
    pub scroll_margin: usize,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            tab_width: default_tab_width(),
            scroll_margin: default_scroll_margin(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub theme: HashMap<String, String>,
    #[serde(default)]
    pub lsp: LspConfig,
    #[serde(default)]
    pub editor: EditorConfig,
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Pure core of the XDG lookup: unset/empty/relative values fall back
/// (the XDG spec says relative values must be ignored).
fn env_dir_from(value: Option<&OsString>, fallback: PathBuf) -> PathBuf {
    match value {
        None => fallback,
        Some(v) if v.is_empty() => fallback,
        Some(v) => {
            let p = PathBuf::from(v);
            if p.is_relative() {
                fallback
            } else {
                p
            }
        }
    }
}

fn env_dir(var: &str, fallback: PathBuf) -> PathBuf {
    env_dir_from(std::env::var_os(var).as_ref(), fallback)
}

pub fn xdg_config_home() -> PathBuf {
    env_dir("XDG_CONFIG_HOME", home_dir().join(".config"))
}

pub fn xdg_state_home() -> PathBuf {
    env_dir("XDG_STATE_HOME", home_dir().join(".local").join("state"))
}

pub fn config_dir() -> PathBuf {
    xdg_config_home().join("mocha")
}

pub fn state_dir() -> PathBuf {
    xdg_state_home().join("mocha")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn lsp_log_path() -> PathBuf {
    state_dir().join("lsp-stderr.log")
}

/// Load user config; never fatal. Returns (config, Option<warning>).
pub fn load() -> (Config, Option<String>) {
    match load_from(&config_file()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("config: {e}"))),
    }
}

pub fn load_from(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    toml::from_str(&text).map_err(|e| format!(
        "could not parse {} ({e}); using defaults",
        path.display()
    ))
}

/// Create `$XDG_STATE_HOME/mocha/` and its `backups/` subdirectory.
pub fn ensure_state_dirs() -> io::Result<PathBuf> {
    let dir = state_dir();
    std::fs::create_dir_all(dir.join("backups"))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_fallbacks() {
        let fb = PathBuf::from("/home/u/.config");
        assert_eq!(env_dir_from(None, fb.clone()), fb);
        assert_eq!(env_dir_from(Some(&OsString::from("")), fb.clone()), fb);
        // relative XDG values are ignored per spec
        assert_eq!(
            env_dir_from(Some(&OsString::from("relative/path")), fb.clone()),
            fb
        );
        assert_eq!(
            env_dir_from(Some(&OsString::from("/abs/path")), fb.clone()),
            PathBuf::from("/abs/path")
        );
    }

    #[test]
    fn missing_file_is_defaults() {
        let p = std::env::temp_dir().join("mocha-test-definitely-missing.toml");
        let _ = std::fs::remove_file(&p);
        let c = load_from(&p).unwrap();
        assert_eq!(c.lsp.server_path, "rust-analyzer");
        assert_eq!(c.editor.tab_width, 4);
    }

    #[test]
    fn valid_file_parses() {
        let p = std::env::temp_dir().join(format!(
            "mocha-test-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &p,
            "[theme]\nmauve = \"#ff0000\"\n[lsp]\nserver_path = \"/opt/ra\"\n[editor]\ntab_width = 8\n",
        )
        .unwrap();
        let c = load_from(&p).unwrap();
        assert_eq!(c.theme.get("mauve").map(String::as_str), Some("#ff0000"));
        assert_eq!(c.lsp.server_path, "/opt/ra");
        assert_eq!(c.editor.tab_width, 8);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn malformed_file_errors() {
        let p =
            std::env::temp_dir().join(format!("mocha-test-bad-{}.toml", std::process::id()));
        std::fs::write(&p, "this is = = not toml").unwrap();
        assert!(load_from(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }
}
