//! Disk cache: lists, lyrics and album art show up in milliseconds.
//!
//! Apple's servers need 0.5–5 s per list. So riff keeps what it loaded:
//!
//! ```text
//! open a list ──▶ in cache? ── yes ──▶ show it at once (ms)
//!                    │                   └─▶ load fresh copy in background ─▶ update quietly
//!                    └── no ──▶ load (seconds) ─▶ show ─▶ remember
//! ```
//!
//! Files (only you can read them; folder 0700, files 0600):
//!
//! ```text
//! ~/.cache/riff/
//! ├── lists.json   # sidebar playlists, albums, artists, playlists' songs, searches
//! ├── lyrics.json  # lyrics by song id
//! └── art/         # album art JPEGs, named by a hash of their URL
//! ```
//!
//! Deleting `~/.cache/riff` is always safe: it is filled again.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{config, lyrics::Lyrics, player::Track};

/// Format version of the files; a different version is ignored (refilled).
const VERSION: u32 = 1;
/// Most lists kept (each sidebar list, playlist, album or search is one).
const MAX_LISTS: usize = 100;
/// Longer lists are not cached (they are rare and big).
const MAX_LIST_LEN: usize = 5000;
/// Most lyrics kept.
const MAX_LYRICS: usize = 500;
/// Most album art pictures kept (about 100 kB each).
const MAX_ART_FILES: usize = 200;

/// `~/.cache/riff`.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| config::data_dir().join("cache")).join("riff")
}

/// One remembered value and when it was last used (for "drop the oldest").
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry<T> {
    value: T,
    used: u64,
}

/// The content of one cache file.
#[derive(Debug, Serialize, Deserialize)]
struct File<T> {
    version: u32,
    entries: HashMap<String, Entry<T>>,
}

/// A key → value cache saved as one JSON file.
#[derive(Debug)]
pub struct Store<T> {
    entries: HashMap<String, Entry<T>>,
    max: usize,
    /// `None`: in memory only (tests).
    path: Option<PathBuf>,
    /// Counter for "last used" (higher = newer).
    clock: u64,
    /// Changed since the last save.
    pub dirty: bool,
}

impl<T: Clone + Serialize + DeserializeOwned> Store<T> {
    /// Loads `path`; a missing, damaged or old-format file means "empty".
    pub fn load(path: Option<PathBuf>, max: usize) -> Self {
        let entries = path
            .as_deref()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<File<T>>(&bytes).ok())
            .filter(|file| file.version == VERSION)
            .map(|file| file.entries)
            .unwrap_or_default();
        let clock = entries.values().map(|e| e.used).max().unwrap_or(0);
        Self { entries, max, path, clock, dirty: false }
    }

    pub fn get(&mut self, key: &str) -> Option<T> {
        self.clock += 1;
        let entry = self.entries.get_mut(key)?;
        entry.used = self.clock;
        Some(entry.value.clone())
    }

    pub fn put(&mut self, key: String, value: T) {
        self.clock += 1;
        self.entries.insert(key, Entry { value, used: self.clock });
        // Over the limit: forget the least recently used.
        while self.entries.len() > self.max {
            let Some(oldest) =
                self.entries.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.dirty = true;
    }

    /// The file content to write, if anything changed (`None` otherwise).
    /// Writing happens elsewhere (see [`write_private`]), off the UI thread.
    pub fn take_snapshot(&mut self) -> Option<(PathBuf, Vec<u8>)> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let path = self.path.clone()?;
        let file = File { version: VERSION, entries: self.entries.clone() };
        serde_json::to_vec(&file).ok().map(|bytes| (path, bytes))
    }
}

/// Lists by key (see [`list_key`]).
pub type Lists = Store<Vec<Track>>;
/// Lyrics by song id. `None` = "this song has no lyrics" (not asked again soon).
pub type LyricsStore = Store<Option<Lyrics>>;

pub fn load_lists() -> Lists {
    Store::load(Some(cache_dir().join("lists.json")), MAX_LISTS)
}

pub fn load_lyrics() -> LyricsStore {
    Store::load(Some(cache_dir().join("lyrics.json")), MAX_LYRICS)
}

/// `true` if a list may be cached (not too long).
pub fn cacheable(items: &[Track]) -> bool {
    items.len() <= MAX_LIST_LEN
}

/// Writes `bytes` to `path` readable only by you, via a temporary file and a
/// rename, so a crash never leaves a broken file. Errors are ignored: a cache
/// that cannot be saved is simply loaded again next time.
pub fn write_private(path: &Path, bytes: &[u8]) {
    let Some(dir) = path.parent() else { return };
    if config::private_dir(dir).is_err() {
        return;
    }
    let temp = path.with_extension("tmp");
    let _ = fs::remove_file(&temp);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| file.write_all(bytes));
    if written.is_ok() {
        let _ = fs::rename(&temp, path);
    } else {
        let _ = fs::remove_file(&temp);
    }
}

// ── Album art ────────────────────────────────────────────────────────────────

/// FNV-1a: a small hash that stays the same in every riff version (file names).
fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Where the album art from `url` is (or would be) stored.
pub fn art_path(url: &str) -> PathBuf {
    cache_dir().join("art").join(format!("{:016x}.img", stable_hash(url)))
}

/// Saves album art and keeps the folder under [`MAX_ART_FILES`] (oldest go).
/// Runs on a blocking thread (file system work).
pub fn save_art(url: &str, bytes: &[u8]) {
    let path = art_path(url);
    write_private(&path, bytes);
    let Some(dir) = path.parent() else { return };
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = read
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    if files.len() > MAX_ART_FILES {
        files.sort();
        for (_, old) in &files[..files.len() - MAX_ART_FILES] {
            let _ = fs::remove_file(old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(title: &str) -> Track {
        Track { id: title.into(), title: title.into(), ..Track::default() }
    }

    #[test]
    fn keeps_the_most_recently_used() {
        let mut store: Lists = Store::load(None, 2);
        store.put("a".into(), vec![track("1")]);
        store.put("b".into(), vec![track("2")]);
        assert!(store.get("a").is_some()); // "a" is now newer than "b"
        store.put("c".into(), vec![track("3")]);
        assert!(store.get("b").is_none());
        assert!(store.get("a").is_some() && store.get("c").is_some());
    }

    #[test]
    fn saves_and_loads_again() {
        let dir = std::env::temp_dir().join(format!("riff-cache-test-{}", std::process::id()));
        let path = dir.join("lists.json");
        let mut store: Lists = Store::load(Some(path.clone()), 10);
        store.put("albums".into(), vec![track("Kesariya")]);
        let (target, bytes) = store.take_snapshot().unwrap();
        assert!(store.take_snapshot().is_none()); // nothing new
        write_private(&target, &bytes);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        let mut again: Lists = Store::load(Some(path.clone()), 10);
        assert_eq!(again.get("albums").unwrap()[0].title, "Kesariya");
        fs::write(&path, b"{ broken").unwrap();
        let mut broken: Lists = Store::load(Some(path), 10);
        assert!(broken.get("albums").is_none()); // damaged file = empty cache
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn art_names_are_stable() {
        assert_eq!(stable_hash("a"), 0xaf63_dc4c_8601_ec8c); // FNV-1a reference value
        assert_ne!(art_path("https://x/1.jpg"), art_path("https://x/2.jpg"));
    }
}
