//! Terminal commands without the TUI: `riff play kesariya`, `riff next`, …
//!
//! Each one talks to the daemon over the socket (see client.rs). Commands that
//! only change running music (pause, next, …) never start the player; `play`,
//! `search` and `now` start it when needed.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::{
    client::Remote,
    ipc::Request,
    player::{PlayerState, Track},
};

/// Longest wait for a player that is starting.
const START_TIMEOUT: Duration = Duration::from_secs(120);
/// Time the daemon needs to read the new state after a command.
const SETTLE: Duration = Duration::from_millis(600);

/// Runs `riff <name> <args…>`. `None`: not a terminal command.
pub async fn run(name: &str, args: &[String]) -> Option<Result<()>> {
    let arg = args.join(" ");
    let arg = arg.trim();
    Some(match name {
        "play" if arg.is_empty() => simple(Request::Play).await,
        "play" => play_search(arg).await,
        "pause" => simple(Request::Pause).await,
        "toggle" | "pp" => simple(Request::TogglePlay).await,
        "next" => simple(Request::Next).await,
        "prev" | "previous" => simple(Request::Previous).await,
        "vol" | "volume" => volume(arg).await,
        "seek" => seek(arg).await,
        "shuffle" => shuffle(arg).await,
        "repeat" => repeat(arg).await,
        "like" => like(true).await,
        "unlike" => like(false).await,
        "search" => search(arg).await,
        "queue" => queue().await,
        "now" => now().await,
        _ => return None,
    })
}

/// The running player (`None` = not running; prints a hint).
async fn running() -> Option<Remote> {
    if Remote::is_running().await {
        Some(Remote::new(false))
    } else {
        println!("riff is not playing anything. Start music with `riff play <song>` or `riff`.");
        None
    }
}

/// Waits until the player answers with its state (it may be starting).
async fn ready_state(remote: &Remote) -> Result<PlayerState> {
    let started = Instant::now();
    loop {
        if let Some(state) = remote.state().await?
            && state.ready
        {
            return Ok(state);
        }
        if started.elapsed() > START_TIMEOUT {
            bail!("the player did not start in time");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Sends a command to a running player, then prints what plays.
async fn simple(request: Request) -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    remote.command(request).await?;
    tokio::time::sleep(SETTLE).await;
    print_now(&ready_state(&remote).await?);
    Ok(())
}

async fn play_search(term: &str) -> Result<()> {
    let remote = Remote::new(true);
    ready_state(&remote).await?;
    let found = remote.search(term, 10).await?;
    let song = found
        .iter()
        .find(|t| t.is_song())
        .with_context(|| format!("no song found for “{term}”"))?;
    // Print last: a closed output ends riff at the first print (see main.rs).
    remote.play_song(&song.id).await?;
    println!("▶ {}", line(song));
    Ok(())
}

async fn volume(arg: &str) -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    let state = ready_state(&remote).await?;
    if arg.is_empty() {
        println!("volume {:.0}%", state.volume * 100.0);
        return Ok(());
    }
    let number: f64 = arg
        .trim_start_matches('+')
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite())
        .context("use a number: `riff vol 40`, `riff vol +10` or `riff vol -10`")?;
    let percent = if arg.starts_with(['+', '-']) { state.volume * 100.0 + number } else { number };
    let percent = percent.clamp(0.0, 100.0);
    remote.set_volume(percent / 100.0).await?;
    println!("volume {percent:.0}%");
    Ok(())
}

/// `+10` / `-10`: seconds forward/back. `1:30` or `90`: go to that time.
async fn seek(arg: &str) -> Result<()> {
    let usage = "use `riff seek +10`, `riff seek -10` or `riff seek 1:30`";
    let Some(remote) = running().await else { return Ok(()) };
    if let Some(rest) = arg.strip_prefix(['+', '-']) {
        let seconds: f64 = rest.parse().ok().filter(|n: &f64| n.is_finite()).context(usage)?;
        let seconds = if arg.starts_with('-') { -seconds } else { seconds };
        remote.command(Request::SeekBy { seconds }).await?;
    } else {
        let seconds = parse_time(arg).context(usage)?;
        remote.command(Request::SeekTo { seconds }).await?;
    }
    tokio::time::sleep(SETTLE).await;
    print_now(&ready_state(&remote).await?);
    Ok(())
}

async fn shuffle(arg: &str) -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    let request = match arg {
        "" => Request::ToggleShuffle,
        "on" => Request::SetShuffle { on: true },
        "off" => Request::SetShuffle { on: false },
        _ => bail!("use `riff shuffle`, `riff shuffle on` or `riff shuffle off`"),
    };
    remote.command(request).await?;
    tokio::time::sleep(SETTLE).await;
    let on = ready_state(&remote).await?.shuffle;
    println!("shuffle {}", if on { "on" } else { "off" });
    Ok(())
}

