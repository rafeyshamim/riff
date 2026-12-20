//! Apple Music controls, built on MusicKit JS inside the hidden browser.
//!
//! Start-up ("light mode", see `config::LIGHT_URL`):
//!
//! ```text
//! no saved web token? ──▶ open music.apple.com once, read its token, save it,
//!                         restart the browser (frees the web app's memory)
//! then ──▶ open music.apple.com/robots.txt ──▶ load MusicKit JS ──▶ configure it
//!          with the web token + your login cookie (`media-user-token`)
//! ```
//!
//! After that, each Rust function below sends a small piece of JavaScript that
//! calls the MusicKit instance (`MusicKit.getInstance()`).
//! To add a feature, find the MusicKit call you need and copy one of these.
//!
//! Useful MusicKit values:
//! - `m.isPlaying`, `m.nowPlayingItem`, `m.currentPlaybackTime` (seconds)
//! - `m.volume` (0.0–1.0), `m.shuffleMode` (0 off, 1 on), `m.repeatMode` (0 off, 1 one, 2 all)
//! - `m.api.music(path, params)` calls the Apple Music web API with your login.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{
    browser::Browser,
    cdp::Page,
    config::{LIGHT_URL, MUSIC_URL, MUSICKIT_JS},
    token::{self, WebToken},
};

/// Snapshot of the player, refreshed about twice per second.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayerState {
    /// MusicKit has loaded in the page.
    pub ready: bool,
    /// You are signed in to Apple Music.
    pub authorized: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Position and length of the current song, in seconds.
    pub position: f64,
    pub duration: f64,
    /// 0.0 to 1.0.
    pub volume: f64,
    pub shuffle: bool,
    /// 0 = off, 1 = repeat one, 2 = repeat all.
    pub repeat: u8,
    /// Apple Music id of the current song ("" when nothing is loaded).
    pub item_id: String,
    /// The Apple login cookie exists (you ran `riff login` at some point).
    pub has_login: bool,
    /// Album art URL with `{w}`/`{h}` size placeholders ("" when unknown).
    /// Use [`PlayerState::artwork_url`] to get a real URL.
    pub artwork: String,
    /// Catalog id of the current song (for Like / add to playlist; "" if none).
    pub catalog_id: String,
    /// Position of the current song in the queue (-1 = unknown).
    pub queue_position: i64,
}

impl PlayerState {
    /// Album art URL for a square image of `size` pixels, if the song has one.
    pub fn artwork_url(&self, size: u32) -> Option<String> {
        sized_artwork(&self.artwork, size)
    }
}

/// Turns an Apple art URL template (`…/{w}x{h}bb.{f}`) into a real URL.
pub fn sized_artwork(template: &str, size: u32) -> Option<String> {
    if template.is_empty() {
        return None;
    }
    let size = size.to_string();
    Some(template.replace("{w}", &size).replace("{h}", &size).replace("{f}", "jpg"))
}

/// JavaScript: the catalog id of a song object (library songs carry it in
/// `playParams.catalogId`; catalog songs use their plain numeric id).
const CATALOG_OF: &str = r#"
    const catalogOf = (x) => {
        if (!x) return '';
        const pp = x.playParams || (x.attributes && x.attributes.playParams) || {};
        if (pp.catalogId) return String(pp.catalogId);
        return /^\d+$/.test(String(x.id)) ? String(x.id) : '';
    };
"#;

/// One row in a list: a song, album or playlist.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Track {
    pub id: String,
    /// What this is: `songs`, `albums`, `playlists` (search results),
    /// `library-playlists` (yours), `track` (inside an album/playlist) or `queue`.
    pub kind: String,
    pub title: String,
    /// Artist, or the playlist's curator.
    pub subtitle: String,
    /// Length in seconds (0 for albums and playlists).
    pub duration: f64,
    /// Catalog id of a song ("" for albums, playlists and uploaded songs).
    pub catalog_id: String,
    /// Your playlist that riff may add songs to.
    pub editable: bool,
    /// Album name (songs in the queue; used to look up lyrics ahead of time).
    pub album: String,
    /// Album art URL with `{w}`/`{h}` placeholders ("" when unknown).
    pub artwork: String,
}

