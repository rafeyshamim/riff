//! The client side of the daemon socket: what the TUI, `riff status`,
//! `riff stop` and `riff eval` use to control the player.
//!
//! ```text
//! Remote::next() ──▶ {"id":5,"request":{"cmd":"next"}} ──▶ daemon
//!       ▲                                                    │
//!       └──────────── {"id":5,"ok":null} ◀───────────────────┘
//! ```
//!
//! It connects on first use and, if allowed, starts the daemon in the
//! background (`riff daemon`). If the daemon crashes it is started again on
//! the next call. If it was stopped on purpose (`q`, `riff stop`) it is not.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
};

use crate::{
    config,
    ipc::{self, Envelope, Reply, Request},
    player::{PlayerState, Track},
};

/// Waiting time for quick answers (state, ping).
const QUICK_TIMEOUT: Duration = Duration::from_secs(5);
/// Waiting time for player commands: the first one may wait for the player to
/// start, which can include a session refresh (up to about a minute).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a freshly started daemon may take to open its socket.
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(10);

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One open connection to the daemon.
struct Connection {
    outgoing: mpsc::UnboundedSender<String>,
    pending: Pending,
    closed: Arc<AtomicBool>,
}

/// Remote control for the player in the daemon. Cheap to share (`Arc`).
pub struct Remote {
    /// May start the daemon when it is not running.
    may_start: bool,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
    next_id: AtomicU64,
    /// The daemon was stopped on purpose: do not start it again.
    stopped: Arc<AtomicBool>,
}

impl Remote {
    /// `may_start`: start the daemon (and so the player) if it is not running.
    pub fn new(may_start: bool) -> Self {
        Self {
            may_start,
            connection: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(1),
            stopped: Arc::new(AtomicBool::new(false)),
        }
    }

    /// `true` once the player was stopped (`q` here, or `riff stop` elsewhere).
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// `true` when a daemon answers on the socket (never starts one).
    pub async fn is_running() -> bool {
        match UnixStream::connect(config::socket_path()).await {
            Ok(stream) => same_user(&stream).is_ok(),
            Err(_) => false,
        }
    }

    /// The open connection, connecting (and maybe starting the daemon) first.
    async fn connection(&self) -> Result<Arc<Connection>> {
        let mut current = self.connection.lock().await;
        if let Some(connection) = current.as_ref().filter(|c| !c.closed.load(Ordering::SeqCst)) {
            return Ok(connection.clone());
        }
        *current = None;
        if self.is_stopped() {
            bail!("the player was stopped");
        }
        let stream = match UnixStream::connect(config::socket_path()).await {
            Ok(stream) => stream,
            Err(_) if self.may_start => start_daemon().await?,
            Err(_) => bail!("the player is not running"),
        };
        same_user(&stream)?;
        let connection = Arc::new(open(stream, self.stopped.clone()));
        *current = Some(connection.clone());
        drop(current);

        // An older daemon (riff was updated while it ran) may not understand us.
        let ping: Value = self.raw_call(&connection, Request::Ping, QUICK_TIMEOUT).await?;
        let version = ping.get("version").and_then(Value::as_str).unwrap_or("?");
        if version != env!("CARGO_PKG_VERSION") {
            connection.closed.store(true, Ordering::SeqCst);
            bail!(
                "the running player is riff {version}, this is riff {}: \
                 run `riff stop`, then start riff again",
                env!("CARGO_PKG_VERSION")
            );
        }
        Ok(connection)
    }

