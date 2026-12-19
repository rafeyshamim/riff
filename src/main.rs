//! riff — Apple Music in your terminal.
//!
//! Module map (read them in this order):
//!
//! | file         | job                                                    |
//! |--------------|--------------------------------------------------------|
//! | `main.rs`    | command line (`riff`, `login`, `stop`, `status`), main loop |
//! | `config.rs`  | ports, paths, window class                             |
//! | `settings.rs`| your settings file `~/.config/riff/config.toml`          |
//! | `browser.rs` | start / find / stop the hidden browser                 |
//! | `cdp.rs`     | talk to the browser (Chrome DevTools Protocol)         |
//! | `player.rs`  | light-mode start-up + Apple Music commands (MusicKit JS) |
//! | `token.rs`   | saved Apple Music web token                            |
//! | `lyrics.rs`  | synced lyrics from LRCLIB                              |
//! | `mpris.rs`   | media keys / bar integration                           |
//! | `app.rs`     | state + keyboard handling                              |
//! | `ui.rs`      | drawing the screen                                     |

mod app;
mod browser;
mod cdp;
mod config;
mod lyrics;
mod mpris;
mod player;
mod settings;
mod token;
mod ui;

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use futures_util::StreamExt;
use ratatui::crossterm::event::{Event, EventStream};
use ratatui_image::picker::Picker;
use tokio::sync::mpsc;

use crate::{
    app::{App, AppEvent, Quit},
    player::Player,
};

const HELP: &str = "\
riff — Apple Music in your terminal

USAGE:
    riff            open the player
    riff login      sign in to Apple Music (first time only)
    riff stop       stop music that keeps playing after `d` (detach)
    riff status     print what is playing (starts the player if needed)
    riff config     create the settings file (colors, keys, …) and show where it is
    riff --help     show this text
    riff --version  show the version

Inside riff press ? for all keys.
";

/// How often the player state is read from the browser.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Waiting time after a failed state read: starts here and doubles up to the max.
const ERROR_RETRY_MIN: Duration = Duration::from_secs(2);
const ERROR_RETRY_MAX: Duration = Duration::from_secs(10);
/// How often the screen redraws (smooth progress bar and lyrics).
const REDRAW_INTERVAL: Duration = Duration::from_millis(250);

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => run_tui().await,
        Some("login") => login().await,
        Some("stop") => {
            browser::close(&http_client()?).await?;
            println!("Player stopped.");
            Ok(())
        }
        Some("status") => {
            let state = Player::new(http_client()?).state().await?;
            println!("{state:#?}");
            Ok(())
        }
        // Developer tool: run JavaScript in the player page, e.g. `riff eval "document.title"`.
        Some("eval") => {
            let code = args[1..].join(" ");
            let value = Player::new(http_client()?).eval(&code).await?;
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
        Some(other) => bail!("unknown command `{other}` (see `riff --help`)"),
    }
}

/// HTTP client shared by browser control and lyrics.
fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("riff/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()?)
}

/// `riff login`: opens a visible window of riff's private browser profile.
async fn login() -> Result<()> {
    let http = http_client()?;
    if browser::is_running(&http).await {
        println!("Stopping the background player first…");
        browser::close(&http).await?;
    }
    browser::prepare_profile()?;
    println!("A browser window opens now.");
    println!("1. Click \"Sign In\" and log in with your Apple ID.");
    println!("2. Play any song for a second to check that sound works.");
    println!("3. Close the window. Then run `riff`.");
    tokio::task::spawn_blocking(browser::run_login).await??;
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
    let player = Arc::new(Player::new(http.clone()));
    let (events_tx, mut events) = mpsc::unbounded_channel::<AppEvent>();
    let mpris = mpris::spawn(events_tx.clone());

    // Background task: read the player state twice per second.
    // The first call also starts the hidden browser if it is not running.
    // After an error it waits longer each time (2 s, 4 s, 8 s, 10 s max), so a
    // broken browser is not restarted twice per second.
    let poller = {
        let (player, events_tx) = (player.clone(), events_tx.clone());
        tokio::spawn(async move {
            let mut delay = POLL_INTERVAL;
            loop {
                let state = player.state().await.map_err(|e| format!("{e:#}"));
                delay = match state {
                    Ok(_) => POLL_INTERVAL,
                    Err(_) => (delay * 2).clamp(ERROR_RETRY_MIN, ERROR_RETRY_MAX),
                };
                if events_tx.send(AppEvent::State(state)).is_err() {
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
    let mut app = App::new(player, http.clone(), events_tx, mpris, picker, settings);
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
    };

    ratatui::restore();
    poller.abort();

    let quit = match result {
        Ok(quit) => quit,
        Err(error) => {
            browser::kill_launched();
            return Err(error);
        }
    };
    match quit {
        Quit::Stop => {
            println!("Stopping the player…");
            let closed = browser::close(&http).await;
            // Also stops a browser that was still starting (not answering yet).
            browser::kill_launched();
            closed?;
        }
        Quit::Detach => {
            println!("riff closed; the music keeps playing.");
            println!("Run `riff` to take control again, or `riff stop` to stop it.");
        }
    }
    Ok(())
}
