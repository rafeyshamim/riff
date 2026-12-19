//! MPRIS: the standard Linux "media player" D-Bus interface.
//!
//! With this, your keyboard media keys, `playerctl`, and the Noctalia bar can
//! see what riff is playing and control it, like any other music app.
//!
//! It runs in the daemon, so media keys keep working after you close the TUI
//! with `d`. The MPRIS library is single-threaded, so it has its own thread:
//!
//! ```text
//! daemon ──watch(PlayerState)──▶ mpris thread ──D-Bus──▶ bar / media keys
//! daemon ◀──MprisCmd────────────  mpris thread ◀──D-Bus── "play/pause pressed"
//! ```

use anyhow::Result;
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId};
use tokio::sync::{mpsc, watch};

use crate::player::PlayerState;

/// Commands that arrive from outside (media keys, bar buttons, playerctl).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MprisCmd {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    /// Move by this many seconds (negative = back).
    Seek(f64),
    /// Jump to this position, in seconds (the bar's slider).
    SetPosition(f64),
    /// 0.0 to 1.0.
    SetVolume(f64),
    SetShuffle(bool),
    /// 0 = off, 1 = repeat one, 2 = repeat all.
    SetRepeat(u8),
}

/// A position jump bigger than this (seconds) is reported as "seeked", so bars
/// move their slider at once instead of waiting.
const SEEK_JUMP: f64 = 2.0;

/// Starts the MPRIS service. Send new player states into the returned sender.
/// If D-Bus is not available, riff simply works without MPRIS.
pub fn spawn(commands: mpsc::UnboundedSender<MprisCmd>) -> watch::Sender<PlayerState> {
    let (state_tx, state_rx) = watch::channel(PlayerState::default());
    let _ = std::thread::Builder::new().name("riff-mpris".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        let local = tokio::task::LocalSet::new();
        // Errors are ignored on purpose: MPRIS is a nice extra, not required.
        if let Err(error) = local.block_on(&runtime, serve(commands, state_rx)) {
            eprintln!("riff: media keys (MPRIS) are not available: {error:#}");
        }
    });
    state_tx
}

/// Registers `org.mpris.MediaPlayer2.riff` and keeps it in sync with the app.
async fn serve(
    commands: mpsc::UnboundedSender<MprisCmd>,
    mut states: watch::Receiver<PlayerState>,
) -> Result<()> {
    let player = Player::builder("riff")
        .identity("riff")
        .can_play(true)
        .can_pause(true)
        .can_go_next(true)
        .can_go_previous(true)
        .can_seek(true)
        .can_control(true)
        .build()
        .await?;

    // Each D-Bus command is forwarded to the app as an event.
    let send = move |cmd: MprisCmd| {
        let _ = commands.send(cmd);
    };
    let forward = |cmd: MprisCmd| {
        let send = send.clone();
        move |_: &Player| send(cmd)
    };
    player.connect_play_pause(forward(MprisCmd::PlayPause));
    player.connect_play(forward(MprisCmd::Play));
    player.connect_pause(forward(MprisCmd::Pause));
    player.connect_next(forward(MprisCmd::Next));
    player.connect_previous(forward(MprisCmd::Previous));
    let seconds = |time: Time| time.as_micros() as f64 / 1_000_000.0;
    {
        let send = send.clone();
        player.connect_seek(move |_, offset| send(MprisCmd::Seek(seconds(offset))));
    }
    {
        let send = send.clone();
        player.connect_set_position(move |_, _track, position| {
            send(MprisCmd::SetPosition(seconds(position)))
        });
    }
    {
        let send = send.clone();
        player
            .connect_set_volume(move |_, volume| send(MprisCmd::SetVolume(volume.clamp(0.0, 1.0))));
    }
    {
        let send = send.clone();
        player.connect_set_shuffle(move |_, on| send(MprisCmd::SetShuffle(on)));
    }
    player.connect_set_loop_status(move |_, status| {
        send(MprisCmd::SetRepeat(match status {
            LoopStatus::Track => 1,
            LoopStatus::Playlist => 2,
            LoopStatus::None => 0,
        }))
    });

    tokio::task::spawn_local(player.run());

    let mut last = PlayerState::default();
    let mut last_at = std::time::Instant::now();
    while states.changed().await.is_ok() {
        let state = states.borrow_and_update().clone();
        let now = std::time::Instant::now();

        if state.playing != last.playing || state.item_id != last.item_id {
            let status = match (state.playing, state.item_id.is_empty()) {
                (true, _) => PlaybackStatus::Playing,
                (false, true) => PlaybackStatus::Stopped,
                (false, false) => PlaybackStatus::Paused,
            };
            player.set_playback_status(status).await?;
        }
        if (&state.item_id, &state.title, &state.artwork, state.duration.round())
            != (&last.item_id, &last.title, &last.artwork, last.duration.round())
        {
            player.set_metadata(metadata(&state)).await?;
        }
        if state.volume != last.volume {
            player.set_volume(state.volume).await?;
        }
        if state.shuffle != last.shuffle {
            player.set_shuffle(state.shuffle).await?;
        }
        if state.repeat != last.repeat {
            let status = match state.repeat {
                1 => LoopStatus::Track,
                2 => LoopStatus::Playlist,
                _ => LoopStatus::None,
            };
            player.set_loop_status(status).await?;
        }
        // Clients read the position on demand; only jumps need a signal.
        let position = Time::from_millis((state.position * 1000.0) as i64);
        player.set_position(position);
        let expected = last.position
            + if last.playing { now.duration_since(last_at).as_secs_f64() } else { 0.0 };
        if state.item_id == last.item_id
            && !state.item_id.is_empty()
            && (state.position - expected).abs() > SEEK_JUMP
        {
            player.seeked(position).await?;
        }

        last = state;
        last_at = now;
    }
    Ok(())
}

/// Song info in the MPRIS format.
fn metadata(state: &PlayerState) -> Metadata {
    let mut builder = Metadata::builder()
        .title(state.title.clone())
        .artist([state.artist.clone()])
        .album(state.album.clone())
        .length(Time::from_millis((state.duration * 1000.0) as i64));
    // The bar / notification can show the cover too.
    if let Some(url) = state.artwork_url(300) {
        builder = builder.art_url(url);
    }
    // Track ids must be D-Bus object paths: only letters, digits and `_`.
    let safe_id: String =
        state.item_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if !safe_id.is_empty()
        && let Ok(track_id) = TrackId::try_from(format!("/org/riff/track/t{safe_id}"))
    {
        builder = builder.trackid(track_id);
    }
    builder.build()
}