impl Track {
    /// A song (something you can Like or add to a playlist).
    pub fn is_song(&self) -> bool {
        matches!(self.kind.as_str(), "songs" | "track" | "queue")
    }
}

// ─── JavaScript helpers ──────────────────────────────────────────────────────

/// Wraps `body` in an async function where `m` is the MusicKit instance.
fn with_musickit(body: &str) -> String {
    format!(
        "(async () => {{
            const m = window.MusicKit && MusicKit.getInstance && MusicKit.getInstance();
            if (!m) throw new Error('Apple Music is still loading');
            {CATALOG_OF}
            {HELPERS}
            {body}
        }})()"
    )
}

/// JavaScript helpers available inside every [`with_musickit`] body:
/// - `toTrack(x, kind)` turns an Apple Music API object into a [`Track`].
/// - `fetchAll(path, params)` loads every page of a list (up to 5000 items).
/// - `send(method, path, body)` calls the API with PUT / POST / DELETE.
/// - `catalogOf(item)` see [`CATALOG_OF`].
const HELPERS: &str = r#"
    const send = (method, path, body) => m.api.music(path, {}, {
        fetchOptions: body === undefined ? { method } : { method, body: JSON.stringify(body) },
    });
    const toTrack = (x, kind) => {
        const a = x.attributes || {};
        return {
            id: String(x.id),
            kind,
            title: a.name || '',
            subtitle: a.artistName || a.curatorName || '',
            duration: (a.durationInMillis || 0) / 1000,
            catalog_id: catalogOf(x),
            editable: !!a.canEdit,
        };
    };
    // Lists come in pages of 100. When Apple tells the total, the other pages
    // are fetched 6 at a time (much faster than one after another). Otherwise
    // the `next` links are followed. `limit` must be repeated: `next` links
    // leave it out and would return only 25 items per page.
    const fetchAll = async (path, params) => {
        const MAX = 5000;
        const page = (offset) => m.api.music(path, { ...params, limit: 100, offset });
        const retry = async (offset) => { try { return await page(offset); } catch (e) { return await page(offset); } };
        const first = await m.api.music(path, { ...params, limit: 100 });
        const d = first.data || {};
        const out = [...(d.data || [])];
        const total = d.meta && typeof d.meta.total === 'number' ? Math.min(d.meta.total, MAX) : null;
        if (total !== null) {
            const offsets = [];
            for (let o = out.length; o < total; o += 100) offsets.push(o);
            for (let i = 0; i < offsets.length; i += 6) {
                const pages = await Promise.all(offsets.slice(i, i + 6).map(retry));
                for (const r of pages) out.push(...((r.data && r.data.data) || []));
            }
            return out;
        }
        let next = d.next;
        while (next && out.length < MAX) {
            const r = await m.api.music(next, { limit: 100 });
            out.push(...((r.data && r.data.data) || []));
            next = r.data && r.data.next;
        }
        return out;
    };
"#;

/// Turns a Rust value into a safe JavaScript literal (quotes, escapes).
fn js<T: serde::Serialize>(value: T) -> String {
    serde_json::to_string(&value).unwrap_or_else(|_| "null".into())
}

/// For container kinds: (setQueue key, API path for its tracks).
/// The path is later passed through [`js`], so any id is safely escaped.
fn container_info(kind: &str, id: &str) -> Option<(&'static str, String)> {
    match kind {
        "albums" => Some(("album", format!("/v1/catalog/{{{{storefrontId}}}}/albums/{id}/tracks"))),
        "playlists" => {
            Some(("playlist", format!("/v1/catalog/{{{{storefrontId}}}}/playlists/{id}/tracks")))
        }
        "library-playlists" => Some(("playlist", format!("/v1/me/library/playlists/{id}/tracks"))),
        "library-albums" => Some(("album", format!("/v1/me/library/albums/{id}/tracks"))),
        _ => None,
    }
}

