//! The messages between riff (TUI, `riff status`, …) and the daemon.
//!
//! One JSON object per line over the daemon's Unix socket:
//!
//! ```text
//! client ── {"id":3,"request":{"cmd":"search","term":"arijit","limit":20}}\n ──▶ daemon
//! client ◀── {"id":3,"ok":[{…track…}, …]}\n ─────────────────────────────────── daemon
//! client ◀── {"id":4,"error":"Apple Music is still loading"}\n ──────────────── daemon
//! client ◀── {"event":"shutdown"}\n ──── the player stopped (`q` or `riff stop`)
//! ```
//!
//! Several requests may be in flight; answers carry the request's `id`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::player::Track;

/// Longest line either side accepts. Real messages are a few kB (a queue of
/// 5000 songs is about 1 MB); this stops a broken peer from filling memory.
pub const MAX_LINE: usize = 8 * 1024 * 1024;

/// Everything a client can ask the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Is the daemon there? (Answer: `null`.)
    Ping,
    /// The latest player state (answer: `PlayerState`, or `null` while starting).
    State,
    TogglePlay,
    Play,
    Pause,
    Next,
    Previous,
    SeekBy {
        seconds: f64,
    },
    SeekTo {
        seconds: f64,
    },
    SetVolume {
        volume: f64,
    },
    ToggleShuffle,
    SetShuffle {
        on: bool,
    },
    CycleRepeat,
    SetRepeat {
        mode: u8,
    },
    PlaySong {
        id: String,
    },
    PlaySongs {
        ids: Vec<String>,
        start: usize,
    },
    PlayContainer {
        kind: String,
        id: String,
        start: usize,
        /// The song ids of the list as riff shows it (picks the right song).
        #[serde(default)]
        ids: Vec<String>,
    },
    PlayQueueIndex {
        index: usize,
    },
    Search {
        term: String,
        limit: u32,
    },
    LibraryPlaylists,
    LibraryAlbums,
    LibraryArtists,
    ArtistAlbums {
        id: String,
    },
    RecentSongs,
    TracksOf {
        kind: String,
        id: String,
    },
    Queue {
        limit: u32,
    },
    IsLiked {
        catalog_id: String,
    },
    SetLiked {
        catalog_id: String,
        liked: bool,
    },
    AddToPlaylist {
        playlist_id: String,
        song: Track,
    },
    /// Developer tool (`riff eval`): run JavaScript in the player page.
    Eval {
        code: String,
    },
    /// Stop the music, close the browser and end the daemon.
    Shutdown,
}

/// A request with its id (client → daemon).
#[derive(Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    pub request: Request,
}

/// One line from the daemon: an answer (`id` + `ok`/`error`) or an `event`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

/// Reads one line (without the `\n`). `Ok(None)` at the end of the stream.
/// A line longer than [`MAX_LINE`] is an error (the connection is dropped).
pub async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            // End of stream: a half line without `\n` is dropped.
            return Ok(None);
        }
        let (take, done) = match available.iter().position(|&b| b == b'\n') {
            Some(end) => (end + 1, true),
            None => (available.len(), false),
        };
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if line.len() > MAX_LINE {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too long"));
        }
        if done {
            line.pop(); // the '\n'
            return String::from_utf8(line)
                .map(Some)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_as_json() {
        let request = Request::Search { term: "tum \"hi\" ho\n".into(), limit: 20 };
        let line = serde_json::to_string(&Envelope { id: 3, request: request.clone() }).unwrap();
        assert!(!line.contains('\n')); // one message = one line
        let back: Envelope = serde_json::from_str(&line).unwrap();
        assert_eq!((back.id, back.request), (3, request));
        let shutdown: Envelope =
            serde_json::from_str(r#"{"id":1,"request":{"cmd":"shutdown"}}"#).unwrap();
        assert_eq!(shutdown.request, Request::Shutdown);
        assert!(
            serde_json::from_str::<Envelope>(r#"{"id":1,"request":{"cmd":"rm -rf"}}"#).is_err()
        );
    }

    #[tokio::test]
    async fn reads_lines_and_rejects_huge_ones() {
        let data = b"one\ntwo\npartial".to_vec();
        let mut reader = tokio::io::BufReader::new(&data[..]);
        assert_eq!(read_line(&mut reader).await.unwrap().as_deref(), Some("one"));
        assert_eq!(read_line(&mut reader).await.unwrap().as_deref(), Some("two"));
        assert_eq!(read_line(&mut reader).await.unwrap(), None);

        let huge = vec![b'x'; MAX_LINE + 10];
        let mut reader = tokio::io::BufReader::new(&huge[..]);
        assert!(read_line(&mut reader).await.is_err());
    }
}
