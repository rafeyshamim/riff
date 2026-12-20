//! App state and keyboard handling (the "brain" of the TUI).
//!
//! Flow of one key press:
//!
//! ```text
//! key ──▶ App::on_key ──▶ spawn a task (player.rs) ──▶ browser
//!                                     │
//! screen ◀── ui.rs ◀── App ◀── AppEvent (result / new state) ◀─┘
//! ```
//!
//! Slow work (searching, loading playlists, lyrics) never blocks the screen:
//! it runs in a background task and reports back with an [`AppEvent`].

use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use image::DynamicImage;
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    widgets::ListState,
};
use ratatui_image::{picker::Picker, protocol::StatefulProtocol};
use tokio::sync::mpsc;

use crate::{
    cache,
    client::Remote,
    config,
    lyrics::{self, Lyrics},
    pet::{Pet, PetEvent, PetView},
    player::{self, PlayerState, Track},
    settings::{Action, Settings},
};

/// How much one key press changes volume (5 %) and position (10 s).
const VOLUME_STEP: f64 = 0.05;
const SEEK_STEP: f64 = 10.0;

/// Album art limits: download size and picture size. Apple's art is about
/// 100 kB; the limits only stop a broken answer from filling the memory.
const MAX_ARTWORK_BYTES: usize = 10 * 1024 * 1024;
const MAX_ARTWORK_PIXELS: u32 = 4096;
const MAX_ARTWORK_MEMORY: u64 = 128 * 1024 * 1024;

/// The library is loaded again in the background this often while riff is open.
const PREFETCH_EVERY: Duration = Duration::from_secs(15 * 60);
/// Playlists whose songs are loaded ahead of time (the first ones in the sidebar).
const PREFETCH_PLAYLISTS: usize = 20;
/// Requests at once while loading ahead (gentle on Apple's servers).
const PREFETCH_PARALLEL: usize = 3;
/// Changed caches are written to disk at most this often.
const CACHE_SAVE_EVERY: Duration = Duration::from_secs(3);

/// How many earlier searches are kept (↑/↓ in the search box).
const SEARCH_HISTORY_MAX: usize = 50;

/// Lyrics: `[` / `]` move the timing by this much (seconds).
const LYRICS_OFFSET_STEP: f64 = 0.5;
/// After J/K scrolling synced lyrics, follow the song again after this long.
const LYRICS_SCROLL_HOLD: Duration = Duration::from_secs(5);

/// Fixed sidebar entries before your playlists start (see `SIDEBAR_NAMES`).
const SIDEBAR_SEARCH: usize = 0;
const SIDEBAR_QUEUE: usize = 1;
const SIDEBAR_RECENT: usize = 2;
const SIDEBAR_ALBUMS: usize = 3;
const SIDEBAR_ARTISTS: usize = 4;
const SIDEBAR_FIXED: usize = 5;
const SIDEBAR_NAMES: [&str; SIDEBAR_FIXED] =
    ["Search", "Queue", "Recently Played", "Albums", "Artists"];

/// Messages from background tasks to the app.
pub enum AppEvent {
    /// New player snapshot (or why it could not be read).
    State(Result<PlayerState, String>),
    /// Your library playlists finished loading.
    Playlists(Result<Vec<Track>, String>),
    /// A list (search results, queue, album, playlist) finished loading.
    List { request: ListRequest, result: Result<Vec<Track>, String> },
    /// Lyrics for the song with this id (`None` = not found). `complete`:
    /// the lookup worked (a network error is not remembered as "no lyrics").
    Lyrics { item_id: String, lyrics: Option<Lyrics>, complete: bool },
    /// A list loaded ahead of time, for the cache (`key` as in `list_key`).
    Prefetched { key: String, source: ListSource, items: Vec<Track> },
    /// Album art downloaded from `url` (`None` = failed).
    Artwork { url: String, image: Option<DynamicImage> },
    /// A short message for the footer, for example an error.
    Status(String),
    /// Whether the song `catalog_id` is liked (`None` = could not check).
    Liked { catalog_id: String, liked: Option<bool> },
    /// Reload the middle list if it still shows this source.
    Reload(ListSource),
}

/// Where the items of the middle list come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListSource {
    Empty,
    Search,
    Queue,
    /// Songs you played lately; Enter plays them from the selected one.
    Recent,
    /// Your library albums / artists, and the albums of one library artist.
    Albums,
    Artists,
    ArtistAlbums {
        id: String,
    },
    /// An album or playlist; Enter plays it starting at the selected song.
    Container {
        kind: String,
        id: String,
    },
}

/// A list that is being loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRequest {
    pub title: String,
    pub source: ListSource,
    /// `true` opens it "inside" the current list (h/Backspace goes back).
    pub nested: bool,
    /// Reloads the list on screen: keeps the cursor and the way back.
    pub refresh: bool,
}

/// The middle list.
#[derive(Debug, Clone)]
pub struct ListView {
    pub title: String,
    pub source: ListSource,
    pub items: Vec<Track>,
    pub state: ListState,
}

impl ListView {
    fn new(title: impl Into<String>, source: ListSource, items: Vec<Track>) -> Self {
        let mut state = ListState::default();
        if !items.is_empty() {
            state.select(Some(0));
        }
        Self { title: title.into(), source, items, state }
    }
}

/// Which panel the arrow keys move in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    List,
}

/// The "add to playlist" popup (`a`).
pub struct PlaylistPicker {
    pub song: Track,
    /// Your playlists that can take songs.
    pub playlists: Vec<Track>,
    pub state: ListState,
}

/// How riff was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quit {
    /// `q`: stop the music and close the hidden browser.
    Stop,
    /// `d`: close riff only; music keeps playing.
    Detach,
}

/// Everything the screen shows.
pub struct App {
    player: Arc<Remote>,
    http: reqwest::Client,
    events: mpsc::UnboundedSender<AppEvent>,

    pub state: PlayerState,
    /// When `state` arrived, to move the progress bar smoothly between updates.
    pub state_at: Instant,
    /// Why the player cannot be reached (shown in the player box).
    pub connection_error: Option<String>,
    pub got_state: bool,

    pub playlists: Vec<Track>,
    playlists_requested: bool,
    pub sidebar: ListState,
    pub focus: Focus,

    pub view: ListView,
    /// Lists we came from (for going back).
    history: Vec<ListView>,
    /// Last search results, shown again when "Search" is opened.
    last_search: Option<ListView>,
    /// The list being loaded right now; older answers are ignored.
    pending: Option<ListRequest>,

