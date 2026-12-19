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

use std::{future::Future, sync::Arc, time::Instant};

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

/// Fixed sidebar entries before your playlists start.
const SIDEBAR_SEARCH: usize = 0;
const SIDEBAR_QUEUE: usize = 1;
const SIDEBAR_FIXED: usize = 2;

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
}

/// Where the items of the middle list come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListSource {
    Empty,
    Search,
    Queue,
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

    /// Names shown in the sidebar, in order.
    pub fn sidebar_entries(&self) -> Vec<String> {
        let mut entries = vec!["Search".to_string(), "Queue".to_string()];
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
            AppEvent::Mpris(cmd) => match cmd {
                MprisCmd::PlayPause => self.command(|p| async move { p.toggle_play().await }),
                MprisCmd::Play => self.command(|p| async move { p.play().await }),
                MprisCmd::Pause => self.command(|p| async move { p.pause().await }),
                MprisCmd::Next => self.command(|p| async move { p.next().await }),
                MprisCmd::Previous => self.command(|p| async move { p.previous().await }),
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
            });
        }
        self.mpris.send_replace(self.state.clone());
    }

    fn on_list(&mut self, request: ListRequest, result: Result<Vec<Track>, String>) {
        if self.pending.as_ref() != Some(&request) {
            return; // An older request; the user already asked for something else.
        }
        self.pending = None;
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
                if request.nested {
                    self.history.push(std::mem::replace(&mut self.view, view));
                } else {
                    self.history.clear();
                    self.view = view;
                }
                if request.source == ListSource::Search {
                    self.last_search = Some(self.view.clone());
                }
                self.focus = Focus::List;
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
            SIDEBAR_QUEUE => self.load_list(ListRequest {
                title: "Queue".into(),
                source: ListSource::Queue,
                nested: false,
            }),
            _ => {
                let Some(playlist) = self.playlists.get(index - SIDEBAR_FIXED).cloned() else {
                    return;
                };
                self.load_list(ListRequest {
                    title: playlist.title,
                    source: ListSource::Container { kind: playlist.kind, id: playlist.id },
                    nested: false,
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
            ListSource::Search => match item.kind.as_str() {
                "songs" => self.command(move |p| async move { p.play_song(&item.id).await }),
                // Albums and playlists open as a list first; Enter on a song plays it.
                _ => self.load_list(ListRequest {
                    title: item.title,
                    source: ListSource::Container { kind: item.kind, id: item.id },
                    nested: true,
                }),
            },
            ListSource::Empty => {}
        }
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
        if matches!(self.view.source, ListSource::Queue | ListSource::Container { .. }) {
            self.load_list(ListRequest {
                title: self.view.title.clone(),
                source: self.view.source.clone(),
                nested: false,
            });
        }
    }
}
