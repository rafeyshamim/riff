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
use tokio::sync::{mpsc, watch};

use crate::{
    lyrics::{self, Lyrics},
    mpris::MprisCmd,
    player::{Player, PlayerState, Track},
};

/// How much one key press changes volume (5 %) and position (10 s).
const VOLUME_STEP: f64 = 0.05;
const SEEK_STEP: f64 = 10.0;

/// Album art is downloaded at this size (pixels). Bigger = sharper, more data.
const ARTWORK_SIZE: u32 = 600;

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
    /// Lyrics for the song with this id (`None` = not found).
    Lyrics { item_id: String, lyrics: Option<Lyrics> },
    /// Album art downloaded from `url` (`None` = failed).
    Artwork { url: String, image: Option<DynamicImage> },
    /// A short message for the footer, for example an error.
    Status(String),
    /// A command from media keys or the bar.
    Mpris(MprisCmd),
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
    player: Arc<Player>,
    http: reqwest::Client,
    events: mpsc::UnboundedSender<AppEvent>,
    mpris: watch::Sender<PlayerState>,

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
        player: Arc<Player>,
        http: reqwest::Client,
        events: mpsc::UnboundedSender<AppEvent>,
        mpris: watch::Sender<PlayerState>,
        picker: Picker,
    ) -> Self {
        let mut sidebar = ListState::default();
        sidebar.select(Some(SIDEBAR_SEARCH));
        Self {
            player,
            http,
            events,
            mpris,
            state: PlayerState::default(),
            state_at: Instant::now(),
            connection_error: None,
            got_state: false,
            playlists: Vec::new(),
            playlists_requested: false,
            sidebar,
            focus: Focus::Sidebar,
            view: ListView::new("Press / to search", ListSource::Empty, Vec::new()),
            history: Vec::new(),
            last_search: None,
            pending: None,
            input: None,
            lyrics: None,
            lyrics_item: String::new(),
            lyrics_loading: false,
            lyrics_scroll: 0,
            lyrics_scroll_at: Instant::now(),
            lyrics_offset: 0.0,
            liked: None,
            liked_id: String::new(),
            picker_popup: None,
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

    /// Footer message, if one was set in the last 4 seconds.
    pub fn status(&self) -> Option<&str> {
        self.status
            .as_ref()
            .filter(|(_, at)| at.elapsed().as_secs() < 4)
            .map(|(text, _)| text.as_str())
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
        F: FnOnce(Arc<Player>) -> Fut + Send + 'static,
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

    /// Starts loading a list in the background (see [`AppEvent::List`]).
    fn load_list(&mut self, request: ListRequest) {
        self.set_status(format!("Loading {}…", request.title));
        self.pending = Some(request.clone());
        let player = self.player.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = match &request.source {
                ListSource::Queue => player.queue().await,
                ListSource::Recent => player.recent_songs().await,
                ListSource::Albums => player.library_albums().await,
                ListSource::Artists => player.library_artists().await,
                ListSource::ArtistAlbums { id } => player.artist_albums(id).await,
                ListSource::Container { kind, id } => player.tracks_of(kind, id).await,
                ListSource::Search => player.search(&request.title).await,
                ListSource::Empty => Ok(Vec::new()),
            };
            let result = result.map_err(|e| e.to_string());
            let _ = events.send(AppEvent::List { request, result });
        });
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
        let (http, events, state) = (self.http.clone(), self.events.clone(), self.state.clone());
        tokio::spawn(async move {
            let lyrics =
                lyrics::fetch(&http, &state.title, &state.artist, &state.album, state.duration)
                    .await
                    .ok()
                    .flatten();
            let _ = events.send(AppEvent::Lyrics { item_id: state.item_id, lyrics });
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

    /// Downloads and decodes album art in the background.
    fn load_artwork(&mut self, url: String) {
        self.artwork_url = url.clone();
        let (http, events) = (self.http.clone(), self.events.clone());
        tokio::spawn(async move {
            let bytes = match http.get(&url).send().await.and_then(|r| r.error_for_status()) {
                Ok(response) => response.bytes().await.ok(),
                Err(_) => None,
            };
            // Decoding a JPEG takes a few milliseconds: keep it off the async threads.
            let image = match bytes {
                Some(bytes) => {
                    tokio::task::spawn_blocking(move || image::load_from_memory(&bytes).ok())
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
                self.got_state = true;
                self.connection_error = Some(error);
            }
            AppEvent::Playlists(Ok(playlists)) => self.playlists = playlists,
            AppEvent::Playlists(Err(error)) => {
                // Try again on the next update.
                self.playlists_requested = false;
                self.set_status(format!("Could not load playlists: {error}"));
            }
            AppEvent::List { request, result } => self.on_list(request, result),
            AppEvent::Lyrics { item_id, lyrics } => {
                if item_id == self.lyrics_item {
                    self.lyrics = lyrics;
                    self.lyrics_loading = false;
                }
            }
            AppEvent::Artwork { url, image } => {
                if url == self.artwork_url {
                    self.artwork = image.map(|image| self.picker.new_resize_protocol(image));
                }
            }
            AppEvent::Status(text) => self.set_status(text),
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
            AppEvent::Mpris(cmd) => match cmd {
                MprisCmd::PlayPause => self.command(|p| async move { p.toggle_play().await }),
                MprisCmd::Play => self.command(|p| async move { p.play().await }),
                MprisCmd::Pause => self.command(|p| async move { p.pause().await }),
                MprisCmd::Next => self.command(|p| async move { p.next().await }),
                MprisCmd::Previous => self.command(|p| async move { p.previous().await }),
                MprisCmd::Seek(by) => self.command(move |p| async move { p.seek_by(by).await }),
                MprisCmd::SetPosition(at) => {
                    self.command(move |p| async move { p.seek_to(at).await })
                }
                MprisCmd::SetVolume(volume) => {
                    self.state.volume = volume;
                    self.command(move |p| async move { p.set_volume(volume).await })
                }
                MprisCmd::SetShuffle(on) => {
                    self.command(move |p| async move { p.set_shuffle(on).await })
                }
                MprisCmd::SetRepeat(mode) => {
                    self.command(move |p| async move { p.set_repeat(mode).await })
                }
            },
        }
    }

    fn on_state(&mut self, state: PlayerState) {
        let song_changed = state.item_id != self.state.item_id;
        self.got_state = true;
        self.connection_error = None;
        self.state = state;
        self.state_at = Instant::now();

        if self.state.authorized && !self.playlists_requested {
            self.load_playlists();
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
        match self.state.artwork_url(ARTWORK_SIZE) {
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
        self.mpris.send_replace(self.state.clone());
    }

    fn on_list(&mut self, request: ListRequest, result: Result<Vec<Track>, String>) {
        if self.pending.as_ref() != Some(&request) {
            return; // An older request; the user already asked for something else.
        }
        self.pending = None;
        if request.refresh && self.view.source != request.source {
            return; // The user went to another list while it was reloading.
        }
        match result {
            Ok(items) => {
                self.status = None;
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
            Err(error) => self.set_status(format!("Error: {error}")),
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

        match key.code {
            KeyCode::Char('q') => self.quit = Some(Quit::Stop),
            KeyCode::Char('d') => self.quit = Some(Quit::Detach),
            KeyCode::Char('?') => self.show_help = true,

            // Playback
            KeyCode::Char(' ') => self.command(|p| async move { p.toggle_play().await }),
            KeyCode::Char('n') => self.command(|p| async move { p.next().await }),
            KeyCode::Char('p') => self.command(|p| async move { p.previous().await }),
            KeyCode::Right => self.command(|p| async move { p.seek_by(SEEK_STEP).await }),
            KeyCode::Left => self.command(|p| async move { p.seek_by(-SEEK_STEP).await }),
            KeyCode::Char('+') | KeyCode::Char('=') => self.change_volume(VOLUME_STEP),
            KeyCode::Char('-') => self.change_volume(-VOLUME_STEP),
            KeyCode::Char('s') => self.command(|p| async move { p.toggle_shuffle().await }),
            KeyCode::Char('r') => self.command(|p| async move { p.cycle_repeat().await }),

            // Your library
            KeyCode::Char('L') => self.toggle_like(),
            KeyCode::Char('a') => self.open_picker(),

            // Lyrics
            KeyCode::Char('J') => self.scroll_lyrics(1),
            KeyCode::Char('K') => self.scroll_lyrics(-1),
            KeyCode::Char(']') => self.lyrics_offset += LYRICS_OFFSET_STEP,
            KeyCode::Char('[') => self.lyrics_offset -= LYRICS_OFFSET_STEP,

            // Navigation
            KeyCode::Char('/') => self.input = Some(String::new()),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::List,
                    Focus::List => Focus::Sidebar,
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_cursor(-1),
            KeyCode::Char('g') | KeyCode::Home => self.move_cursor(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.move_cursor(isize::MAX),
            KeyCode::Enter | KeyCode::Char('l') => self.activate(),
            KeyCode::Char('h') | KeyCode::Backspace | KeyCode::Esc => self.back(),
            KeyCode::Char('u') => self.refresh(),
            _ => {}
        }
    }

    /// Keys while the search box is open.
    fn on_search_key(&mut self, key: KeyEvent) {
        let Some(input) = self.input.as_mut() else { return };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => {
                let term = input.trim().to_string();
                self.input = None;
                if !term.is_empty() {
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
            editable: false,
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
        let step = match key.code {
            KeyCode::Char('j') | KeyCode::Down => 1,
            KeyCode::Char('k') | KeyCode::Up => -1,
            KeyCode::Enter | KeyCode::Char('l') => {
                let Some(picker) = self.picker_popup.take() else { return };
                let Some(playlist) = picker.playlists.get(current as usize).cloned() else {
                    return;
                };
                self.add_to_playlist(picker.song, playlist);
                return;
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('h') => {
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
                None => self.input = Some(String::new()),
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
        match self.view.source.clone() {
            ListSource::Queue => {
                self.command(move |p| async move { p.play_queue_index(index).await })
            }
            ListSource::Container { kind, id } => {
                self.command(move |p| async move { p.play_container(&kind, &id, index).await })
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
