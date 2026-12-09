# mocha

A terminal IDE (TUI) for Linux: VS Code-style tabs, explorer sidebar, fuzzy
file finder, search & replace (file and project), tree-sitter syntax
highlighting, and rust-analyzer LSP (diagnostics, hover, go-to-definition,
completion, rename) — driven with nano-style Ctrl-letter commands, with an
always-visible shortcut bar at the bottom of the screen. No AI features, no
chat panel, no telemetry.

## Build and install

```sh
cargo build --release                  # produces target/release/mocha
cargo install --path . --root ~/.local # installs ~/.local/bin/mocha
# or, using the alias in .cargo/config.toml:
cargo install-local
```

Cargo only — no AppImage/Flatpak/deb/rpm packaging, no root required.
Ensure `~/.local/bin` is on your `PATH`.

For LSP features install rust-analyzer, e.g.:

```sh
rustup component add rust-analyzer
```

(or point `lsp.server_path` in the config at any rust-analyzer binary.)
Without it, mocha still runs fully as an editor; the status bar notes
"no LSP".

## Usage

```sh
mocha                        # cwd as project, one untitled tab
mocha file.rs notes.md       # files open as tabs
mocha path/to/project        # directory becomes the project root
mocha dir file.rs            # directory is the root; files open as tabs
```

In the app, press `^G` for the full shortcut help. (`^` means "hold Ctrl";
the bottom bar always shows the shortcuts for the current context.)

Core keys:

| Keys | Action |
|---|---|
| `^S` / `^O` | Save (`^O` is nano's Write Out) |
| `^Q` | Quit — warns about unsaved tabs |
| `^P` | Fuzzy file finder (whole project) |
| `^B` / `F6` | Toggle explorer / switch focus editor↔explorer |
| `^N`, `Alt+1..9`, `Alt+,`/`.` | New tab, jump to tab, previous/next tab |
| `^F` / `^W` | Find in file |
| `^R` | Search & replace panel: `Tab` field, `Alt+T` file/project scope, `Alt+R` regex (`$1` captures), `Enter` next/replace-one, `Ctrl+Enter` replace all |
| `^K` | Cut selection or whole line (nano-style) |
| `^C` / `^X` / `^U` (`^V`) | Copy / cut / paste |
| `^Z` / `^Y` | Undo / redo |
| `^A` / `^E` | Line start / end (`Alt+A` selects all) |
| `Alt+H`, `Ctrl+]`, `Ctrl+Space`, `F2` | LSP hover, go-to-definition, completion, rename |
| Mouse | Click tabs/explorer/editor, Shift+click extends selection, wheel scrolls |

Explorer keys (after `F6`): arrows move, `Enter` opens or
expands/collapses, `n`/`N` new file/folder, `F2` rename, `Del` delete
(asks first), `r` refresh.

## Configuration

Settings: `$XDG_CONFIG_HOME/mocha/config.toml`
(default `~/.config/mocha/config.toml`). State — autosave backups and the
LSP stderr log: `$XDG_STATE_HOME/mocha/` (default `~/.local/state/mocha/`).

Example:

```toml
[theme]
mauve = "#cba6f7"        # any palette colour, "#"rrggbb

[lsp]
server_path = "rust-analyzer"   # absolute path or PATH lookup

[editor]
tab_width = 4
scroll_margin = 2
```

A missing config means defaults; a malformed one falls back to defaults
with a warning in the status bar. Autosave backups of unsaved tabs are
written to the state directory and recovered automatically on reopen
(the original files are never touched by backups).

## Notes & credits

- **Terminal**: mocha disables XON/XOFF (`IXON`) at startup so `Ctrl+S`
  reaches the app instead of freezing output, and restores the original
  termios on exit, including after a panic. The editor background is left
  transparent (terminal transparency/blur show through); solid colours are
  used only for the sidebar, status/shortcut bars, and selections.
- **Clipboard**: copy goes to the internal buffer plus OSC 52 and/or
  `wl-copy` (Wayland) / `xclip` (X11) when available; paste tries the
  system clipboard, then the internal buffer.
- **Syntax highlighting**: tree-sitter grammars for Rust, Bash, and
  Markdown, with queries shipped by the grammar crates and colours mapped
  through the theme. Note: the Bash grammar also serves POSIX shell
  (`.sh` files and `sh` shebangs); it accepts bashisms there rather than
  enforcing POSIX mode — highlighting is cosmetic only.
- **Theme**: the [Catppuccin Mocha](https://github.com/catppuccin/catppuccin)
  palette (MIT licensed — see their repository), localised in
  `src/theme.rs` as named constants with config overrides.
