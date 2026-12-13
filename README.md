# mocha
### NOTE: This editor was made to test AI models, you can use it, but it is entirely vibe-coded. 
**A terminal IDE for Linux that feels like VS Code but types like nano.**

Tabs, an explorer, a fuzzy file finder, project-wide search & replace, tree-sitter highlighting, Rust LSP, Git, and a real terminal, all inside your terminal. Shortcuts are plain `Ctrl`-letter chords, and the bar at the bottom always shows the ones that apply right now, so there is nothing to memorize up front.

<!-- Add a screenshot or asciinema GIF here: it is the single best thing you can do for this README. -->

## Highlights

- **Familiar editing**: tabs, undo/redo, mouse selection, word-wise movement, and crash recovery from autosave backups.
- **Fast navigation**: fuzzy finder (`^P`), explorer sidebar (`^B`), go-to-line (`Alt+L`), and a command palette (`Alt+P`) that lists every action with its shortcut.
- **Search & replace**: in the file or the whole project, with optional regex and `$1` captures.
- **Rust LSP**: diagnostics, hover, go-to-definition, completion, and project-wide rename via rust-analyzer.
- **Built-in panels**: Git, an integrated terminal (a real PTY running `$SHELL`), Problems, and TODO/FIXME markers.
- **Catppuccin Mocha** theme with per-colour overrides. The editor background stays transparent, so terminal blur and opacity show through.

## Install

You need a Linux terminal with mouse support and true-colour output, plus a stable Rust toolchain to build.

```sh
cargo build --release                  # produces target/release/mocha
cargo install --path . --root ~/.local # installs ~/.local/bin/mocha
mocha --version                        # verify
```

Make sure `~/.local/bin` is on your `PATH`. To update, rebuild and reinstall with the same commands. To uninstall, delete `~/.local/bin/mocha`.

### Optional tools

| Tool | Enables |
|---|---|
| `rust-analyzer` | Diagnostics, hover, go-to-definition, completion, rename |
| `git` | The Git panel |
| `wl-copy` (Wayland) or `xclip` (X11) | System clipboard, in addition to OSC 52 |

