# Changelog

One entry per milestone. Format follows Keep a Changelog loosely.

## Unreleased

### M0 — Scaffold
- `cargo init` (edition 2021), binary named `mocha`, git repo on `main`.
- Dependencies resolved: ratatui, crossterm, ropey, tree-sitter (+rust/bash/md),
  serde/serde_json, toml, libc, clap, unicode-width, regex.
- `.cargo/config.toml` alias `install-local` → `cargo install --path . --root ~/.local`.
- README skeleton with build/install, XDG paths, Catppuccin credit.

### M1 — Core editor
- `term.rs`: saves termios, clears `IXON`, restores on exit and via panic hook.
- `config.rs`: XDG config/state dirs, TOML loading with graceful fallback.
- `theme.rs`: Catppuccin Mocha constants, role mapping, hex overrides,
  tree-sitter capture mapping (unit-tested).
- `buffer.rs` (ropey), `history.rs` (coalescing undo/redo), `editor.rs`
  (cursor/selection/word movement, wide-char display-column math).
- PTY-verified: Ctrl+S saves without freezing output, Ctrl+Q warns when dirty.

### M2 — Editing completeness
- `clipboard.rs`: internal buffer + OSC 52 + detached `wl-copy`/`xclip`.
- `backup.rs`: autosave backups mirrored into the state dir; recovery on
  reopen when a backup is newer than and differs from the file on disk.
- `finder.rs`: subsequence fuzzy scorer (boundary/consecutive bonuses).
- `filetree.rs`: dirs-first tree skipping `.git`/`target`/`node_modules`.
- `search.rs`: plain + regex find, replace-all as one undo group (collapsed
  spanning edit so multibyte text and undo stay correct), project search
  skipping binary files, on-disk replace with prior backup.

### M3 — Tabs + explorer
- Multi-tab `App` (open/activate/close with dirty confirmation,
  `Alt+1..9`, `Alt+,`/`.`, mouse tab bar with close buttons).
- Explorer sidebar with focus switching (`F6`), new file/folder, rename
  (re-points open tabs), delete-with-confirm, refresh.
- Nano-style bottom prompt line for Save As / new / rename inputs.

### M4 — Syntax highlighting
- tree-sitter Rust/Bash/Markdown via the grammar crates' own queries;
  capture→theme mapping; shebang detection for shell scripts;
  viewport-only lines with tabs expanded; Plain fallback on errors.
- Documented: bash grammar serves POSIX `.sh`/`sh` shebangs (accepts
  bashisms; cosmetic only).

### M5 — Search & replace wiring
- `^F`/`^W` find, `^R` replace panel (`Tab` field, `Alt+T` scope,
  `Alt+R` regex, `Enter` next/replace-one, `Ctrl+Enter` replace-all),
  project results list with jump-to-match, project replace-all.

### M6 — LSP-1: diagnostics
- `lsp.rs`: rust-analyzer child over stdio, threaded reader/writer,
  Content-Length framing, UTF-16 ↔ char-offset conversion.
- `initialize`/`initialized`, `didOpen`/`didChange` (300 ms debounce,
  full-text)/`didSave`/`didClose`; diagnostics in the status bar, gutter
  markers, and underlined spans. Spawn failure or server exit degrades to
  a status note; stderr goes to the state-dir log. Server path configurable.

### M7 — LSP-2: hover + go-to-definition
- `Alt+H` hover popup near the cursor; `Ctrl+]` definition jump
  (cross-file, selects the target range).

### M8 — LSP-3: completion + rename
- `Ctrl+Space` completion popup (arrows/Enter/Esc, applied as one edit);
  `F2` rename producing a `WorkspaceEdit` applied through editor history
  for open files and backup-then-write for files on disk.

### M9 — Hardening & release
- Full README (build/install, keys, config, LSP setup, Catppuccin MIT
  credit, bash/POSIX note), this changelog, `cargo install` smoke tests.
- Verified with PTY smoke tests: typing/save/quit flows, autosave recovery
  after `kill -9`, finder/help/explorer overlays, and a fake-LSP protocol
  run covering initialize → diagnostics → hover → completion → rename →
  shutdown. `cargo clippy --all-targets -- -D warnings` and `cargo test`
  clean at every milestone gate.