    /// `Some(text)` while typing a search.
    pub input: Option<String>,
    /// Earlier searches, oldest first (saved in `config::search_history_file`).
    search_history: Vec<String>,
    /// ↑/↓ position in `search_history` while typing (`None` = own text).
    history_pos: Option<usize>,
    /// Where the history is saved (`None` in tests: nothing is written).
    history_file: Option<std::path::PathBuf>,

    /// Colors, keys, limits from `~/.config/riff/config.toml`.
    pub settings: Settings,
    pub lyrics: Option<Lyrics>,
    /// Song id the lyrics belong to (or are being loaded for).
    lyrics_item: String,
    pub lyrics_loading: bool,
    /// J/K: lines scrolled away from the current line, and when.
    lyrics_scroll: isize,
    lyrics_scroll_at: Instant,
    /// `[` / `]`: seconds added to the song position when picking the line.
    pub lyrics_offset: f64,

    /// Is the playing song liked? (`None` = unknown / not checked yet.)
    pub liked: Option<bool>,
    /// Catalog id `liked` belongs to.
    liked_id: String,
    /// `Some` while the "add to playlist" popup is open.
    pub picker_popup: Option<PlaylistPicker>,

    /// Lists and lyrics remembered on disk (see cache.rs).
    lists: cache::Lists,
    lyrics_cache: cache::LyricsStore,
    last_cache_save: Instant,
    /// When the library was last loaded ahead of time (`None` = not yet).
    prefetched_at: Option<Instant>,
    /// Song whose follower (next in the queue) was already loaded ahead.
    lookahead_for: String,
    /// The pet in the sidebar (`None` without `[pet] name`).
    pub pet: Option<Pet>,
    /// "Starting …" message while a chosen song loads (see `show_starting`).
    starting: Option<(String, Instant)>,
    starting_title: String,

    /// Draws images in the terminal (kitty, sixel, … or colored blocks).
    picker: Picker,
    /// The current album art, ready to draw.
    pub artwork: Option<StatefulProtocol>,
    /// URL of the album art shown (or being downloaded).
    artwork_url: String,

    status: Option<(String, Instant)>,
    pub show_help: bool,
    pub quit: Option<Quit>,
}

impl App {
    pub fn new(
        player: Arc<Remote>,
        http: reqwest::Client,
        events: mpsc::UnboundedSender<AppEvent>,
        picker: Picker,
        settings: Settings,
    ) -> Self {
        let mut sidebar = ListState::default();
        sidebar.select(Some(SIDEBAR_SEARCH));
        let pet = settings.pet.as_ref().map(|pet| Pet::new(pet, Instant::now()));
        let mut lists = cache::load_lists();
        // The sidebar shows your playlists at once, before Apple answers.
        let playlists = lists.get(PLAYLISTS_KEY).unwrap_or_default();
        Self {
            player,
            http,
            events,
            state: PlayerState::default(),
            state_at: Instant::now(),
            connection_error: None,
            got_state: false,
            playlists,
            playlists_requested: false,
            sidebar,
            focus: Focus::Sidebar,
            view: ListView::new("Press / to search", ListSource::Empty, Vec::new()),
            history: Vec::new(),
            last_search: None,
            pending: None,
            input: None,
            search_history: load_search_history(),
            history_pos: None,
            history_file: Some(config::search_history_file()),
            settings,
            lyrics: None,
            lyrics_item: String::new(),
            lyrics_loading: false,
            lyrics_scroll: 0,
            lyrics_scroll_at: Instant::now(),
            lyrics_offset: 0.0,
            liked: None,
            liked_id: String::new(),
            picker_popup: None,
            lists,
            lyrics_cache: cache::load_lyrics(),
            last_cache_save: Instant::now(),
            prefetched_at: None,
            lookahead_for: String::new(),
            starting: None,
            pet,
            starting_title: String::new(),
            picker,
            artwork: None,
            artwork_url: String::new(),
            status: None,
            show_help: false,
            quit: None,
        }
    }

    // ── Helpers ──────────────────────────────────────────────────────────────

    /// Current position, moved forward by the time since the last update.
    pub fn position(&self) -> f64 {
        let mut position = self.state.position;
        if self.state.playing {
            position += self.state_at.elapsed().as_secs_f64();
        }
        if self.state.duration > 0.0 { position.min(self.state.duration) } else { position }
    }

    /// Footer message, if one was set in the last 4 seconds; otherwise
    /// "Starting …" while a chosen song is still loading (up to 20 s).
    pub fn status(&self) -> Option<&str> {
        self.status
            .as_ref()
            .filter(|(_, at)| at.elapsed().as_secs() < 4)
            .or(self.starting.as_ref().filter(|(_, at)| at.elapsed().as_secs() < 20))
            .map(|(text, _)| text.as_str())
    }