async fn repeat(arg: &str) -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    let request = match arg {
        "" => Request::CycleRepeat,
        "off" => Request::SetRepeat { mode: 0 },
        "one" => Request::SetRepeat { mode: 1 },
        "all" => Request::SetRepeat { mode: 2 },
        _ => bail!("use `riff repeat`, or `riff repeat off|one|all`"),
    };
    remote.command(request).await?;
    tokio::time::sleep(SETTLE).await;
    println!("repeat {}", repeat_name(ready_state(&remote).await?.repeat));
    Ok(())
}

/// Likes or unlikes the playing song.
async fn like(liked: bool) -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    let state = ready_state(&remote).await?;
    if state.catalog_id.is_empty() {
        bail!("no song from the Apple Music catalog is playing");
    }
    remote.set_liked(&state.catalog_id, liked).await?;
    println!(
        "{} {} — {}",
        if liked { "♥ liked" } else { "♡ unliked" },
        clean(&state.title),
        clean(&state.artist)
    );
    Ok(())
}

async fn search(term: &str) -> Result<()> {
    if term.is_empty() {
        bail!("use `riff search <words>`");
    }
    let remote = Remote::new(true);
    ready_state(&remote).await?;
    let found = remote.search(term, 10).await?;
    if found.is_empty() {
        println!("Nothing found for “{term}”.");
    }
    for track in &found {
        println!("{:<9} {}", kind_name(&track.kind), line(track));
    }
    if found.iter().any(Track::is_song) {
        println!("\nPlay the first song: riff play {term}");
    }
    Ok(())
}

async fn queue() -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    let state = ready_state(&remote).await?;
    let items = remote.queue(500).await?;
    if items.is_empty() {
        println!("The queue is empty.");
    }
    let current = usize::try_from(state.queue_position).ok();
    for (index, track) in items.iter().enumerate() {
        let mark = if Some(index) == current { "▶" } else { " " };
        println!("{mark} {:>3}. {}", index + 1, line(track));
    }
    Ok(())
}

async fn now() -> Result<()> {
    let Some(remote) = running().await else { return Ok(()) };
    print_now(&ready_state(&remote).await?);
    Ok(())
}

// ── Output ───────────────────────────────────────────────────────────────────

fn print_now(state: &PlayerState) {
    if state.title.is_empty() {
        println!("Nothing is playing.");
        return;
    }
    let icon = if state.playing { "▶" } else { "⏸" };
    println!(
        "{icon} {} — {}  {} / {}  vol {:.0}%",
        clean(&state.title),
        clean(&state.artist),
        format_time(state.position),
        format_time(state.duration),
        state.volume * 100.0
    );
}

/// "Title — Artist  4:21".
fn line(track: &Track) -> String {
    let mut text = track.title.clone();
    if !track.subtitle.is_empty() {
        text.push_str(" — ");
        text.push_str(&track.subtitle);
    }
    if track.duration > 0.0 {
        text.push_str("  ");
        text.push_str(&format_time(track.duration));
    }
    clean(&text)
}

/// Removes characters that could control the terminal. Titles come from the
/// internet: an escape sequence in one could change colors, the window title
/// or the clipboard, and the "bidi" characters can make text read backwards.
fn clean(text: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().filter(|&c| !c.is_control() && !bidi(c)).collect()
}

fn kind_name(kind: &str) -> &'static str {
    match kind {
        "songs" => "song",
        "albums" => "album",
        "playlists" => "playlist",
        "artists" => "artist",
        _ => "other",
    }
}

fn repeat_name(mode: u8) -> &'static str {
    match mode {
        1 => "one",
        2 => "all",
        _ => "off",
    }
}

fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// "90" or "1:30" or "1:02:03" → seconds.
fn parse_time(text: &str) -> Option<f64> {
    let mut seconds = 0.0;
    let parts: Vec<&str> = text.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    for part in parts {
        let value: f64 = part.parse().ok().filter(|n: &f64| n.is_finite() && *n >= 0.0)?;
        seconds = seconds * 60.0 + value;
    }
    Some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times() {
        assert_eq!(parse_time("90"), Some(90.0));
        assert_eq!(parse_time("1:30"), Some(90.0));
        assert_eq!(parse_time("1:02:03"), Some(3723.0));
        assert_eq!(parse_time("-5"), None);
        assert_eq!(parse_time("abc"), None);
        assert_eq!(parse_time("1:2:3:4"), None);
        assert_eq!(parse_time("NaN"), None);
    }

    #[test]
    fn output_cannot_control_the_terminal() {
        assert_eq!(clean("a\x1b]0;x\x07b\n\u{9b}31m\u{202e}c"), "a]0;xb31mc");
        assert_eq!(clean("तुम ही हो — 👨‍👩‍👧 Café"), "तुम ही हो — 👨‍👩‍👧 Café");
        let track = Track { title: "x\x1b[2J".into(), ..Track::default() };
        assert_eq!(line(&track), "x[2J");
    }
}
