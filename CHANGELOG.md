# Changelog

One entry per milestone. Format follows Keep a Changelog loosely.

## Unreleased

### M0 — Scaffold
- `cargo init` (edition 2021), binary named `mocha`, git repo on `main`.
- Dependencies resolved: ratatui, crossterm, ropey, tree-sitter (+rust/bash/md),
  serde/serde_json, toml, libc, clap, unicode-width, regex.
- `.cargo/config.toml` alias `install-local` → `cargo install --path . --root ~/.local`.
- README skeleton with build/install, XDG paths, Catppuccin credit.