    /// Moves the pet on (mood, random moves) and returns what to draw.
    pub fn pet_view(&mut self) -> Option<PetView<'_>> {
        let singing = self.state.playing && self.lyrics.as_ref().is_some_and(|l| l.synced);
        let playing = self.state.playing;
        let pet = self.pet.as_mut()?;
        let now = Instant::now();
        pet.tick(playing, singing, crate::pet::local_hour(), now);
        Some(pet.view(now))
    }

    /// Shows "Starting <title>…" until the song really plays (Apple needs a
    /// few seconds to load it), so a key press always gets an answer at once.
    fn show_starting(&mut self, title: &str) {
        let text = if title.is_empty() {
            "Starting…".to_string()
        } else {
            format!("Starting “{title}”…")
        };
        self.starting = Some((text, Instant::now()));
        self.starting_title = title.to_string();
    }

    fn set_status(&mut self, text: impl Into<String>) {
        self.status = Some((text.into(), Instant::now()));
    }

    /// Lines the lyrics are scrolled by J/K (0 = follow the song).
    /// Synced lyrics follow the song again a few seconds after the last key.
    pub fn lyrics_scroll(&self) -> isize {
        let synced = self.lyrics.as_ref().is_some_and(|l| l.synced);
        if synced && self.lyrics_scroll_at.elapsed() > LYRICS_SCROLL_HOLD {
            0
        } else {
            self.lyrics_scroll
        }
    }

    /// Names shown in the sidebar, in order.
    pub fn sidebar_entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = SIDEBAR_NAMES.iter().map(|name| name.to_string()).collect();
        entries.extend(self.playlists.iter().map(|p| p.title.clone()));
        entries
    }

    /// Runs a player command in the background; errors go to the footer.
    fn command<F, Fut>(&self, run: F)
    where
        F: FnOnce(Arc<Remote>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send,
    {
        let player = self.player.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            if let Err(error) = run(player).await {
                let _ = events.send(AppEvent::Status(format!("Error: {error}")));
            }
        });
    }

    /// Opens a list: from the cache at once if it is there (then a fresh copy
    /// is loaded quietly in the background), else loads it first.
    fn load_list(&mut self, request: ListRequest) {
        if !request.refresh
            && let Some(key) = list_key(&request)
            && let Some(items) = self.lists.get(&key)
        {
            self.status = None;
            self.show_list(&request, items);
            self.fetch_list(ListRequest { refresh: true, nested: false, ..request });
            return;
        }
        if !request.refresh {
            self.set_status(format!("Loading {}…", request.title));
        }
        self.fetch_list(request);
    }

    /// Loads a list from Apple in the background (see [`AppEvent::List`]).
    fn fetch_list(&mut self, request: ListRequest) {
        self.pending = Some(request.clone());
        let player = self.player.clone();
        let events = self.events.clone();
        let (search_limit, queue_limit) = (self.settings.search_results, self.settings.queue_limit);
        tokio::spawn(async move {
            let result =
                fetch_source(&player, &request.source, &request.title, search_limit, queue_limit)
                    .await
                    .map_err(|e| e.to_string());
            let _ = events.send(AppEvent::List { request, result });
        });
    }

    /// Loads your library ahead of time, so every list opens instantly:
    /// Recently Played, Albums, Artists and the songs of your playlists.
    /// Runs in the background, a few requests at a time.
    fn prefetch_library(&mut self) {
        self.prefetched_at = Some(Instant::now());
        let (player, events) = (self.player.clone(), self.events.clone());
        let playlists: Vec<Track> =
            self.playlists.iter().take(PREFETCH_PLAYLISTS).cloned().collect();
        tokio::spawn(async move {
            let mut sources = vec![
                ("Recently Played".to_string(), ListSource::Recent),
                ("Albums".to_string(), ListSource::Albums),
                ("Artists".to_string(), ListSource::Artists),
            ];
            sources.extend(
                playlists
                    .into_iter()
                    .map(|p| (p.title, ListSource::Container { kind: p.kind, id: p.id })),
            );
            for chunk in sources.chunks(PREFETCH_PARALLEL) {
                let loads = chunk.iter().map(|(title, source)| {
                    let player = player.clone();
                    async move { (title, source, fetch_source(&player, source, title, 0, 0).await) }
                });
                for (title, source, result) in futures_util::future::join_all(loads).await {
                    let Ok(items) = result else { continue }; // tried again next time
                    let request = ListRequest {
                        title: title.clone(),
                        source: source.clone(),
                        nested: false,
                        refresh: true,
                    };
                    if let Some(key) = list_key(&request) {
                        let event = AppEvent::Prefetched { key, source: source.clone(), items };
                        if events.send(event).is_err() {
                            return; // riff is closing
                        }
                    }
                }
            }
        });
    }

    /// Loads lyrics and album art of the next song in the queue ahead of time,
    /// so they appear at once when it starts.
    fn prefetch_next_song(&mut self) {
        let position = self.state.queue_position;
        if position < 0 || self.lookahead_for == self.state.item_id {
            return;
        }
        self.lookahead_for = self.state.item_id.clone();
        let (player, http, events) = (self.player.clone(), self.http.clone(), self.events.clone());
        let (prefer_latin, art_size) = (self.settings.prefer_latin, self.settings.artwork_size);
        tokio::spawn(async move {
            let Ok(queue) = player.queue(position as u32 + 2).await else { return };
            let Some(next) = queue.get(position as usize + 1) else { return };
            if let Some(url) = player::sized_artwork(&next.artwork, art_size)
                && !cache::art_path(&url).exists()
                && let Ok(response) = http.get(&url).send().await.and_then(|r| r.error_for_status())
                && let Ok(bytes) = lyrics::read_limited(response, MAX_ARTWORK_BYTES).await
            {
                // Only real pictures are kept; decoding stays off the async threads.
                let _ = tokio::task::spawn_blocking(move || {
                    if decode_artwork(&bytes).is_some() {
                        cache::save_art(&url, &bytes);
                    }
                })
                .await;
            }
            let found = lyrics::fetch(
                &http,
                &next.title,
                &next.subtitle,
                &next.album,
                next.duration,
                prefer_latin,
            )
            .await;
            if let Ok(lyrics) = found {
                let _ = events.send(AppEvent::Lyrics {
                    item_id: next.id.clone(),
                    lyrics,
                    complete: true,
                });
            }
        });
    }

    /// Writes changed caches to disk (at most every few seconds, off the UI
    /// thread). `now`: right away, and wait for it (when riff closes).
    pub fn save_caches(&mut self, now: bool) {
        if !now && self.last_cache_save.elapsed() < CACHE_SAVE_EVERY {
            return;
        }
        let snapshots: Vec<_> = [self.lists.take_snapshot(), self.lyrics_cache.take_snapshot()]
            .into_iter()
            .flatten()
            .collect();
        if snapshots.is_empty() {
            return;
        }
        self.last_cache_save = Instant::now();
        let write = move || {
            for (path, bytes) in snapshots {
                cache::write_private(&path, &bytes);
            }
        };
        if now {
            write();
        } else {
            tokio::task::spawn_blocking(write);
        }
    }

    fn load_playlists(&mut self) {
        self.playlists_requested = true;
        let player = self.player.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = player.library_playlists().await.map_err(|e| e.to_string());
            let _ = events.send(AppEvent::Playlists(result));
        });
    }

    fn load_lyrics(&mut self) {
        self.lyrics_item = self.state.item_id.clone();
        self.lyrics = None;
        self.lyrics_loading = true;
        self.lyrics_scroll = 0;
        self.lyrics_offset = 0.0;
        // Seen before (or loaded ahead): show at once.
        if let Some(cached) = self.lyrics_cache.get(&self.lyrics_item) {
            self.lyrics = cached;
            self.lyrics_loading = false;
            return;
        }
        let (http, events, state) = (self.http.clone(), self.events.clone(), self.state.clone());
        let prefer_latin = self.settings.prefer_latin;
        tokio::spawn(async move {
            let lyrics = lyrics::fetch(
                &http,
                &state.title,
                &state.artist,
                &state.album,
                state.duration,
                prefer_latin,
            )
            .await;
            let complete = lyrics.is_ok();
            let lyrics = lyrics.ok().flatten();
            let _ = events.send(AppEvent::Lyrics { item_id: state.item_id, lyrics, complete });
        });
    }

    /// Checks in the background whether the playing song is liked.
    fn load_liked(&mut self) {
        self.liked_id = self.state.catalog_id.clone();
        self.liked = None;
        if self.liked_id.is_empty() {
            return;
        }
        let (player, events, catalog_id) =
            (self.player.clone(), self.events.clone(), self.liked_id.clone());
        tokio::spawn(async move {
            let liked = player.is_liked(&catalog_id).await.ok();
            let _ = events.send(AppEvent::Liked { catalog_id, liked });
        });
    }

    /// Loads album art in the background: from the disk cache (milliseconds)
    /// or downloaded (then saved for next time).
    fn load_artwork(&mut self, url: String) {
        self.artwork_url = url.clone();
        let (http, events) = (self.http.clone(), self.events.clone());
        tokio::spawn(async move {
            let path = cache::art_path(&url);
            let cached = tokio::task::spawn_blocking(move || {
                let bytes = std::fs::read(&path).ok()?;
                // Mark as recently used, so the cache keeps it.
                let _ = std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .and_then(|file| file.set_modified(std::time::SystemTime::now()));
                decode_artwork(&bytes)
            })
            .await
            .ok()
            .flatten();
            if let Some(image) = cached {
                let _ = events.send(AppEvent::Artwork { url, image: Some(image) });
                return;
            }
            let bytes = match http.get(&url).send().await.and_then(|r| r.error_for_status()) {
                Ok(response) => lyrics::read_limited(response, MAX_ARTWORK_BYTES).await.ok(),
                Err(_) => None,
            };
            // Decoding a JPEG takes a few milliseconds: keep it off the async threads.
            let image = match bytes {
                Some(bytes) => {
                    let url = url.clone();
                    tokio::task::spawn_blocking(move || {
                        let image = decode_artwork(&bytes);
                        if image.is_some() {
                            cache::save_art(&url, &bytes);
                        }
                        image
                    })
                    .await
                    .ok()
                    .flatten()
                }
                None => None,
            };
            let _ = events.send(AppEvent::Artwork { url, image });
        });
    }

    /// Size of one terminal cell in pixels (width, height), used to keep art square.
    pub fn cell_size(&self) -> (u16, u16) {
        let size = self.picker.font_size();
        (size.width.max(1), size.height.max(1))
    }

    // ── Events from background tasks ─────────────────────────────────────────

    pub fn on_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::State(Ok(state)) => self.on_state(state),
            AppEvent::State(Err(error)) => {
                if let Some(pet) = &mut self.pet {
                    pet.event(PetEvent::Error, Instant::now());
                }
                self.got_state = true;
                self.connection_error = Some(error);
            }
            AppEvent::Playlists(Ok(playlists)) => {
                self.lists.put(PLAYLISTS_KEY.into(), playlists.clone());
                // Keep the sidebar cursor on the same entry if possible.
                self.playlists = playlists;
                let max = SIDEBAR_FIXED + self.playlists.len();
                if self.sidebar.selected().is_some_and(|i| i >= max) {
                    self.sidebar.select(Some(max - 1));
                }
                let due = self.prefetched_at.is_none_or(|at| at.elapsed() > PREFETCH_EVERY);
                if due {
                    self.prefetch_library();
                }
            }
            AppEvent::Playlists(Err(error)) => {
                // Try again on the next update.
                self.playlists_requested = false;
                self.set_status(format!("Could not load playlists: {error}"));
            }
            AppEvent::List { request, result } => self.on_list(request, result),
            AppEvent::Lyrics { item_id, lyrics, complete } => {
                if complete && !item_id.is_empty() {
                    self.lyrics_cache.put(item_id.clone(), lyrics.clone());
                }
                if item_id == self.lyrics_item {
                    self.lyrics = lyrics;
                    self.lyrics_loading = false;
                }
            }
            AppEvent::Prefetched { key, source, items } => {
                if cache::cacheable(&items) {
                    self.lists.put(key, items.clone());
                }
                // The list on screen gets the fresh copy too (cursor stays).
                if self.view.source == source && self.pending.is_none() && self.view.items != items
                {
                    let request = ListRequest {
                        title: self.view.title.clone(),
                        source,
                        nested: false,
                        refresh: true,
                    };
                    self.show_list(&request, items);
                }
            }
            AppEvent::Artwork { url, image } => {
                if url == self.artwork_url {
                    self.artwork = image.map(|image| self.picker.new_resize_protocol(image));
                }
            }
            AppEvent::Status(text) => {
                self.starting = None; // an error ends the wait
                self.set_status(text)
            }
            AppEvent::Reload(source) => {
                if self.view.source == source && self.pending.is_none() {
                    self.reload_view();
                }
            }
            AppEvent::Liked { catalog_id, liked } => {
                if catalog_id == self.liked_id {
                    self.liked = liked;
                }
            }
        }
    }

    fn on_state(&mut self, state: PlayerState) {
        let song_changed = state.item_id != self.state.item_id;
        self.got_state = true;
        self.connection_error = None;
        if let Some(pet) = &mut self.pet {
            pet.observe(&self.state, &state, Instant::now());
        }
        self.state = state;
        self.state_at = Instant::now();
        // The chosen song plays now (or the song changed, which a play request
        // causes; titles in lists can differ slightly): the message is done.
        if self.starting.is_some()
            && self.state.playing
            && self.state.position > 0.0
            && (self.state.title == self.starting_title || song_changed)
        {
            self.starting = None;
        }

        // Playlists first; when they arrive the rest of the library is loaded
        // ahead (and again every 15 minutes).
        let refresh_due = self.prefetched_at.is_some_and(|at| at.elapsed() > PREFETCH_EVERY);
        if self.state.authorized && (!self.playlists_requested || refresh_due) {
            self.load_playlists();
        }
        if self.state.authorized && !self.state.item_id.is_empty() {
            self.prefetch_next_song();
        }
        // Wait until the title is known; it can arrive a moment after the id.
        if !self.state.item_id.is_empty()
            && !self.state.title.is_empty()
            && self.state.item_id != self.lyrics_item
        {
            self.load_lyrics();
        }
        if self.state.authorized && self.state.catalog_id != self.liked_id {
            self.load_liked();
        }
        match self.state.artwork_url(self.settings.artwork_size) {
            Some(url) if url != self.artwork_url => self.load_artwork(url),
            None if song_changed => {
                self.artwork = None;
                self.artwork_url.clear();
            }
            _ => {}
        }
        if song_changed && self.view.source == ListSource::Queue && self.pending.is_none() {
            self.load_list(ListRequest {
                title: "Queue".into(),
                source: ListSource::Queue,
                nested: false,
                refresh: true,
            });
        }
    }

    fn on_list(&mut self, request: ListRequest, result: Result<Vec<Track>, String>) {
        // Remember every good answer, even one the user no longer waits for.
        if let Ok(items) = &result
            && let Some(key) = list_key(&request)
            && cache::cacheable(items)
        {
            self.lists.put(key, items.clone());
        }
        if self.pending.as_ref() != Some(&request) {
            return; // An older request; the user already asked for something else.
        }
        self.pending = None;
        if request.refresh && self.view.source != request.source {
            return; // The user went to another list while it was reloading.
        }
        match result {
            // A quiet refresh with nothing new: leave the screen alone.
            Ok(items) if request.refresh && items == self.view.items => {}
            Ok(items) => {
                if !request.refresh {
                    self.status = None;
                }
                self.show_list(&request, items);
            }
            // The saved copy stays on screen; say why it may be old.
            Err(error) if request.refresh => {
                self.set_status(format!("Showing the saved list (could not refresh: {error})"))
            }
            Err(error) => self.set_status(format!("Error: {error}")),
        }
    }

    /// Puts a loaded (or cached) list on screen.
    fn show_list(&mut self, request: &ListRequest, items: Vec<Track>) {
        // Keep the cursor position when only refreshing the same list.
        let keep = (self.view.source == request.source && !request.nested)
            .then(|| self.view.state.selected())
            .flatten()
            .filter(|&index| index < items.len());
        let title = match request.source {
            ListSource::Search => format!("Search: {}", request.title),
            _ => request.title.clone(),
        };
        let mut view = ListView::new(title, request.source.clone(), items);
        if keep.is_some() {
            view.state.select(keep);
        }
        if request.refresh {
            self.view = view;
        } else if request.nested {
            self.history.push(std::mem::replace(&mut self.view, view));
        } else {
            self.history.clear();
            self.view = view;
        }
        if request.source == ListSource::Search {
            self.last_search = Some(self.view.clone());
        }
        if !request.refresh {
            self.focus = Focus::List; // A reload does not move the focus.
        }
    }

    // ── Keyboard ─────────────────────────────────────────────────────────────

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = Some(Quit::Stop);
            return;
        }
        if self.input.is_some() {
            self.on_search_key(key);
            return;
        }
        if self.show_help {
            self.show_help = false; // Any key closes the help window.
            return;
        }
        if self.picker_popup.is_some() {
            self.on_picker_key(key);
            return;
        }

        // Which key does what comes from the settings (`[keys]`).
        let Some(action) = self.settings.keys.action(key.code) else { return };
        match action {
            Action::Quit => self.quit = Some(Quit::Stop),
            Action::Detach => self.quit = Some(Quit::Detach),
            Action::Help => self.show_help = true,

            // Playback
            Action::PlayPause => self.command(|p| async move { p.toggle_play().await }),
            Action::Next => self.command(|p| async move { p.next().await }),
            Action::Previous => self.command(|p| async move { p.previous().await }),
            Action::SeekForward => self.command(|p| async move { p.seek_by(SEEK_STEP).await }),
            Action::SeekBack => self.command(|p| async move { p.seek_by(-SEEK_STEP).await }),
            Action::VolumeUp => self.change_volume(VOLUME_STEP),
            Action::VolumeDown => self.change_volume(-VOLUME_STEP),
            Action::Shuffle => self.command(|p| async move { p.toggle_shuffle().await }),
            Action::Repeat => self.command(|p| async move { p.cycle_repeat().await }),

            // Your library
            Action::Like => self.toggle_like(),
            Action::Pet => {
                if let Some(pet) = &mut self.pet {
                    pet.event(PetEvent::Petted, Instant::now());
                }
            }
            Action::AddToPlaylist => self.open_picker(),

            // Lyrics
            Action::LyricsDown => self.scroll_lyrics(1),
            Action::LyricsUp => self.scroll_lyrics(-1),
            Action::LyricsLater => self.lyrics_offset += LYRICS_OFFSET_STEP,
            Action::LyricsEarlier => self.lyrics_offset -= LYRICS_OFFSET_STEP,

            // Navigation
            Action::Search => self.open_search(),
            Action::SwitchPanel => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::List,
                    Focus::List => Focus::Sidebar,
                }
            }
            Action::Down => self.move_cursor(1),
            Action::Up => self.move_cursor(-1),
            Action::Top => self.move_cursor(isize::MIN),
            Action::Bottom => self.move_cursor(isize::MAX),
            Action::Open => self.activate(),
            Action::Back => self.back(),
            Action::Refresh => self.refresh(),
        }
    }

    /// Opens the search box (empty; ↑ brings back earlier searches).
    fn open_search(&mut self) {
        self.input = Some(String::new());
        self.history_pos = None;
    }

    /// ↑ (`older = true`) / ↓ in the search box: walk through earlier searches.
    fn browse_history(&mut self, older: bool) {
        let len = self.search_history.len();
        if len == 0 {
            return;
        }
        self.history_pos = match (self.history_pos, older) {
            (None, true) => Some(len - 1),
            (None, false) => None,
            (Some(pos), true) => Some(pos.saturating_sub(1)),
            (Some(pos), false) if pos + 1 < len => Some(pos + 1),
            (Some(_), false) => None, // past the newest: empty box again
        };
        self.input =
            Some(self.history_pos.map(|pos| self.search_history[pos].clone()).unwrap_or_default());
    }

    /// Remembers a search (newest last, no duplicates) and saves the list.
    fn remember_search(&mut self, term: &str) {
        self.search_history.retain(|old| old != term);
        self.search_history.push(term.to_string());
        let extra = self.search_history.len().saturating_sub(SEARCH_HISTORY_MAX);
        self.search_history.drain(..extra);
        // Losing the history is not worth an error message.
        if let Some(path) = &self.history_file {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, self.search_history.join("\n") + "\n");
        }
    }

    /// Keys while the search box is open.
    fn on_search_key(&mut self, key: KeyEvent) {
        let Some(input) = self.input.as_mut() else { return };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Up => self.browse_history(true),
            KeyCode::Down => self.browse_history(false),
            KeyCode::Enter => {
                let term = input.trim().to_string();
                self.input = None;
                if !term.is_empty() {
                    self.remember_search(&term);
                    self.sidebar.select(Some(SIDEBAR_SEARCH));
                    self.load_list(ListRequest {
                        title: term,
                        source: ListSource::Search,
                        nested: false,
                        refresh: false,
                    });
                }
            }
            KeyCode::Backspace => {
                input.pop();
            }
            // Ctrl+U clears the box (like in a shell).
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => input.clear(),
            KeyCode::Char(c) => input.push(c),
            _ => {}
        }
    }

    /// The song `L` / `a` act on: the selected song in the list, or else the
    /// playing song.
    fn target_song(&self) -> Option<Track> {
        if self.focus == Focus::List
            && let Some(track) = self.view.state.selected().and_then(|i| self.view.items.get(i))
            && track.is_song()
        {
            return Some(track.clone());
        }
        (!self.state.title.is_empty()).then(|| Track {
            id: self.state.item_id.clone(),
            kind: "songs".into(),
            title: self.state.title.clone(),
            subtitle: self.state.artist.clone(),
            duration: self.state.duration,
            catalog_id: self.state.catalog_id.clone(),
            ..Track::default()
        })
    }

    /// `L`: like / un-like a song (Apple's "favorite").
    fn toggle_like(&mut self) {
        let Some(song) = self.target_song() else {
            self.set_status("Nothing to like");
            return;
        };
        if song.catalog_id.is_empty() {
            self.set_status("This song is not in the Apple Music catalog; it cannot be liked");
            return;
        }
        let is_current = song.catalog_id == self.state.catalog_id;
        if is_current && self.liked.is_none() {
            self.set_status("Still checking if this song is liked…");
            return;
        }
        let known = is_current.then_some(self.liked).flatten();
        if known != Some(true)
            && let Some(pet) = &mut self.pet
        {
            pet.event(PetEvent::Liked, Instant::now());
        }
        if is_current {
            self.liked = known.map(|liked| !liked); // Show it at once.
        }
        let events = self.events.clone();
        self.command(move |p| async move {
            let liked = match known {
                Some(liked) => liked,
                None => p.is_liked(&song.catalog_id).await?,
            };
            p.set_liked(&song.catalog_id, !liked).await?;
            let text = if liked { "Removed like:" } else { "♥ Liked:" };
            let _ = events.send(AppEvent::Status(format!("{text} {}", song.title)));
            let _ = events
                .send(AppEvent::Liked { catalog_id: song.catalog_id.clone(), liked: Some(!liked) });
            Ok(())
        });
    }

    /// `a`: open the "add to playlist" popup.
    fn open_picker(&mut self) {
        let Some(song) = self.target_song() else {
            self.set_status("Select or play a song first");
            return;
        };
        let playlists: Vec<Track> = self.playlists.iter().filter(|p| p.editable).cloned().collect();
        if playlists.is_empty() {
            self.set_status("No playlist you can add songs to (or playlists still loading)");
            return;
        }
        let mut state = ListState::default();
        state.select(Some(0));
        self.picker_popup = Some(PlaylistPicker { song, playlists, state });
    }

    /// Keys while the "add to playlist" popup is open.
    fn on_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker_popup.as_mut() else { return };
        let len = picker.playlists.len() as isize;
        let current = picker.state.selected().unwrap_or(0) as isize;
        // Esc / Enter always work; the rest follows your keys.
        let action = match key.code {
            KeyCode::Esc => Some(Action::Back),
            KeyCode::Enter => Some(Action::Open),
            code => self.settings.keys.action(code),
        };
        let step = match action {
            Some(Action::Down) => 1,
            Some(Action::Up) => -1,
            Some(Action::Open) => {
                let Some(picker) = self.picker_popup.take() else { return };
                let Some(playlist) = picker.playlists.get(current as usize).cloned() else {
                    return;
                };
                self.add_to_playlist(picker.song, playlist);
                return;
            }
            Some(Action::Back | Action::Quit) => {
                self.picker_popup = None;
                return;
            }
            _ => return,
        };
        picker.state.select(Some((current + step).clamp(0, len - 1) as usize));
    }

    fn add_to_playlist(&mut self, song: Track, playlist: Track) {
        self.set_status(format!("Adding {} to {}…", song.title, playlist.title));
        // Reload the playlist if it is the list on screen.
        let showing = self.view.source
            == ListSource::Container { kind: playlist.kind.clone(), id: playlist.id.clone() };
        let events = self.events.clone();
        self.command(move |p| async move {
            p.add_to_playlist(&playlist.id, &song).await?;
            let _ = events
                .send(AppEvent::Status(format!("Added {} to {}", song.title, playlist.title)));
            Ok(())
        });
        if showing {
            // Apple needs a moment before the new song shows up in the list.
            let (events, source) = (self.events.clone(), self.view.source.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let _ = events.send(AppEvent::Reload(source));
            });
        }
    }

    /// `J` / `K`: scroll the lyrics by hand.
    fn scroll_lyrics(&mut self, delta: isize) {
        let Some(lyrics) = &self.lyrics else { return };
        let current = self.lyrics_scroll(); // 0 again if the hold time passed.
        let max = lyrics.lines.len() as isize;
        self.lyrics_scroll = (current + delta).clamp(-max, max);
        self.lyrics_scroll_at = Instant::now();
    }

    fn change_volume(&mut self, step: f64) {
        // Round to whole steps so repeated presses land on 5 %, 10 %, …
        let volume = ((self.state.volume + step) / VOLUME_STEP).round() * VOLUME_STEP;
        let volume = volume.clamp(0.0, 1.0);
        self.state.volume = volume; // Show it immediately.
        self.command(move |p| async move { p.set_volume(volume).await });
    }

    /// Moves the cursor of the focused panel. `isize::MIN`/`MAX` = top/bottom.
    fn move_cursor(&mut self, delta: isize) {
        let (state, len) = match self.focus {
            Focus::Sidebar => (&mut self.sidebar, SIDEBAR_FIXED + self.playlists.len()),
            Focus::List => (&mut self.view.state, self.view.items.len()),
        };
        if len == 0 {
            return;
        }
        let current = state.selected().unwrap_or(0) as isize;
        let next = current.saturating_add(delta).clamp(0, len as isize - 1);
        state.select(Some(next as usize));
    }

    /// Enter / `l`: open the selected entry or play the selected song.
    fn activate(&mut self) {
        match self.focus {
            Focus::Sidebar => self.open_sidebar_entry(),
            Focus::List => self.activate_list_item(),
        }
    }

    fn open_sidebar_entry(&mut self) {
        let index = self.sidebar.selected().unwrap_or(0);
        match index {
            SIDEBAR_SEARCH => match self.last_search.clone() {
                Some(view) => {
                    self.history.clear();
                    self.view = view;
                    self.focus = Focus::List;
                }
                None => self.open_search(),
            },
            SIDEBAR_QUEUE | SIDEBAR_RECENT | SIDEBAR_ALBUMS | SIDEBAR_ARTISTS => {
                let source = match index {
                    SIDEBAR_QUEUE => ListSource::Queue,
                    SIDEBAR_RECENT => ListSource::Recent,
                    SIDEBAR_ALBUMS => ListSource::Albums,
                    _ => ListSource::Artists,
                };
                self.load_list(ListRequest {
                    title: SIDEBAR_NAMES[index].into(),
                    source,
                    nested: false,
                    refresh: false,
                });
            }
            _ => {
                let Some(playlist) = self.playlists.get(index - SIDEBAR_FIXED).cloned() else {
                    return;
                };
                self.load_list(ListRequest {
                    title: playlist.title,
                    source: ListSource::Container { kind: playlist.kind, id: playlist.id },
                    nested: false,
                    refresh: false,
                });
            }
        }
    }

    fn activate_list_item(&mut self) {
        let Some(index) = self.view.state.selected() else { return };
        let Some(item) = self.view.items.get(index).cloned() else { return };
        if item.kind == "songs"
            || !matches!(
                self.view.source,
                ListSource::Search
                    | ListSource::Albums
                    | ListSource::Artists
                    | ListSource::ArtistAlbums { .. }
            )
        {
            self.show_starting(&item.title);
        }
        match self.view.source.clone() {
            ListSource::Queue => {
                self.command(move |p| async move { p.play_queue_index(index).await })
            }
            ListSource::Container { kind, id } => {
                let ids: Vec<String> = self.view.items.iter().map(|t| t.id.clone()).collect();
                self.command(
                    move |p| async move { p.play_container(&kind, &id, index, &ids).await },
                )
            }
            ListSource::Recent => {
                let ids: Vec<String> = self.view.items.iter().map(|t| t.id.clone()).collect();
                self.command(move |p| async move { p.play_songs(&ids, index).await })
            }
            ListSource::Search
            | ListSource::Albums
            | ListSource::Artists
            | ListSource::ArtistAlbums { .. } => self.open_item(item),
            ListSource::Empty => {}
        }
    }

    /// Plays a song, or opens an album / playlist / artist as a nested list.
    fn open_item(&mut self, item: Track) {
        let source = match item.kind.as_str() {
            "songs" => {
                self.command(move |p| async move { p.play_song(&item.id).await });
                return;
            }
            "library-artists" => ListSource::ArtistAlbums { id: item.id },
            _ => ListSource::Container { kind: item.kind, id: item.id },
        };
        self.load_list(ListRequest { title: item.title, source, nested: true, refresh: false });
    }

    /// `h` / Backspace / Esc: previous list, or back to the sidebar.
    fn back(&mut self) {
        if self.focus != Focus::List {
            return;
        }
        match self.history.pop() {
            Some(view) => self.view = view,
            None => self.focus = Focus::Sidebar,
        }
    }

    /// `u`: reload playlists and the current list.
    fn refresh(&mut self) {
        self.load_playlists();
        self.reload_view();
    }

    /// Loads the list on screen again (not search results: they do not change).
    fn reload_view(&mut self) {
        if matches!(self.view.source, ListSource::Search | ListSource::Empty) {
            return;
        }
        // `refresh`: replace it in place, so a nested list keeps its way back.
        self.load_list(ListRequest {
            title: self.view.title.clone(),
            source: self.view.source.clone(),
            nested: false,
            refresh: true,
        });
    }
}

