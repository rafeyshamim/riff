//! The riff daemon: owns the hidden browser and serves clients over a socket.
//!
//! ```text
//!  riff (TUI) ─┐                         ┌─▶ Player ══pipe══▶ browser (music)
//!  riff status ├─ riff.sock (0600) ─▶ daemon
//!  riff stop  ─┘     one JSON per line   ├─▶ poller: state every 0.5 s ─▶ clients
//!                                        └─▶ MPRIS: media keys, bar
//! ```
//!
//! `riff` starts it on demand (`riff daemon`, in the background). It keeps
//! the music and media keys going after the TUI closes with `d`, and ends on
//! `q`, `riff stop`, SIGTERM/SIGINT, or when the player cannot start for a
//! minute while nobody is connected.
//!
//! Safety rules:
//! - socket folder 0700, socket 0600, and every client must be the same user;
//! - one daemon at a time (`daemon.lock`);
//! - messages are size limited (`ipc::MAX_LINE`), connections are limited;
//! - the browser dies with the daemon (`PR_SET_PDEATHSIG`, see browser.rs).

use std::{
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::{Notify, Semaphore, mpsc, watch},
};

use crate::{
    config,
    ipc::{self, Envelope, Reply, Request},
    mpris::{self, MprisCmd},
    player::{Player, PlayerState},
};

/// How often the player state is read from the browser.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Waiting time after a failed state read: starts here and doubles up to the max.
const ERROR_RETRY_MIN: Duration = Duration::from_secs(2);
const ERROR_RETRY_MAX: Duration = Duration::from_secs(10);
/// Failed reads in a row (about a minute) after which an unused daemon gives up.
const GIVE_UP_AFTER: u32 = 8;
/// Most clients at once (the TUI, `riff status`, … need one each).
const MAX_CLIENTS: usize = 16;
/// How often the daemon checks whether a session refresh is due.
const REFRESH_CHECK_EVERY: Duration = Duration::from_secs(60);
/// After a failed background refresh, wait this long before the next try.
const REFRESH_RETRY_AFTER: Duration = Duration::from_secs(30 * 60);
/// Most requests one client may have running at once.
const MAX_REQUESTS_PER_CLIENT: usize = 32;

/// Latest player state: `None` until the first read finished.
type SharedState = watch::Receiver<Option<Result<PlayerState, String>>>;

/// What every connection needs.
struct Shared {
    player: Arc<Player>,
    state: SharedState,
    /// Wakes the poller early, so the screen shows a change at once.
    poke: Arc<Notify>,
    /// `true` once the daemon is shutting down.
    shutdown: watch::Sender<bool>,
    clients: AtomicUsize,
}

/// `riff daemon`. Runs until shut down. Uses a single-threaded runtime: the
/// browser is started from this (main) thread, which `PR_SET_PDEATHSIG` needs.
pub fn run() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(serve())
}

async fn serve() -> Result<()> {
    config::private_dir(&config::runtime_dir())?;
    // One daemon at a time. A second one (two `riff` started together) just exits.
    let Some(_lock) = config::try_lock(&config::daemon_lock_path())? else {
        return Ok(());
    };
    log_to_file()?;
    eprintln!("riff daemon {} started (pid {})", env!("CARGO_PKG_VERSION"), std::process::id());

    // We hold the lock, so an existing socket file is a leftover: replace it.
    let socket = config::socket_path();
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("could not listen on {}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;

    let player = Arc::new(Player::new());
    let (state_tx, state_rx) = watch::channel(None);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let context = Arc::new(Shared {
        player: player.clone(),
        state: state_rx,
        poke: Arc::new(Notify::new()),
        shutdown: shutdown_tx,
        clients: AtomicUsize::new(0),
    });

    // Media keys / bar.
    let (mpris_tx, mpris_rx) = mpsc::unbounded_channel();
    let mpris_state = mpris::spawn(mpris_tx);
    tokio::spawn(run_mpris_commands(context.clone(), mpris_rx));
    tokio::spawn(poll_state(context.clone(), state_tx, mpris_state));
    tokio::spawn(refresh_when_due(context.clone()));

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    // The daemon has no terminal; a hang-up signal must not stop the music.
    let mut hangup = signal(SignalKind::hangup())?;
    let slots = Arc::new(Semaphore::new(MAX_CLIENTS));

    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => match slots.clone().try_acquire_owned() {
                    Ok(slot) => {
                        let context = context.clone();
                        tokio::spawn(async move {
                            if let Err(error) = serve_client(&context, stream).await {
                                eprintln!("client: {error:#}");
                            }
                            drop(slot);
                        });
                    }
                    Err(_) => eprintln!("too many clients; connection refused"),
                },
                Err(error) => {
                    // For example "too many open files": wait instead of spinning.
                    eprintln!("accept failed: {error}");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            },
            _ = shutdown_rx.changed() => break,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = hangup.recv() => {}
        }
    }

    eprintln!("shutting down");
    context.shutdown.send_replace(true); // clients get {"event":"shutdown"}
    drop(listener);
    let _ = std::fs::remove_file(&socket);
    player.shutdown().await;
    // A moment for the clients' writer tasks to deliver the shutdown event.
    tokio::time::sleep(Duration::from_millis(100)).await;
    eprintln!("stopped");
    Ok(())
}

