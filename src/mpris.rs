//! MPRIS: the standard Linux "media player" D-Bus interface.
//!
//! With this, your keyboard media keys, `playerctl`, and the Noctalia bar can
//! see what riff is playing and control it, like any other music app.
//!
//! The MPRIS library is single-threaded, so it runs on its own thread:
//!
//! ```text
//! app ──watch(PlayerState)──▶ mpris thread ──D-Bus──▶ bar / media keys
//! app ◀──AppEvent::Mpris(cmd)── mpris thread ◀──D-Bus── "play/pause pressed"
//! ```

use anyhow::Result;
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId};
use tokio::sync::{mpsc, watch};

use crate::{app::AppEvent, player::PlayerState};

/// Commands that arrive from outside (media keys, bar buttons, playerctl).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MprisCmd {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
}

/// Starts the MPRIS service. Send new player states into the returned sender.
/// If D-Bus is not available, riff simply works without MPRIS.
pub fn spawn(events: mpsc::UnboundedSender<AppEvent>) -> watch::Sender<PlayerState> {
    let (state_tx, state_rx) = watch::channel(PlayerState::default());
    let _ = std::thread::Builder::new().name("riff-mpris".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        let local = tokio::task::LocalSet::new();
        // Errors are ignored on purpose: MPRIS is a nice extra, not required.
        let _ = local.block_on(&runtime, serve(events, state_rx));
    });
    state_tx
}

/// Registers `org.mpris.MediaPlayer2.riff` and keeps it in sync with the app.
async fn serve(
    events: mpsc::UnboundedSender<AppEvent>,
    mut states: watch::Receiver<PlayerState>,
) -> Result<()> {
    let player = Player::builder("riff")
        .identity("riff")
        .can_play(true)
        .can_pause(true)
        .can_go_next(true)
        .can_go_previous(true)
        .can_control(true)
        .build()
        .await?;

    // Each D-Bus command is forwarded to the app as an event.
    let forward = |cmd: MprisCmd| {
        let events = events.clone();
        move |_: &Player| {
            let _ = events.send(AppEvent::Mpris(cmd));
        }
    };
    player.connect_play_pause(forward(MprisCmd::PlayPause));
    player.connect_play(forward(MprisCmd::Play));
    player.connect_pause(forward(MprisCmd::Pause));
    player.connect_next(forward(MprisCmd::Next));
    player.connect_previous(forward(MprisCmd::Previous));

    tokio::task::spawn_local(player.run());

    let mut last = PlayerState::default();
    while states.changed().await.is_ok() {
        let state = states.borrow_and_update().clone();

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
        // Position is read on demand by clients, so no signal is needed.
        player.set_position(Time::from_millis((state.position * 1000.0) as i64));

        last = state;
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
