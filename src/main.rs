//! mocha — a terminal IDE for Linux.
//!
//! VS Code-style tabs/explorer/finder/LSP, driven nano-style: Ctrl-letter
//! commands with an always-visible shortcut bar at the bottom of the
//! screen (`^G` opens the full help). Built milestone by milestone; see
//! CHANGELOG.md.

mod app;
mod backup;
mod buffer;
mod clipboard;
mod config;
mod editor;
mod filetree;
mod finder;
mod git;
mod highlight;
mod history;
mod lsp;
mod search;
mod term;
mod terminal;
mod theme;
mod ui;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;
use crossterm::event::{self, Event};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

/// mocha — terminal IDE (tabs, explorer, fuzzy finder, search & replace,
/// tree-sitter highlighting, rust-analyzer LSP). No AI.
#[derive(Debug, Parser)]
#[command(name = "mocha", version, about = "mocha — a terminal IDE for Linux")]
struct Cli {
    /// Files to open as tabs, and/or a directory to open as the project
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mocha: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> io::Result<()> {
    let (config, warning) = config::load();
    let theme = theme::Theme::from_overrides(&config.theme);
    if let Err(e) = config::ensure_state_dirs() {
        eprintln!("mocha: warning: cannot create state dir: {e}");
    }

    term::install_panic_hook();
    let _guard = term::TerminalGuard::new()?; // IXON off, original saved

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    stdout.execute(EnterAlternateScreen)?;
    stdout.execute(crossterm::event::EnableMouseCapture)?;
    stdout.flush()?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = app::App::new(cli.paths, config, theme, warning);
    let result = event_loop(&mut terminal, &mut app);

    app.shutdown_lsp();
    app.shutdown_terminal();
    let _ = terminal.show_cursor();
    term::restore_terminal();
    let _ = disable_raw_mode();
    let _ = io::stdout().execute(LeaveAlternateScreen);
    result
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut app::App,
) -> io::Result<()> {
    loop {
        terminal.draw(|frame| ui::draw(frame, app))?;
        if app.should_quit {
            break;
        }
        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) => app.on_key(key),
                Event::Mouse(mouse) => app.on_mouse(mouse),
                Event::Paste(text) => app.on_paste(text),
                Event::Resize(_, _) => {}
                _ => {}
            }
        }
        app.on_tick(Instant::now());
    }
    Ok(())
}