/// Sends stderr (panics, `eprintln!`) to `config::log_file()`, readable only
/// by you. The file starts empty with each daemon, so it cannot grow forever.
fn log_to_file() -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = config::log_file();
    if let Some(dir) = path.parent() {
        config::private_dir(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    // SAFETY: plain syscall; fd 2 now points to the log file.
    if unsafe { libc::dup2(file.as_raw_fd(), 2) } < 0 {
        bail!("could not redirect the log: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Reads the player state twice per second and shares it (clients, MPRIS).
/// The first read starts the browser. After errors it waits longer each time,
/// so a broken browser is not restarted twice per second.
async fn poll_state(
    context: Arc<Shared>,
    state_tx: watch::Sender<Option<Result<PlayerState, String>>>,
    mpris: watch::Sender<PlayerState>,
) {
    let mut delay = POLL_INTERVAL;
    let mut failures = 0u32;
    let mut last_error = String::new();
    loop {
        let state = context.player.state().await.map_err(|e| format!("{e:#}"));
        match &state {
            Ok(state) => {
                delay = POLL_INTERVAL;
                failures = 0;
                last_error.clear();
                mpris.send_replace(state.clone());
            }
            Err(error) => {
                delay = (delay * 2).clamp(ERROR_RETRY_MIN, ERROR_RETRY_MAX);
                failures += 1;
                if *error != last_error {
                    eprintln!("player: {error}"); // only changes, to keep the log small
                    last_error = error.clone();
                }
                if failures >= GIVE_UP_AFTER && context.clients.load(Ordering::SeqCst) == 0 {
                    eprintln!("the player does not start and nobody is connected: giving up");
                    context.shutdown.send_replace(true);
                    return;
                }
            }
        }
        state_tx.send_replace(Some(state));
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = context.poke.notified() => {}
        }
    }
}

/// Renews the session (login cookie + web token) in a hidden tab when it is
/// due (rules in `token.rs`), so start-up never waits for it and a player that
/// runs for days stays signed in. The music keeps playing.
async fn refresh_when_due(context: Arc<Shared>) {
    loop {
        tokio::time::sleep(REFRESH_CHECK_EVERY).await;
        let due = crate::token::load().is_some_and(|saved| saved.refresh_due());
        let ready = matches!(&*context.state.borrow(), Some(Ok(state)) if state.ready);
        if !due || !ready {
            continue;
        }
        match context.player.refresh_in_background().await {
            Ok(()) => eprintln!("session refreshed"),
            Err(error) => {
                eprintln!("session refresh failed (will try again later): {error:#}");
                tokio::time::sleep(REFRESH_RETRY_AFTER).await;
            }
        }
    }
}

/// Media keys and bar buttons.
async fn run_mpris_commands(context: Arc<Shared>, mut commands: mpsc::UnboundedReceiver<MprisCmd>) {
    while let Some(cmd) = commands.recv().await {
        let request = match cmd {
            MprisCmd::PlayPause => Request::TogglePlay,
            MprisCmd::Play => Request::Play,
            MprisCmd::Pause => Request::Pause,
            MprisCmd::Next => Request::Next,
            MprisCmd::Previous => Request::Previous,
            MprisCmd::Seek(seconds) => Request::SeekBy { seconds },
            MprisCmd::SetPosition(seconds) => Request::SeekTo { seconds },
            MprisCmd::SetVolume(volume) => Request::SetVolume { volume },
            MprisCmd::SetShuffle(on) => Request::SetShuffle { on },
            MprisCmd::SetRepeat(mode) => Request::SetRepeat { mode },
        };
        let context = context.clone();
        tokio::spawn(async move {
            if let Err(error) = handle(&context, request).await {
                eprintln!("media key: {error:#}");
            }
        });
    }
}

/// One client connection: reads requests, answers each when it is done.
async fn serve_client(context: &Arc<Shared>, stream: UnixStream) -> Result<()> {
    // Only the same user may control the player (the socket is 0600 anyway).
    let peer = stream.peer_cred()?;
    // SAFETY: plain syscall without arguments.
    if peer.uid() != unsafe { libc::geteuid() } {
        bail!("refused a client of another user (uid {})", peer.uid());
    }
    context.clients.fetch_add(1, Ordering::SeqCst);
    let result = client_loop(context, stream).await;
    context.clients.fetch_sub(1, Ordering::SeqCst);
    result
}

async fn client_loop(context: &Arc<Shared>, stream: UnixStream) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);

    // Writer task: answers go out in the order they finish.
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(mut line) = out_rx.recv().await {
            line.push('\n');
            if write.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });

    let requests = Arc::new(Semaphore::new(MAX_REQUESTS_PER_CLIENT));
    let mut shutdown = context.shutdown.subscribe();
    loop {
        let line = tokio::select! {
            line = ipc::read_line(&mut reader) => line?,
            _ = shutdown.changed() => {
                let event = Reply { event: Some("shutdown".into()), ..Reply::default() };
                let _ = out_tx.send(serde_json::to_string(&event)?);
                break;
            }
        };
        let Some(line) = line else { break }; // client closed the connection
        let envelope: Envelope = match serde_json::from_str(&line) {
            Ok(envelope) => envelope,
            Err(error) => {
                let id = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|value| value.get("id").and_then(Value::as_u64));
                let reply =
                    Reply { id, error: Some(format!("bad request: {error}")), ..Reply::default() };
                let _ = out_tx.send(serde_json::to_string(&reply)?);
                continue;
            }
        };

        if envelope.request == Request::Shutdown {
            let reply = Reply { id: Some(envelope.id), ok: Some(Value::Null), ..Reply::default() };
            let _ = out_tx.send(serde_json::to_string(&reply)?);
            context.shutdown.send_replace(true);
            continue; // the shutdown branch above sends the event and ends
        }

        // Each request runs on its own, so a slow search does not hold up the
        // state updates. Waiting for a slot slows down a flooding client.
        let slot = requests.clone().acquire_owned().await?;
        let (context, out_tx) = (context.clone(), out_tx.clone());
        tokio::spawn(async move {
            let reply = match handle(&context, envelope.request).await {
                Ok(value) => Reply { id: Some(envelope.id), ok: Some(value), ..Reply::default() },
                Err(error) => Reply {
                    id: Some(envelope.id),
                    error: Some(format!("{error:#}")),
                    ..Reply::default()
                },
            };
            if let Ok(line) = serde_json::to_string(&reply) {
                let _ = out_tx.send(line);
            }
            drop(slot);
        });
    }
    drop(out_tx);
    // Wait (briefly) for queued answers to go out.
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    Ok(())
}