/// Cache key of the sidebar playlists.
const PLAYLISTS_KEY: &str = "playlists";

/// Cache key of a list (`None`: not cached, like the queue, which changes all the time).
fn list_key(request: &ListRequest) -> Option<String> {
    Some(match &request.source {
        ListSource::Empty | ListSource::Queue => return None,
        ListSource::Search => format!("search:{}", request.title.to_lowercase()),
        ListSource::Recent => "recent".into(),
        ListSource::Albums => "albums".into(),
        ListSource::Artists => "artists".into(),
        ListSource::ArtistAlbums { id } => format!("artist:{id}"),
        ListSource::Container { kind, id } => format!("list:{kind}:{id}"),
    })
}

/// Loads the items of one list from the player. `title` is the search term
/// for searches. `0` limits mean "the default".
async fn fetch_source(
    player: &Remote,
    source: &ListSource,
    title: &str,
    search_limit: u32,
    queue_limit: u32,
) -> anyhow::Result<Vec<Track>> {
    match source {
        ListSource::Queue => player.queue(if queue_limit == 0 { 500 } else { queue_limit }).await,
        ListSource::Recent => player.recent_songs().await,
        ListSource::Albums => player.library_albums().await,
        ListSource::Artists => player.library_artists().await,
        ListSource::ArtistAlbums { id } => player.artist_albums(id).await,
        ListSource::Container { kind, id } => player.tracks_of(kind, id).await,
        ListSource::Search => {
            player.search(title, if search_limit == 0 { 20 } else { search_limit }).await
        }
        ListSource::Empty => Ok(Vec::new()),
    }
}