Install rust-analyzer with `rustup component add rust-analyzer`, or point `lsp.server_path` in the [config](#configuration) at any binary. Without it, mocha still works as a full editor and the status bar shows "no LSP".

## Usage

```sh
mocha                        # current directory as project, one untitled tab
mocha file.rs notes.md       # open files as tabs
mocha path/to/project        # directory becomes the project root
mocha dir file.rs            # directory is the root; files open as tabs
mocha --help                 # all command-line options
```

The project root is the first directory argument. If you pass only files, it is the first file's parent directory; with no arguments, it is the current directory.

Press `^G` or `F1` inside mocha for the full shortcut list (`^` means hold Ctrl).

## The ten shortcuts to learn first

| Keys | Action |
|---|---|
| `^S` | Save |
| `^Q` | Quit (asks if anything is unsaved) |
| `^P` | Fuzzy-find a file |
| `^F` | Find in file |
| `^R` | Search & replace |
| `^B` | Toggle the explorer |
| `^N` / `Alt+W` | New tab / close tab |
| `Alt+P` | Command palette |
| `Alt+T` | Open the terminal |
| `^G` | Full shortcut help |

## Keybindings

### Editor

| Keys | Action |
|---|---|
| `^S` / `^O` | Save (`^O` is nano's Write Out); untitled tabs prompt for a name |
| `Alt+S` | Save all named tabs |
| `^Q` | Quit |
| `^N` | New tab |
| `Alt+W` | Close tab |
| `Alt+1` … `Alt+9` | Jump to tab 1–9 |
| `Alt+,` / `Alt+.` | Previous / next tab |
| `^C` / `^X` / `^U` (or `^V`) | Copy / cut / paste |
| `^K` | Cut the selection, or the whole line if nothing is selected |
| `^Z` / `^Y` | Undo / redo |
| `^A` / `^E` | Start / end of line |
| `Alt+A` | Select all |
| `Ctrl+←` / `Ctrl+→` | Move by word |
| `Shift` + arrows | Extend selection |
| `Alt+L` | Go to line (`line` or `line:col`) |
| `Alt+P` | Command palette |
| `^G` / `F1` | Shortcut help |

**Mouse:** click tabs (or their `×`), the explorer, and the panels. Drag to select, double-click to select a word, and use the wheel to scroll each pane.

### Files and the explorer

| Keys | Action |
|---|---|
| `^P` | Fuzzy file finder (recent files first) |
| `^B` | Show / hide the explorer |
| `F6` | Switch focus between editor and explorer |

With the explorer focused:

| Keys | Action |
|---|---|
| `↑` / `↓` | Move |
| `Enter` | Open file, or expand / collapse folder |
| `→` / `←` | Expand / collapse folder |
| `n` / `N` | New file / new folder |
| `F2` | Rename |
| `Del` | Delete (asks first) |
| `r` | Refresh |

The explorer skips `.git`, `target`, and `node_modules`.

### Search & replace

`^F` (or `^W`) searches the current file. `^R` opens the search & replace panel:

| Keys | Action |
|---|---|
| `Tab` | Switch between the Query and Replace fields |
| `Enter` | Query field: next match. Replace field: replace the current match |
| `Ctrl+Enter` | Replace all (a single undo step) |
| `F3` | Next match |
| `Alt+R` | Toggle regex (`$1`, `$2`, … refer to capture groups) |
| `Alt+T` | Toggle file / project scope (inside this panel) |

Project-wide results open in a list, and `Enter` jumps to the selected match. Project replace-all writes to disk after taking a backup in the state directory.

### Rust LSP

| Keys | Action |
|---|---|
| `Alt+H` | Hover |
| `Ctrl+]` | Go to definition |
| `Ctrl+Space` | Completion |
| `F2` | Rename symbol (in the editor; in the explorer, `F2` renames files) |

### Bottom panels

| Keys | Action |
|---|---|
| `Alt+G` | Git |
| `Alt+T` | Terminal |
| `Alt+O` | Problems (LSP diagnostics) |
| `Alt+Y` | TODO |
| ``Alt+` `` | Show / hide the bottom panel |
| `F8` | Cycle focus: editor → explorer → git → terminal → problems → TODO |
| `Esc` | Return focus to the editor |

## Panels in detail

### Git

The header and status bar show the branch and ahead/behind counts. Files are grouped into **Staged**, **Changes**, and **Untracked**. Mocha shells out to the `git` CLI, so your git config, hooks, and credential helpers all apply. The panel refreshes automatically while visible and after every action.

| Keys | Action |
|---|---|
| `↑` / `↓` | Move |
| `Enter` | Open the file in a tab |
| `Space` / `s` | Stage |
| `u` | Unstage |
| `a` | Stage all |
| `d` | Diff |
| `c` | Commit (message prompt at the bottom; hooks run) |
| `x` | Discard changes (asks first; deletes untracked files) |
| `l` | Log (`Enter` on a commit shows its diff) |
| `b` | Check out a branch |
| `r` | Refresh |

There is no push or pull button; use the integrated terminal for those.

### Terminal

Runs `$SHELL` (falling back to `/bin/sh`) in the project root with `TERM=xterm-256color` and your environment inherited. While it is focused, every key goes to the shell: `Ctrl+C` interrupts, readline `Alt` combos work, and full-screen programs run inside the panel.

- Hiding the panel leaves the shell running.
- If the shell exits, press `Enter` or `r` to restart it.
- Mouse clicks focus panes, but mouse reporting is not forwarded to programs inside the terminal.

### Problems and TODO

`Alt+O` lists every rust-analyzer diagnostic, sorted by path and position. `Alt+Y` scans the project for `TODO`, `FIXME`, `HACK`, and `XXX` markers; press `r` to rescan. In both, `Enter` jumps to the location.

## Configuration

Mocha reads `$XDG_CONFIG_HOME/mocha/config.toml` (default `~/.config/mocha/config.toml`). A missing file means defaults; a malformed one also falls back to defaults and shows a warning in the status bar.

```toml
[editor]
tab_width     = 4
scroll_margin = 2

[lsp]
server_path = "rust-analyzer"   # absolute path or PATH lookup

[theme]
# Catppuccin Mocha defaults. Override any colour with "#rrggbb".
base      = "#1e1e2e"
mantle    = "#181825"
crust     = "#11111b"
surface0  = "#313244"
surface1  = "#45475a"
overlay0  = "#6c7086"
text      = "#cdd6f4"
subtext0  = "#a6adc8"
mauve     = "#cba6f7"
blue      = "#89b4fa"
yellow    = "#f9e2af"
green     = "#a6e3a1"
peach     = "#fab387"
sky       = "#89dceb"
teal      = "#94e2d5"
red       = "#f38ba8"
sapphire  = "#74c7ec"
rosewater = "#f5e0dc"
```

### Where mocha keeps its state

State lives in `$XDG_STATE_HOME/mocha/` (default `~/.local/state/mocha/`):

- `backups/`: autosave copies of unsaved tabs. They are restored automatically on reopen when newer than, and different from, the file on disk. Backups never modify your original files.
- `lsp-stderr.log`: rust-analyzer output and errors.
- The recent-files list used by the fuzzy finder.

## Syntax highlighting

Tree-sitter grammars cover:

| Language | Files |
|---|---|
| Rust | `.rs` |
| Bash | `.bash`, `.zsh`, and scripts detected by extension or shebang (`sh`, `bash`, `zsh`, `dash`, `ash`, `ksh`) |
| Markdown | `.md`, `.markdown` |

The Bash grammar also highlights POSIX `.sh` files; highlighting is cosmetic and accepts bash syntax there. Everything else gets plain highlighting. Colours follow your theme overrides.

## Troubleshooting

**LSP features do nothing.** Check the status bar for whether rust-analyzer is running. Install it or set `lsp.server_path`, then look in `lsp-stderr.log` for errors.

**The Git panel says "Not a git repository".** The panel uses git discovery from the project root. Run `git init` in the integrated terminal (`Alt+T`).

**Copy/paste doesn't reach other apps.** Copy uses an internal buffer plus OSC 52, which some terminals block. Install `wl-copy` (Wayland) or `xclip` (X11) to cover that case. Paste reads the system clipboard first, then the internal buffer.

**`Ctrl+S` freezes the terminal.** Mocha disables XON/XOFF flow control (`IXON`) at startup and restores your settings on exit. If it still freezes, your terminal is applying flow control outside the app.

## Development

```sh
cargo build --release                       # build
cargo test                                  # unit tests
cargo clippy --all-targets -- -D warnings   # lint
cargo fmt                                   # format
```

See [CHANGELOG.md](CHANGELOG.md) for the feature history.

## License

MIT; see `Cargo.toml`. The colour palette is [Catppuccin Mocha](https://github.com/catppuccin/catppuccin) (MIT), localised in `src/theme.rs` as named constants with config overrides.