    /// Sends one request on `connection` and waits for its answer.
    async fn raw_call(
        &self,
        connection: &Connection,
        request: Request,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (waiter, answer) = oneshot::channel();
        lock(&connection.pending).insert(id, waiter);
        let line = serde_json::to_string(&Envelope { id, request })?;
        if connection.outgoing.send(line).is_err() {
            lock(&connection.pending).remove(&id);
            bail!("lost the connection to the player");
        }
        let reply = match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => bail!("lost the connection to the player"),
            Err(_) => {
                lock(&connection.pending).remove(&id);
                bail!("the player did not answer in time");
            }
        };
        match (reply.ok, reply.error) {
            (_, Some(error)) => Err(anyhow!(error)),
            (ok, None) => Ok(ok.unwrap_or(Value::Null)),
        }
    }

    async fn call_with(&self, request: Request, timeout: Duration) -> Result<Value> {
        let connection = self.connection().await?;
        self.raw_call(&connection, request, timeout).await
    }

    /// Sends a command and decodes its answer.
    async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        let value = self.call_with(request, COMMAND_TIMEOUT).await?;
        serde_json::from_value(value).context("unexpected answer from the player")
    }

    /// Sends a command that answers nothing.
    pub async fn command(&self, request: Request) -> Result<()> {
        self.call_with(request, COMMAND_TIMEOUT).await.map(drop)
    }

    // ── Player state and shutdown ────────────────────────────────────────────

    /// The latest state; `Ok(None)` while the player is still starting.
    pub async fn state(&self) -> Result<Option<PlayerState>> {
        let value = self.call_with(Request::State, QUICK_TIMEOUT).await?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(value).context("unexpected state from the player")?))
    }

    /// Stops the music and the daemon, and waits until it has exited.
    /// Does nothing if it is not running.
    pub async fn shutdown(&self) -> Result<()> {
        self.stopped.store(true, Ordering::SeqCst);
        let connection = {
            let current = self.connection.lock().await;
            current.clone().filter(|c| !c.closed.load(Ordering::SeqCst))
        };
        let connection = match connection {
            Some(connection) => connection,
            None => match UnixStream::connect(config::socket_path()).await {
                Ok(stream) => {
                    same_user(&stream)?;
                    Arc::new(open(stream, self.stopped.clone()))
                }
                Err(_) => return Ok(()), // not running
            },
        };
        // The daemon may already be going away; then this fails, which is fine.
        let _ = self.raw_call(&connection, Request::Shutdown, QUICK_TIMEOUT).await;
        // The socket disappears when the daemon is (almost) done.
        let started = Instant::now();
        while Self::is_running().await {
            if started.elapsed() > Duration::from_secs(20) {
                bail!("the player did not stop within 20 seconds");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Wait for the daemon process itself to end (it holds the lock).
        while started.elapsed() < Duration::from_secs(20)
            && config::try_lock(&config::daemon_lock_path())?.is_none()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }

    // ── Commands (same names as in player.rs) ────────────────────────────────

    pub async fn toggle_play(&self) -> Result<()> {
        self.command(Request::TogglePlay).await
    }
    pub async fn next(&self) -> Result<()> {
        self.command(Request::Next).await
    }
    pub async fn previous(&self) -> Result<()> {
        self.command(Request::Previous).await
    }
    pub async fn seek_by(&self, seconds: f64) -> Result<()> {
        self.command(Request::SeekBy { seconds }).await
    }
    pub async fn set_volume(&self, volume: f64) -> Result<()> {
        self.command(Request::SetVolume { volume }).await
    }
    pub async fn toggle_shuffle(&self) -> Result<()> {
        self.command(Request::ToggleShuffle).await
    }
    pub async fn cycle_repeat(&self) -> Result<()> {
        self.command(Request::CycleRepeat).await
    }
    pub async fn play_song(&self, id: &str) -> Result<()> {
        self.command(Request::PlaySong { id: id.into() }).await
    }
    pub async fn play_songs(&self, ids: &[String], start: usize) -> Result<()> {
        self.command(Request::PlaySongs { ids: ids.to_vec(), start }).await
    }
    pub async fn play_container(
        &self,
        kind: &str,
        id: &str,
        start: usize,
        ids: &[String],
    ) -> Result<()> {
        let request =
            Request::PlayContainer { kind: kind.into(), id: id.into(), start, ids: ids.to_vec() };
        self.command(request).await
    }
    pub async fn play_queue_index(&self, index: usize) -> Result<()> {
        self.command(Request::PlayQueueIndex { index }).await
    }
    pub async fn search(&self, term: &str, limit: u32) -> Result<Vec<Track>> {
        self.call(Request::Search { term: term.into(), limit }).await
    }
    pub async fn library_playlists(&self) -> Result<Vec<Track>> {
        self.call(Request::LibraryPlaylists).await
    }
    pub async fn library_albums(&self) -> Result<Vec<Track>> {
        self.call(Request::LibraryAlbums).await
    }
    pub async fn library_artists(&self) -> Result<Vec<Track>> {
        self.call(Request::LibraryArtists).await
    }
    pub async fn artist_albums(&self, id: &str) -> Result<Vec<Track>> {
        self.call(Request::ArtistAlbums { id: id.into() }).await
    }
    pub async fn recent_songs(&self) -> Result<Vec<Track>> {
        self.call(Request::RecentSongs).await
    }
    pub async fn tracks_of(&self, kind: &str, id: &str) -> Result<Vec<Track>> {
        self.call(Request::TracksOf { kind: kind.into(), id: id.into() }).await
    }
    pub async fn queue(&self, limit: u32) -> Result<Vec<Track>> {
        self.call(Request::Queue { limit }).await
    }
    pub async fn is_liked(&self, catalog_id: &str) -> Result<bool> {
        self.call(Request::IsLiked { catalog_id: catalog_id.into() }).await
    }
    pub async fn set_liked(&self, catalog_id: &str, liked: bool) -> Result<()> {
        self.command(Request::SetLiked { catalog_id: catalog_id.into(), liked }).await
    }
    pub async fn add_to_playlist(&self, playlist_id: &str, song: &Track) -> Result<()> {
        self.command(Request::AddToPlaylist { playlist_id: playlist_id.into(), song: song.clone() })
            .await
    }
    pub async fn eval(&self, code: &str) -> Result<Value> {
        self.call_with(Request::Eval { code: code.into() }, COMMAND_TIMEOUT).await
    }
}

/// The daemon must run as the same user (defence in depth; the folder is 0700).
fn same_user(stream: &UnixStream) -> Result<()> {
    let peer = stream.peer_cred()?;
    // SAFETY: plain syscall without arguments.
    if peer.uid() != unsafe { libc::geteuid() } {
        bail!("the riff socket belongs to another user; refusing to use it");
    }
    Ok(())
}

/// Starts the reader and writer tasks of a new connection.
fn open(stream: UnixStream, stopped: Arc<AtomicBool>) -> Connection {
    let (read, mut write) = stream.into_split();
    let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel::<String>();
    let pending: Pending = Arc::default();
    let closed = Arc::new(AtomicBool::new(false));

    let writer_closed = closed.clone();
    tokio::spawn(async move {
        while let Some(mut line) = outgoing_rx.recv().await {
            line.push('\n');
            if write.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
        writer_closed.store(true, Ordering::SeqCst);
    });

    let (reader_pending, reader_closed) = (pending.clone(), closed.clone());
    tokio::spawn(async move {
        let mut reader = BufReader::new(read);
        while let Ok(Some(line)) = ipc::read_line(&mut reader).await {
            let Ok(reply) = serde_json::from_str::<Reply>(&line) else { continue };
            if reply.event.as_deref() == Some("shutdown") {
                stopped.store(true, Ordering::SeqCst);
                continue;
            }
            if let Some(id) = reply.id
                && let Some(waiter) = lock(&reader_pending).remove(&id)
            {
                let _ = waiter.send(reply);
            }
        }
        reader_closed.store(true, Ordering::SeqCst);
        lock(&reader_pending).clear(); // every waiting call fails at once
    });

    Connection { outgoing, pending, closed }
}

/// This program's path, also after it was replaced by an update while running.
fn own_path() -> Result<PathBuf> {
    let path = std::env::current_exe()?;
    let text = path.to_string_lossy();
    Ok(match text.strip_suffix(" (deleted)") {
        Some(original) => PathBuf::from(original),
        None => path,
    })
}

/// Starts `riff daemon` in the background and connects to it.
async fn start_daemon() -> Result<UnixStream> {
    let mut command = tokio::process::Command::new(own_path()?);
    command.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe. A new session: the daemon has no
    // terminal, so closing the terminal does not stop the music.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("could not start the riff daemon")?;
    let pid = child.id();
    // Wait for it in the background, so it never stays a zombie of this process.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });

    let started = Instant::now();
    loop {
        if let Ok(stream) = UnixStream::connect(config::socket_path()).await {
            return Ok(stream);
        }
        if started.elapsed() > DAEMON_START_TIMEOUT {
            bail!(
                "the riff daemon (pid {}) did not start; see {}",
                pid.map_or("?".into(), |p| p.to_string()),
                config::log_file().display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