/// Runs one request on the player.
async fn handle(context: &Shared, request: Request) -> Result<Value> {
    let player = &context.player;
    let null = |result: Result<()>| result.map(|()| Value::Null);
    let value = match request {
        Request::Ping => serde_json::json!({ "version": env!("CARGO_PKG_VERSION") }),
        Request::State => {
            return match context.state.borrow().clone() {
                None => Ok(Value::Null), // still starting
                Some(Ok(state)) => Ok(serde_json::to_value(state)?),
                Some(Err(error)) => Err(anyhow::anyhow!(error)),
            };
        }
        Request::Shutdown => Value::Null, // handled by the connection
        Request::TogglePlay => null(player.toggle_play().await)?,
        Request::Play => null(player.play().await)?,
        Request::Pause => null(player.pause().await)?,
        Request::Next => null(player.next().await)?,
        Request::Previous => null(player.previous().await)?,
        Request::SeekBy { seconds } => null(player.seek_by(finite(seconds)?).await)?,
        Request::SeekTo { seconds } => null(player.seek_to(finite(seconds)?).await)?,
        Request::SetVolume { volume } => null(player.set_volume(finite(volume)?).await)?,
        Request::ToggleShuffle => null(player.toggle_shuffle().await)?,
        Request::SetShuffle { on } => null(player.set_shuffle(on).await)?,
        Request::CycleRepeat => null(player.cycle_repeat().await)?,
        Request::SetRepeat { mode } => null(player.set_repeat(mode).await)?,
        Request::PlaySong { id } => null(player.play_song(&id).await)?,
        Request::PlaySongs { ids, start } => null(player.play_songs(&ids, start).await)?,
        Request::PlayContainer { kind, id, start, ids } => {
            null(player.play_container(&kind, &id, start, &ids).await)?
        }
        Request::PlayQueueIndex { index } => null(player.play_queue_index(index).await)?,
        Request::Search { term, limit } => {
            serde_json::to_value(player.search(&term, limit).await?)?
        }
        Request::LibraryPlaylists => serde_json::to_value(player.library_playlists().await?)?,
        Request::LibraryAlbums => serde_json::to_value(player.library_albums().await?)?,
        Request::LibraryArtists => serde_json::to_value(player.library_artists().await?)?,
        Request::ArtistAlbums { id } => serde_json::to_value(player.artist_albums(&id).await?)?,
        Request::RecentSongs => serde_json::to_value(player.recent_songs().await?)?,
        Request::TracksOf { kind, id } => {
            serde_json::to_value(player.tracks_of(&kind, &id).await?)?
        }
        Request::Queue { limit } => serde_json::to_value(player.queue(limit).await?)?,
        Request::IsLiked { catalog_id } => {
            serde_json::to_value(player.is_liked(&catalog_id).await?)?
        }
        Request::SetLiked { catalog_id, liked } => {
            null(player.set_liked(&catalog_id, liked).await)?
        }
        Request::AddToPlaylist { playlist_id, song } => {
            null(player.add_to_playlist(&playlist_id, &song).await)?
        }
        Request::Eval { code } => player.eval(&code).await?,
    };
    // A command may have changed the state: read it again now.
    context.poke.notify_one();
    Ok(value)
}

/// Numbers from clients end up in JavaScript: refuse NaN and infinity.
fn finite(value: f64) -> Result<f64> {
    if value.is_finite() { Ok(value) } else { bail!("invalid number") }
}
