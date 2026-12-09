# mocha

A terminal IDE (TUI) for Linux: VS Code-style tabs, explorer sidebar, fuzzy
finder, search & replace, syntax highlighting, and rust-analyzer LSP — driven
with nano-style Ctrl-letter commands, explained by an always-visible shortcut
bar at the bottom of the screen. No AI features.

> Status: under construction, milestone by milestone. See `CHANGELOG.md`.

## Build and install

```sh
cargo build --release            # produces target/release/mocha
cargo install --path . --root ~/.local   # installs ~/.local/bin/mocha
# or, using the alias in .cargo/config.toml:
cargo install-local
```

No root or system-wide install is required. Make sure `~/.local/bin` is on
your `PATH`.

## Usage

```sh
mocha                     # open cwd as project, one untitled tab
mocha file.rs file2.md    # files open as tabs
mocha path/to/project     # directory becomes the project root (explorer)
```

Press `^G` in the app for the full shortcut list. (`^` means "hold Ctrl".)

## Configuration & state

- Settings: `$XDG_CONFIG_HOME/mocha/config.toml` (default `~/.config/mocha/`)
- State (autosave backups, LSP log): `$XDG_STATE_HOME/mocha/`
  (default `~/.local/state/mocha/`)

## Credits

Colour palette: [Catppuccin Mocha](https://github.com/catppuccin/catppuccin)
(MIT licensed), localised in `src/theme.rs` with config overrides.

Syntax highlighting uses tree-sitter grammars for Rust, Bash, and Markdown.
Note: the Bash grammar also serves POSIX shell files (`.sh`, `sh` shebangs);
it accepts Bash-isms there rather than enforcing POSIX mode — highlighting is
cosmetic only.
