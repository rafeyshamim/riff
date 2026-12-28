//! riff — Apple Music in your terminal.
//!
//! Two processes: the TUI you see, and a background daemon that owns the
//! hidden browser (so music and media keys go on after the TUI closes).
//!
//! ```text
//! riff (TUI) ──riff.sock──▶ riff daemon ══pipe══▶ browser (MusicKit + Widevine)
//! ```
//!
//! Module map (read them in this order):
//!
//! | file          | job                                                     |
//! |---------------|---------------------------------------------------------|
//! | `main.rs`     | command line (`riff`, `login`, `stop`, …), TUI main loop |
//! | `config.rs`   | paths, private folders, lock files                       |
//! | `settings.rs` | your settings file `~/.config/riff/config.toml`          |
//! | `daemon.rs`   | background process: socket server, state poller, MPRIS   |
//! | `ipc.rs`      | the messages between TUI and daemon                      |
//! | `client.rs`   | TUI side of the socket (starts the daemon when needed)   |
//! | `browser.rs`  | start / stop the hidden browser (pipe, no network port)  |
//! | `cdp.rs`      | talk to the browser (Chrome DevTools Protocol)           |
//! | `player.rs`   | light-mode start-up + Apple Music commands (MusicKit JS) |
//! | `token.rs`    | saved Apple Music web token                              |
//! | `lyrics.rs`   | synced lyrics from LRCLIB                                |
//! | `mpris.rs`    | media keys / bar integration (runs in the daemon)        |
//! | `app.rs`      | TUI state + keyboard handling                            |
//! | `ui.rs`       | drawing the screen                                       |

mod app;
mod browser;
mod cache;
mod cdp;
mod cli;
mod client;
mod config;
mod daemon;
mod ipc;
mod lyrics;
mod mpris;
mod pet;
mod player;
mod settings;
mod token;
mod ui;

use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use futures_util::StreamExt;
use ratatui::crossterm::event::{Event, EventStream};
use ratatui_image::picker::Picker;
use tokio::sync::mpsc;

use crate::{
    app::{App, AppEvent, Quit},
    client::Remote,
};

const HELP: &str = "\
riff — Apple Music in your terminal

USAGE:
    riff            open the player
    riff login      sign in to Apple Music (first time only)
    riff stop       stop music that keeps playing after `d` (detach)
    riff status     print what is playing (starts the player if needed)
    riff config     create the settings file (colors, keys, …) and show where it is

CONTROL FROM THE TERMINAL (no TUI needed):
    riff play <song>        search and play the first song found
    riff play | pause       resume / pause      (riff toggle: switch)
    riff next | prev        next / previous song
    riff now                what is playing
    riff vol [40|+10|-10]   show or set the volume (percent)
    riff seek <+10|-10|1:30>  jump forward/back, or to a time
    riff shuffle [on|off]   switch shuffle      (no word: toggle)
    riff repeat [off|one|all]  set repeat       (no word: next mode)
    riff like | unlike      like / unlike the playing song
    riff search <words>     list songs, albums and playlists
    riff queue              show the queue (▶ = playing)
    riff --help     show this text
    riff --version  show the version

Inside riff press ? for all keys.
";

/// How often the TUI asks the daemon for the player state.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Waiting time after a failed state read: starts here and doubles up to the max.
const ERROR_RETRY_MIN: Duration = Duration::from_secs(2);
const ERROR_RETRY_MAX: Duration = Duration::from_secs(10);
/// How often the screen redraws (smooth progress bar and lyrics).
const REDRAW_INTERVAL: Duration = Duration::from_millis(250);

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        // The daemon has its own single-threaded runtime (see daemon.rs).
        Some("daemon") => return daemon::run(),
        // The TUI must always restore the terminal. `stop` does this later,
        // when the player has stopped.
        None | Some("stop") => {}
        Some(_) => end_quietly_on_broken_pipe(),
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(args))
}