/// Reads the web token from a page where MusicKit runs (`null` if not there yet).
/// Only the full web app counts (not the light page, which reuses the old token).
const READ_TOKEN_JS: &str = r#"(() => {
    if (location.pathname === '/robots.txt') return null;
    let m;
    try { m = window.MusicKit && MusicKit.getInstance(); } catch (e) {}
    const token = m && m.developerToken;
    if (!token) return null;
    // A JWT is header.payload.signature; the payload is base64url JSON with `exp`.
    const part = token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/');
    const padded = part + '='.repeat((4 - part.length % 4) % 4);
    const loggedIn = /(?:^|; )media-user-token=/.test(document.cookie);
    return { token, exp: JSON.parse(atob(padded)).exp || 0, logged_in: loggedIn };
})()"#;

/// Loads MusicKit into the light page and signs in with your login cookie.
/// Does nothing when it already ran in this page (`window.__riff`).
fn light_setup_js(token: &WebToken) -> String {
    format!(
        "(async () => {{
            if (window.__riff) return true;
            if (!window.MusicKit) {{
                await new Promise((resolve, reject) => {{
                    const script = document.createElement('script');
                    script.src = {src};
                    script.onload = resolve;
                    script.onerror = () => reject(new Error('could not download MusicKit JS'));
                    document.head.appendChild(script);
                }});
            }}
            const m = await MusicKit.configure({{
                developerToken: {token},
                app: {{ name: 'riff', build: {version} }},
            }});
            // Set by Apple when you sign in with `riff login`.
            const cookie = document.cookie.match(/(?:^|; )media-user-token=([^;]*)/);
            if (cookie) m.musicUserToken = decodeURIComponent(cookie[1]);
            window.__riff = true;
            return m.isAuthorized;
        }})()",
        src = js(MUSICKIT_JS),
        token = js(&token.token),
        version = js(env!("CARGO_PKG_VERSION")),
    )
}

/// Polls `condition` (JavaScript returning true/false) until it is true.
/// JavaScript that plays song number `start` of `ids` (the list riff shows).
///
/// MusicKit leaves out songs that cannot be played (not in your country,
/// removed) and loads only part of a long playlist, so "number `start`" in
/// MusicKit's queue can be another song. So the queue is built from the song
/// ids, and the chosen song is then found in it by id. If that fails (one
/// catalog id that Apple does not know makes the whole list fail), the album or
/// playlist itself (`container`) is queued instead and searched the same way.
fn play_picked_js(ids: &[String], start: usize, container: Option<(&str, &str)>) -> String {
    let want = ids.get(start).cloned().unwrap_or_default();
    let fallback = match container {
        Some((key, id)) => {
            format!("await m.setQueue({{ {key}: {}, startPlaying: false }});", js(id))
        }
        None => "throw e;".to_string(),
    };
    format!(
        "const ids = {ids}, want = {want}, start = {start};
         const same = (it) => !!it && (String(it.id) === want
             || String((it.attributes && it.attributes.playParams && it.attributes.playParams.catalogId) || '') === want
             || String((it.attributes && it.attributes.playParams && it.attributes.playParams.id) || '') === want);
         try {{
             if (!ids.length) throw new Error('empty list');
             await m.setQueue({{ songs: ids, startWith: start, startPlaying: false }});
         }} catch (e) {{ {fallback} }}
         const items = (m.queue && m.queue.items) || [];
         let index = want ? items.findIndex(same) : start;
         if (index < 0) throw new Error('this song cannot be played (not available in your country, or removed from Apple Music)');
         if (m.nowPlayingItemIndex !== index) await m.changeToMediaAtIndex(index);
         if (!m.isPlaying) await m.play();",
        ids = js(ids),
        want = js(&want),
    )
}