/// Decodes album art with size limits (a huge picture is refused, not loaded).
fn decode_artwork(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader =
        image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_ARTWORK_PIXELS);
    limits.max_image_height = Some(MAX_ARTWORK_PIXELS);
    limits.max_alloc = Some(MAX_ARTWORK_MEMORY);
    reader.limits(limits);
    reader.decode().ok()
}

/// Earlier searches from `config::search_history_file` (empty if none yet).
fn load_search_history() -> Vec<String> {
    let text = std::fs::read_to_string(config::search_history_file()).unwrap_or_default();
    let mut terms: Vec<String> =
        text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    let extra = terms.len().saturating_sub(SEARCH_HISTORY_MAX);
    terms.drain(..extra);
    terms
}

#[cfg(test)]
pub mod tests {
    //! These tests press keys like a user would. They only use keys that do
    //! not talk to the player, so no browser is started.

    use ratatui::crossterm::event::KeyEvent;

    use super::*;

    /// An app with default settings, no saved searches and no files written.
    pub fn test_app(settings: Settings) -> App {
        let (events, _) = mpsc::unbounded_channel();
        // `false`: a test never starts the daemon.
        let player = Arc::new(Remote::new(false));
        let mut app =
            App::new(player, reqwest::Client::new(), events, Picker::halfblocks(), settings);
        app.search_history.clear();
        app.history_file = None;
        // Never the real disk cache in tests.
        app.lists = cache::Store::load(None, 10);
        app.lyrics_cache = cache::Store::load(None, 10);
        app.playlists.clear();
        app
    }