/// Lets a terminal command end silently when nobody reads its output any more
/// (`riff --help | true`), like other Unix tools. Rust ignores SIGPIPE, which
/// makes `println!` panic instead.
///
/// From here on the first failed print ends the process: print only after the
/// work is done. Never use this in the daemon or the TUI.
fn end_quietly_on_broken_pipe() {
    // SAFETY: plain syscall; the default action runs no code of ours.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

async fn run(args: Vec<String>) -> Result<()> {
    match args.first().map(String::as_str) {
        None => run_tui().await,
        Some("login") => login().await,
        Some("stop") => {
            let result = if Remote::is_running().await {
                // Not `println!`: stop the player even if nobody reads this.
                let _ = writeln!(std::io::stdout(), "Stopping the player…");
                Remote::new(false).shutdown().await?;
                "Player stopped."
            } else {
                // Also cleans up a player left by an older riff or a crash.
                browser::stop_orphans().await?;
                "The player is not running."
            };
            end_quietly_on_broken_pipe();
            println!("{result}");
            Ok(())
        }
        Some("status") => {
            let remote = Remote::new(true);
            let started = Instant::now();
            loop {
                if let Some(state) = remote.state().await? {
                    println!("{state:#?}");
                    return Ok(());
                }
                if started.elapsed() > Duration::from_secs(120) {
                    bail!("the player did not start in time");
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        // Developer tool: run JavaScript in the player page, e.g. `riff eval "document.title"`.
        Some("eval") => {
            let code = args[1..].join(" ");
            let value = Remote::new(true).eval(&code).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }
        Some("config") => {
            let (path, created) = settings::write_default()?;
            if created {
                println!(
                    "Created {} with all defaults. Edit it, then restart riff.",
                    path.display()
                );
            } else {
                println!("Your settings file: {}", path.display());
                settings::load()?; // Report mistakes now rather than at the next start.
                println!("It is valid.");
            }
            Ok(())
        }
        Some("-h" | "--help" | "help") => {
            print!("{HELP}");
            Ok(())
        }
        Some("-V" | "--version") => {
            println!("riff {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(other) => match cli::run(other, &args[1..]).await {
            Some(result) => result,
            None => bail!("unknown command `{other}` (see `riff --help`)"),
        },
    }
}

/// HTTP client for lyrics and album art.
fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("riff/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()?)
}

/// `riff login`: opens a visible window of riff's private browser profile.
async fn login() -> Result<()> {
    // Held while the window is open: the daemon will not start a player
    // browser on the same profile meanwhile (for example from an open TUI).
    let Some(_login_lock) = config::try_lock(&config::login_lock_path())? else {
        bail!("`riff login` is already open");
    };
    if Remote::is_running().await {
        println!("Stopping the background player first…");
        Remote::new(false).shutdown().await?;
    }
    browser::stop_orphans().await?;
    println!("A browser window opens now.");
    println!("1. Click \"Sign In\" and log in with your Apple ID.");
    println!("2. Play any song for a second to check that sound works.");
    println!("3. Close the window. Then run `riff`.");
    tokio::task::spawn_blocking(browser::run_login).await??;
    // It may be another Apple account: forget the saved library and lyrics.
    let _ = std::fs::remove_dir_all(cache::cache_dir());
    // Signing in refreshed the session; the next start uses light mode directly.
    if let Some(saved) = token::load() {
        token::save(&token::WebToken { refreshed_at: token::now(), logged_in: true, ..saved })?;
    }
    println!("Login window closed. Start the player with `riff`.");
    Ok(())
}

/// `riff`: the terminal player.
async fn run_tui() -> Result<()> {
    // Read settings first: a mistake in the file is reported before anything starts.
    let settings = settings::load()?;
    let http = http_client()?;
    let remote = Arc::new(Remote::new(true));
    let (events_tx, mut events) = mpsc::unbounded_channel::<AppEvent>();

    // Background task: ask for the player state twice per second. The first
    // call starts the daemon (and so the player) if it is not running.
    let poller = {
        let (remote, events_tx) = (remote.clone(), events_tx.clone());
        tokio::spawn(async move {
            let mut delay = POLL_INTERVAL;
            loop {
                let state = if remote.is_stopped() {
                    Err("The player was stopped (riff stop). Press q, then start riff again."
                        .to_string())
                } else {
                    remote.state().await.map_err(|error| format!("{error:#}"))
                };
                delay = match state {
                    Ok(_) => POLL_INTERVAL,
                    Err(_) => (delay * 2).clamp(ERROR_RETRY_MIN, ERROR_RETRY_MAX),
                };
                let event = match state {
                    Ok(None) => None, // still starting: keep "Starting the player…"
                    Ok(Some(state)) => Some(AppEvent::State(Ok(state))),
                    Err(error) => Some(AppEvent::State(Err(error))),
                };
                if let Some(event) = event
                    && events_tx.send(event).is_err()
                {
                    break;
                }
                tokio::time::sleep(delay).await;
            }
        })
    };

    // `ratatui::init` switches the terminal to full-screen mode and restores it on a panic.
    let mut terminal = ratatui::init();
    // Ask the terminal which image protocol it supports (kitty, sixel, …).
    // This must happen before key events are read. Falls back to colored blocks.
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    let mut app = App::new(remote.clone(), http, events_tx, picker, settings);
    let mut keys = EventStream::new();
    let mut redraw = tokio::time::interval(REDRAW_INTERVAL);

    let result: Result<Quit> = loop {
        if let Err(error) = terminal.draw(|frame| ui::draw(frame, &mut app)) {
            break Err(error.into());
        }
        if let Some(quit) = app.quit {
            break Ok(quit);
        }
        tokio::select! {
            key = keys.next() => match key {
                Some(Ok(Event::Key(key))) => app.on_key(key),
                Some(Ok(_)) => {} // Resize etc.: just redraw.
                Some(Err(error)) => break Err(error.into()),
                None => break Ok(Quit::Stop),
            },
            Some(event) = events.recv() => app.on_event(event),
            _ = redraw.tick() => {}
        }
        app.save_caches(false);
    };

    ratatui::restore();
    app.save_caches(true);
    poller.abort();

    match result? {
        Quit::Stop => {
            println!("Stopping the player…");
            remote.shutdown().await?;
        }
        Quit::Detach => {
            println!("riff closed; the music keeps playing (media keys work too).");
            println!("Run `riff` to take control again, or `riff stop` to stop it.");
        }
    }
    Ok(())
}