/// Waits until the web app on `cdp` gave out a web token, then (with a login)
/// until it signed in and renewed the login cookie. Times out after ~1 minute.
async fn read_fresh_token(cdp: &Page) -> Result<WebToken> {
    let started = Instant::now();
    let token = loop {
        let value = cdp.eval(READ_TOKEN_JS).await.unwrap_or(Value::Null);
        if let Ok(found) = serde_json::from_value::<WebToken>(value)
            && found.is_usable()
        {
            break found;
        }
        if started.elapsed() > Duration::from_secs(45) {
            bail!("could not get a web token from music.apple.com (check your internet)");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    // Give the web app time to sign in and renew the login cookie
    // (only when there is a login; otherwise there is nothing to wait for).
    if token.logged_in {
        let signed_in = "(() => { try { return MusicKit.getInstance().isAuthorized === true; } \
                         catch (e) { return false; } })()";
        wait_for(cdp, signed_in, Duration::from_secs(10), "sign-in").await.ok();
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    Ok(token)
}

async fn wait_for(cdp: &Page, condition: &str, timeout: Duration, what: &str) -> Result<()> {
    let started = Instant::now();
    loop {
        // Errors are normal while a page is navigating; just try again.
        if cdp.eval(condition).await.ok() == Some(Value::Bool(true)) {
            return Ok(());
        }
        if started.elapsed() > timeout {
            bail!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

// ─── The player ──────────────────────────────────────────────────────────────

/// Remote control for the hidden browser. Lives in the daemon; cheap to
/// share (`Arc<Player>`). The browser starts on the first command.
pub struct Player {
    /// The music page. Re-opened automatically when it or the browser goes away.
    /// Lock order (no deadlocks): `page` first, then `browser`.
    page: Mutex<Option<Arc<Page>>>,
    /// The browser process (owned: dropping it stops the browser).
    browser: Mutex<Option<Browser>>,
    /// Set when Apple stopped accepting the login: the next start refreshes the session.
    force_refresh: AtomicBool,
    /// A forced refresh was already tried for this login problem (avoids loops).
    auth_retried: AtomicBool,
}

impl Player {
    pub fn new() -> Self {
        Self {
            page: Mutex::new(None),
            browser: Mutex::new(None),
            force_refresh: AtomicBool::new(false),
            auth_retried: AtomicBool::new(false),
        }
    }

    /// Returns a live, ready page, starting the browser first if needed.
    async fn connection(&self) -> Result<Arc<Page>> {
        let mut current = self.page.lock().await;
        if let Some(page) = current.as_ref().filter(|page| !page.is_closed()) {
            return Ok(page.clone());
        }
        *current = None;
        let page = Arc::new(self.start().await?);
        *current = Some(page.clone());
        Ok(page)
    }

    /// Forgets the page; the next call runs [`Player::start`] again.
    async fn reset(&self) {
        *self.page.lock().await = None;
    }

    /// The music page of the running browser; starts the browser on `url`
    /// first if it is not running.
    async fn open(&self, url: &str) -> Result<Page> {
        let mut browser = self.browser.lock().await;
        if !browser.as_mut().is_some_and(Browser::is_alive) {
            // A dead browser is dropped first (that also cleans up its processes).
            *browser = None;
            *browser = Some(Browser::launch(url).await?);
        }
        match browser.as_ref() {
            Some(running) => running.music_page().await,
            None => bail!("the player browser is not running"),
        }
    }

    /// Stops the browser (and the music). The next command starts it again.
    pub async fn shutdown(&self) {
        let mut page = self.page.lock().await;
        *page = None;
        let running = self.browser.lock().await.take();
        if let Some(running) = running {
            running.close().await;
        }
    }

    /// Starts (or finds) the browser and gets the light page ready to play.
    /// Refreshes the session first when needed (rules in `token.rs`).
    async fn start(&self) -> Result<Page> {
        let forced = self.force_refresh.swap(false, Ordering::SeqCst);
        let token = match token::load() {
            // Still usable: start at once. A refresh that is due is done later in a
            // background tab (see `refresh_in_background`), without waiting.
            Some(saved) if saved.is_usable() && !forced => saved,
            // No usable token, or Apple rejected the login: a refresh is required.
            _ => self.refresh_session().await?,
        };
        let cdp = self.open(LIGHT_URL).await?;

        let on_light_page =
            format!("location.href === {} && document.readyState === 'complete'", js(LIGHT_URL));
        if cdp.eval(&on_light_page).await.ok() != Some(Value::Bool(true)) {
            cdp.eval(&format!("location.href = {}; true", js(LIGHT_URL))).await.ok();
            wait_for(&cdp, &on_light_page, Duration::from_secs(20), "the player page").await?;
        }
        if let Err(error) = cdp.eval(&light_setup_js(&token)).await {
            // Maybe Apple rejected the token: fetch a fresh one next time.
            token::clear();
            bail!("could not start MusicKit: {error}");
        }
        Ok(cdp)
    }

    /// Session refresh: opens Apple's full web app, which renews the login
    /// cookie, and reads a fresh web token from it. Afterwards the browser is
    /// closed, so the web app's memory is freed; [`Player::start`] then reopens
    /// it in light mode.
    async fn refresh_session(&self) -> Result<WebToken> {
        let cdp = self.open(MUSIC_URL).await?;
        // A running light page must switch to the web app first.
        cdp.eval(&format!(
            "if (location.pathname === '/robots.txt') location.href = {}; true",
            js(MUSIC_URL)
        ))
        .await
        .ok();

        let token = read_fresh_token(&cdp).await?;
        let token = WebToken { refreshed_at: token::now(), ..token };
        token::save(&token)?;
        drop(cdp);
        // Restart in light mode afterwards: frees the web app's memory.
        let running = self.browser.lock().await.take();
        if let Some(running) = running {
            running.close().await;
        }
        Ok(token)
    }

    /// Session refresh without stopping the music: opens Apple's web app in a
    /// hidden second tab of the running browser, which renews the login cookie,
    /// saves the fresh web token, and closes the tab again (frees its memory).
    /// The daemon calls this when a refresh is due (rules in `token.rs`).
    pub async fn refresh_in_background(&self) -> Result<()> {
        let cdp = {
            let mut browser = self.browser.lock().await;
            match browser.as_mut() {
                Some(running) => {
                    if !running.is_alive() {
                        bail!("the player is not running");
                    }
                    running.cdp.clone()
                }
                None => bail!("the player is not running"),
            }
        };
        let created = cdp
            .call(
                None,
                "Target.createTarget",
                serde_json::json!({ "url": MUSIC_URL, "background": true }),
            )
            .await?;
        let target_id =
            created["targetId"].as_str().context("the browser did not open a tab")?.to_string();
        let result = async {
            let attached = cdp
                .call(
                    None,
                    "Target.attachToTarget",
                    serde_json::json!({ "targetId": target_id, "flatten": true }),
                )
                .await?;
            let session =
                attached["sessionId"].as_str().context("no session for the refresh tab")?;
            let page = Page { cdp: cdp.clone(), session: session.to_string() };
            read_fresh_token(&page).await
        }
        .await;
        // The tab is always closed, also after an error.
        let _ = cdp
            .call(None, "Target.closeTarget", serde_json::json!({ "targetId": target_id }))
            .await;
        // The web app's memory stays in the (shared) renderer until the next
        // garbage collection; run it now, and ask the browser to free caches.
        if let Some(page) = self.page.lock().await.clone() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = page
                .cdp
                .call(Some(&page.session), "HeapProfiler.collectGarbage", serde_json::json!({}))
                .await;
        }
        let _ = cdp
            .call(
                None,
                "Memory.simulatePressureNotification",
                serde_json::json!({ "level": "critical" }),
            )
            .await;
        let token = result?;
        token::save(&WebToken { refreshed_at: token::now(), ..token })
    }

    /// Runs raw JavaScript in the page (also used by `riff eval` for debugging).
    pub async fn eval(&self, code: &str) -> Result<Value> {
        self.connection().await?.eval(code).await
    }

    /// Runs `body` with MusicKit (`m`) and decodes the returned value.
    async fn run<T: DeserializeOwned>(&self, body: &str) -> Result<T> {
        let value = self.eval(&with_musickit(body)).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// Runs `body` with MusicKit and ignores what it returns.
    async fn exec(&self, body: &str) -> Result<()> {
        self.eval(&with_musickit(body)).await.map(drop)
    }

    // ── State ────────────────────────────────────────────────────────────────

    /// Reads the current [`PlayerState`]. Returns `ready: false` (and prepares
    /// the page again) if MusicKit is missing, for example after a page reload.
    pub async fn state(&self) -> Result<PlayerState> {
        let state: PlayerState = self.read_state().await?;
        if !state.ready {
            // The page was reloaded and lost MusicKit: set it up again next time.
            self.reset().await;
        } else if state.authorized {
            self.auth_retried.store(false, Ordering::SeqCst);
        } else if state.has_login && !self.auth_retried.swap(true, Ordering::SeqCst) {
            // Logged in before, but Apple no longer accepts it: refresh the session
            // once. If that does not help, the UI asks for `riff login`.
            self.force_refresh.store(true, Ordering::SeqCst);
            self.reset().await;
        }
        Ok(state)
    }

    async fn read_state(&self) -> Result<PlayerState> {
        let value = self
            .eval(
                r#"(() => {
                    let m;
                    try { m = window.MusicKit && MusicKit.getInstance(); } catch (e) {}
                    if (!m) return { ready: false };
                    const it = m.nowPlayingItem;
                    const a = (it && it.attributes) || {};
                    return {
                        ready: true,
                        authorized: !!m.isAuthorized,
                        playing: !!m.isPlaying,
                        title: a.name || (it && it.title) || '',
                        artist: a.artistName || (it && it.artistName) || '',
                        album: a.albumName || (it && it.albumName) || '',
                        position: m.currentPlaybackTime || 0,
                        duration: m.currentPlaybackDuration || (a.durationInMillis || 0) / 1000,
                        volume: typeof m.volume === 'number' ? m.volume : 1,
                        shuffle: m.shuffleMode === 1,
                        repeat: m.repeatMode || 0,
                        itemId: it ? String(it.id) : '',
                        queuePosition: typeof m.nowPlayingItemIndex === 'number' ? m.nowPlayingItemIndex : -1,
                        catalogId: (() => {
                            const pp = (it && (it.playParams || a.playParams)) || {};
                            if (pp.catalogId) return String(pp.catalogId);
                            return it && /^\d+$/.test(String(it.id)) ? String(it.id) : '';
                        })(),
                        hasLogin: /(?:^|; )media-user-token=/.test(document.cookie),
                        artwork: (a.artwork && a.artwork.url) || (it && it.artworkURL) || '',
                    };
                })()"#,
            )
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    // ── Playback controls ────────────────────────────────────────────────────

    pub async fn toggle_play(&self) -> Result<()> {
        self.exec("if (m.isPlaying) { await m.pause(); } else { await m.play(); }").await
    }

    pub async fn play(&self) -> Result<()> {
        self.exec("await m.play();").await
    }

    pub async fn pause(&self) -> Result<()> {
        self.exec("await m.pause();").await
    }

    pub async fn next(&self) -> Result<()> {
        self.exec("await m.skipToNextItem();").await
    }

    pub async fn previous(&self) -> Result<()> {
        self.exec("await m.skipToPreviousItem();").await
    }

    /// Jumps `seconds` forward (positive) or back (negative).
    pub async fn seek_by(&self, seconds: f64) -> Result<()> {
        self.exec(&format!(
            "await m.seekToTime(Math.max(0, (m.currentPlaybackTime || 0) + {seconds}));"
        ))
        .await
    }

    /// Sets the volume, 0.0 to 1.0.
    pub async fn set_volume(&self, volume: f64) -> Result<()> {
        let volume = volume.clamp(0.0, 1.0);
        self.exec(&format!("m.volume = {volume};")).await
    }

    pub async fn toggle_shuffle(&self) -> Result<()> {
        self.exec("m.shuffleMode = m.shuffleMode === 1 ? 0 : 1;").await
    }

    /// Jumps to `seconds` from the start of the song.
    pub async fn seek_to(&self, seconds: f64) -> Result<()> {
        self.exec(&format!("await m.seekToTime({});", seconds.max(0.0))).await
    }

    pub async fn set_shuffle(&self, on: bool) -> Result<()> {
        self.exec(&format!("m.shuffleMode = {};", u8::from(on))).await
    }

    /// 0 = off, 1 = repeat one, 2 = repeat all.
    pub async fn set_repeat(&self, mode: u8) -> Result<()> {
        self.exec(&format!("m.repeatMode = {};", mode.min(2))).await
    }

    /// Cycles repeat: off → all → one → off.
    pub async fn cycle_repeat(&self) -> Result<()> {
        self.exec("m.repeatMode = ({ 0: 2, 2: 1, 1: 0 })[m.repeatMode || 0];").await
    }

    // ── Starting music ───────────────────────────────────────────────────────

    /// Plays one song from the catalog (search results).
    pub async fn play_song(&self, id: &str) -> Result<()> {
        self.exec(&format!(
            "await m.setQueue({{ song: {}, startPlaying: true }});
             if (!m.isPlaying) await m.play();",
            js(id)
        ))
        .await
    }

    /// Plays an album or playlist, starting at track number `start` (0 = first).
    pub async fn play_container(
        &self,
        kind: &str,
        id: &str,
        start: usize,
        ids: &[String],
    ) -> Result<()> {
        let Some((key, _)) = container_info(kind, id) else {
            bail!("cannot play a `{kind}` as a list");
        };
        self.exec(&play_picked_js(ids, start, Some((key, id)))).await
    }

    /// Plays a list of songs (by id), starting at number `start`.
    pub async fn play_songs(&self, ids: &[String], start: usize) -> Result<()> {
        self.exec(&play_picked_js(ids, start, None)).await
    }

    /// Jumps to a song that is already in the queue.
    pub async fn play_queue_index(&self, index: usize) -> Result<()> {
        self.exec(&format!("await m.changeToMediaAtIndex({index});")).await
    }

    // ── Browsing ─────────────────────────────────────────────────────────────

    /// Searches the Apple Music catalog: songs first, then albums and playlists.
    /// `limit` results per type (Apple allows 1–25).
    pub async fn search(&self, term: &str, limit: u32) -> Result<Vec<Track>> {
        let limit = limit.clamp(1, 25);
        self.run(&format!(
            "const r = await m.api.music('/v1/catalog/{{{{storefrontId}}}}/search', {{
                 term: {}, types: 'songs,albums,playlists', limit: {limit},
             }});
             const res = (r.data && r.data.results) || {{}};
             const out = [];
             for (const kind of ['songs', 'albums', 'playlists']) {{
                 for (const x of (res[kind] && res[kind].data) || []) out.push(toTrack(x, kind));
             }}
             return out;",
            js(term)
        ))
        .await
    }

    /// Your own playlists from your Apple Music library.
    pub async fn library_playlists(&self) -> Result<Vec<Track>> {
        self.run(
            "const items = await fetchAll('/v1/me/library/playlists', { limit: 100 });
             return items.map(x => toTrack(x, 'library-playlists'));",
        )
        .await
    }

    /// Albums in your library.
    pub async fn library_albums(&self) -> Result<Vec<Track>> {
        self.run(
            "const items = await fetchAll('/v1/me/library/albums', { limit: 100 });
             return items.map(x => toTrack(x, 'library-albums'));",
        )
        .await
    }

    /// Artists in your library.
    pub async fn library_artists(&self) -> Result<Vec<Track>> {
        self.run(
            "const items = await fetchAll('/v1/me/library/artists', { limit: 100 });
             return items.map(x => toTrack(x, 'library-artists'));",
        )
        .await
    }

    /// Your library albums by one library artist.
    pub async fn artist_albums(&self, artist_id: &str) -> Result<Vec<Track>> {
        let path = format!("/v1/me/library/artists/{artist_id}/albums");
        self.run(&format!(
            "const items = await fetchAll({}, {{ limit: 100 }});
             return items.map(x => toTrack(x, 'library-albums'));",
            js(&path)
        ))
        .await
    }

    /// Songs you played recently (up to 50; Apple may return fewer).
    pub async fn recent_songs(&self) -> Result<Vec<Track>> {
        self.run(
            "const out = [];
             for (const offset of [0, 30]) {
                 const r = await m.api.music('/v1/me/recent/played/tracks', { limit: 30, offset });
                 const d = (r.data && r.data.data) || [];
                 out.push(...d);
                 if (d.length < 30) break;
             }
             return out.slice(0, 50).map(x => toTrack(x, 'songs'));",
        )
        .await
    }

    // ── Your library: Like, add to playlist ──────────────────────────────────

    /// `true` when the song (catalog id) is marked as a favorite (Like).
    pub async fn is_liked(&self, catalog_id: &str) -> Result<bool> {
        let path = format!("/v1/me/ratings/songs/{catalog_id}");
        self.run(&format!(
            "try {{
                 const r = await m.api.music({});
                 const d = (r.data && r.data.data) || [];
                 return !!(d[0] && d[0].attributes && d[0].attributes.value === 1);
             }} catch (e) {{
                 if (e && e.errorCode === 'NOT_FOUND') return false; // never rated
                 throw e;
             }}",
            js(&path)
        ))
        .await
    }

    /// Likes (favorite, it also lands in "Favourite Songs") or un-likes a song.
    pub async fn set_liked(&self, catalog_id: &str, liked: bool) -> Result<()> {
        let path = format!("/v1/me/ratings/songs/{catalog_id}");
        let call = if liked {
            format!("send('PUT', {}, {{ type: 'rating', attributes: {{ value: 1 }} }})", js(&path))
        } else {
            format!("send('DELETE', {})", js(&path))
        };
        self.exec(&format!("await {call};")).await
    }

    /// Adds a song to one of your playlists (`playlist_id` like `p.xxxx`).
    pub async fn add_to_playlist(&self, playlist_id: &str, song: &Track) -> Result<()> {
        // Catalog songs go by catalog id; uploaded songs only have a library id.
        let (id, kind) = if !song.catalog_id.is_empty() {
            (song.catalog_id.as_str(), "songs")
        } else if song.id.starts_with("i.") {
            (song.id.as_str(), "library-songs")
        } else {
            bail!("this song cannot be added to a playlist");
        };
        let path = format!("/v1/me/library/playlists/{playlist_id}/tracks");
        self.exec(&format!(
            "await send('POST', {}, {{ data: [{{ id: {}, type: {} }}] }});",
            js(&path),
            js(id),
            js(kind)
        ))
        .await
    }

    /// Songs inside an album or playlist (`kind` as in [`Track::kind`]).
    pub async fn tracks_of(&self, kind: &str, id: &str) -> Result<Vec<Track>> {
        let Some((_, path)) = container_info(kind, id) else {
            bail!("a `{kind}` has no track list");
        };
        self.run(&format!(
            "try {{
                 const items = await fetchAll({}, {{ limit: 100 }});
                 return items.map(x => toTrack(x, 'track'));
             }} catch (e) {{
                 // Empty playlists answer with 404.
                 if (e && (e.status === 404 || /not found|404/i.test(String(e.message || e)))) return [];
                 throw e;
             }}",
            js(&path)
        ))
        .await
    }

    /// What will play next (the first `limit` songs).
    pub async fn queue(&self, limit: u32) -> Result<Vec<Track>> {
        self.run(&format!(
            "const items = (m.queue && m.queue.items) || [];
             return items.slice(0, {limit}).map(it => {{
                 const a = it.attributes || {{}};
                 return {{
                     id: String(it.id),
                     kind: 'queue',
                     title: a.name || it.title || '',
                     subtitle: a.artistName || it.artistName || '',
                     duration: (a.durationInMillis || it.playbackDuration || 0) / 1000,
                     catalog_id: catalogOf(it),
                     editable: false,
                     album: a.albumName || it.albumName || '',
                     artwork: (a.artwork && a.artwork.url) || it.artworkURL || '',
                 }};
             }});",
        ))
        .await
    }
}