    #[test]
    fn starting_message_stays_until_the_song_plays() {
        let mut app = test_app(Settings::default());
        app.show_starting("Tum Hi Ho");
        assert_eq!(app.status(), Some("Starting “Tum Hi Ho”…"));
        // Still the old song: the message stays.
        let old = PlayerState {
            playing: true,
            position: 1.0,
            title: "Other".into(),
            ..PlayerState::default()
        };
        app.on_state(old);
        assert!(app.status().is_some());
        let new = PlayerState {
            playing: true,
            position: 0.5,
            title: "Tum Hi Ho".into(),
            ..PlayerState::default()
        };
        app.on_state(new);
        assert_eq!(app.status(), None);
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn playlist(name: &str, editable: bool) -> Track {
        Track {
            id: format!("p.{name}"),
            kind: "library-playlists".into(),
            title: name.into(),
            editable,
            ..Track::default()
        }
    }

    #[test]
    fn artwork_decoding_refuses_huge_or_broken_pictures() {
        let encode = |size: u32| {
            let mut bytes = Vec::new();
            image::DynamicImage::new_rgb8(size, size)
                .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
                .unwrap();
            bytes
        };
        assert!(decode_artwork(&encode(64)).is_some());
        assert!(decode_artwork(&encode(MAX_ARTWORK_PIXELS + 1)).is_none());
        assert!(decode_artwork(b"not a picture").is_none());
    }

    #[test]
    fn moves_in_the_sidebar_and_switches_panels() {
        let mut app = test_app(Settings::default());
        app.playlists = vec![playlist("Ishq", true)];
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.sidebar.selected(), Some(SIDEBAR_RECENT));
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.sidebar.selected(), Some(SIDEBAR_FIXED)); // the playlist
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.sidebar.selected(), Some(SIDEBAR_SEARCH));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::List);
        press(&mut app, KeyCode::Char('j')); // empty list: nothing happens
        assert_eq!(app.sidebar_entries()[..SIDEBAR_FIXED], SIDEBAR_NAMES);
    }

    #[test]
    fn custom_keys_replace_the_defaults() {
        let settings = Settings::parse("[keys]\ndown = [\"x\"]\nquit = [\"Q\"]").unwrap();
        let mut app = test_app(settings);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.sidebar.selected(), Some(SIDEBAR_SEARCH));
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.sidebar.selected(), Some(SIDEBAR_QUEUE));
        press(&mut app, KeyCode::Char('q'));
        assert_eq!(app.quit, None);
        press(&mut app, KeyCode::Char('Q'));
        assert_eq!(app.quit, Some(Quit::Stop));
    }

    #[test]
    fn quit_keys() {
        let mut app = test_app(Settings::default());
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.quit, Some(Quit::Detach));
        let mut app = test_app(Settings::default());
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(app.quit, Some(Quit::Stop));
    }

    #[test]
    fn search_box_typing_and_history() {
        let mut app = test_app(Settings::default());
        app.remember_search("arijit");
        app.remember_search("nusrat");
        app.remember_search("arijit"); // moves to the end, no duplicate
        assert_eq!(app.search_history, ["nusrat", "arijit"]);

        press(&mut app, KeyCode::Char('/'));
        assert_eq!(app.input.as_deref(), Some(""));
        press(&mut app, KeyCode::Char('q')); // typed, does not quit
        assert_eq!((app.input.as_deref(), app.quit), (Some("q"), None));
        press(&mut app, KeyCode::Up);
        assert_eq!(app.input.as_deref(), Some("arijit"));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up); // stays at the oldest
        assert_eq!(app.input.as_deref(), Some("nusrat"));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.input.as_deref(), Some("arijit"));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.input.as_deref(), Some("")); // past the newest
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.input, None);
    }

    #[test]
    fn search_history_is_capped() {
        let mut app = test_app(Settings::default());
        for n in 0..SEARCH_HISTORY_MAX + 5 {
            app.remember_search(&format!("term {n}"));
        }
        assert_eq!(app.search_history.len(), SEARCH_HISTORY_MAX);
        assert_eq!(app.search_history[0], "term 5");
    }

    #[test]
    fn help_and_lyrics_offset() {
        let mut app = test_app(Settings::default());
        press(&mut app, KeyCode::Char('?'));
        assert!(app.show_help);
        press(&mut app, KeyCode::Char('q')); // any key closes help, does not quit
        assert!(!app.show_help && app.quit.is_none());
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.lyrics_offset, 0.5);
    }

    #[test]
    fn add_to_playlist_popup_lists_only_editable_playlists() {
        let mut app = test_app(Settings::default());
        app.playlists = vec![playlist("Mix", false), playlist("Ishq", true), playlist("ENG", true)];
        press(&mut app, KeyCode::Char('a'));
        assert!(app.picker_popup.is_none()); // nothing playing or selected yet
        app.state.title = "Tum Hi Ho".into();
        app.state.catalog_id = "1".into();
        press(&mut app, KeyCode::Char('a'));
        let picker = app.picker_popup.as_ref().unwrap();
        let names: Vec<_> = picker.playlists.iter().map(|p| p.title.as_str()).collect();
        assert_eq!((names, picker.song.title.as_str()), (vec!["Ishq", "ENG"], "Tum Hi Ho"));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j')); // stops at the last one
        assert_eq!(app.picker_popup.as_ref().unwrap().state.selected(), Some(1));
        press(&mut app, KeyCode::Char('q')); // closes the popup, does not quit
        assert!(app.picker_popup.is_none() && app.quit.is_none());
    }
}
