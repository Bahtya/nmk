//! Terminal UI layer for `nmk`.
//!
//! [`run`] is the single entry point. It bootstraps the ratatui terminal
//! (raw mode + alternate screen), owns the crossbeam channel that workers
//! post [`AppMessage`]s onto, spawns those worker threads, and drives the
//! poll-based event loop. The terminal is always restored on exit via a
//! [`TerminalGuard`] that cleans up on `Drop` — even if a worker panics.

mod app;
mod view_picker;
mod view_scan;
mod view_results;

pub use app::{App, AppMessage, SortColumn, SortDir};

use std::io::{self, Stdout};
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver, Sender};
use crossterm::event::{poll, read, Event, KeyEventKind};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::execute;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::cli::Cli;

/// Backend used throughout the TUI.
type TuiBackend = CrosstermBackend<Stdout>;

/// RAII guard that always restores the user's terminal on drop, even on panic.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

/// Run the interactive TUI to completion.
///
/// Owns the terminal, the App state machine, the AppMessage channel, and every
/// worker thread (volumes / scan / size / delete) spawned by [`App`].
pub fn run(cli: Cli) -> Result<()> {
    // 1. Bootstrap the terminal.
    enable_raw_mode()?;
    let _guard = TerminalGuard;
    execute!(io::stdout(), EnterAlternateScreen)?;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    // 2. Channel + initial state.
    let (tx, rx): (Sender<AppMessage>, Receiver<AppMessage>) = unbounded();
    let mut app = App::new(&cli);

    // 3. Spawn the initial volumes worker. Subsequent workers (scan / size /
    //    delete) are spawned lazily by `app.handle` as the state machine
    //    transitions; it needs `tx` to do so.
    app.spawn_volumes_worker(&tx);

    // 4. If the CLI already pins drives, jump straight to scanning on start.
    if cli.drives.is_some() {
        app.maybe_start_scan_from_cli(&tx);
    }

    // 5. Event loop: poll crossterm at ~60ms cadence, then drain the AppMessage
    //    channel and hand each message to the App.
    while !app.should_quit {
        terminal.draw(|frame| app.render(frame))?;

        if poll(Duration::from_millis(60))? {
            match read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    tx.send(AppMessage::Key(k))?;
                }
                Event::Resize(w, h) => {
                    tx.send(AppMessage::Resize(w, h))?;
                }
                _ => {}
            }
        }

        while let Ok(msg) = rx.try_recv() {
            // Workers are spawned inside handle as needed.
            app.handle(msg, &tx);
        }
    }

    Ok(())
}
