//! Lyrics from LRCLIB (https://lrclib.net), a free and open lyrics database.
//!
//! LRCLIB returns "synced" lyrics in LRC format, one timestamp per line:
//!
//! ```text
//! [00:12.34] First line of the song
//! [00:15.80] Second line
//! ```
//!
//! The UI highlights the line whose timestamp has just passed.

use std::time::Duration;

use anyhow::{Result, bail};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};

const API: &str = "https://lrclib.net/api";

/// Largest LRCLIB answer riff reads. Real ones are a few kB.
const MAX_ANSWER: usize = 2 * 1024 * 1024;

/// Reads a response body, but at most `max` bytes: a broken or hostile server
/// cannot fill the memory. Used for lyrics and album art.
pub async fn read_limited(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|length| length > max as u64) {
        anyhow::bail!("answer too large");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            anyhow::bail!("answer too large");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// One lyric line. `time` is in seconds (0 for unsynced lyrics).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub time: f64,
    pub text: String,
}

/// Lyrics of one song.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    /// `true` when every line has a timestamp (karaoke style scrolling).
    pub synced: bool,
}

impl Lyrics {
    /// Index of the line being sung at `position` seconds, if any.
    pub fn current_line(&self, position: f64) -> Option<usize> {
        if !self.synced {
            return None;
        }
        // Number of lines that already started, minus one.
        self.lines.partition_point(|line| line.time <= position).checked_sub(1)
    }
}

/// One LRCLIB record (only the fields riff uses).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
    #[serde(default)]
    instrumental: bool,
}

/// Looks up lyrics. Returns `Ok(None)` when LRCLIB has none for this song.
///
/// Tries, in order, and keeps the best result (synced > plain > instrumental):
/// 1. an exact match (title + artist + album + length),
/// 2. a search with a cleaned-up title and the artist,
/// 3. the same search with only the first artist name.
///
/// Some LRCLIB records are wrongly marked "instrumental", so that flag is only
/// used when no record has any lyrics.
///
/// Lyrics in Latin letters ("Roman", e.g. Hinglish) win over other scripts:
/// terminals cannot join Devanagari or right-to-left Urdu letters properly.
pub async fn fetch(
    http: &reqwest::Client,
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
    prefer_latin: bool,
) -> Result<Option<Lyrics>> {
    let exact = Url::parse_with_params(
        &format!("{API}/get"),
        &[
            ("track_name", title),
            ("artist_name", artist),
            ("album_name", album),
            ("duration", &format!("{}", duration.round() as u64)),
        ],
    )?;
    let get_exact = async {
        let response = http.get(exact).timeout(Duration::from_secs(10)).send().await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let response = response.error_for_status()?;
        let record = serde_json::from_slice::<Record>(&read_limited(response, MAX_ANSWER).await?)?;
        anyhow::Ok(vec![record])
    };
    // The exact lookup and the search run at the same time (about half the wait).
    let (exact, searched) = tokio::join!(get_exact, search(http, title, artist));
    if let (Err(error), Err(_)) = (&exact, &searched) {
        bail!("lyrics lookup failed: {error:#}");
    }
    let mut records = exact.unwrap_or_default();
    records.extend(searched.unwrap_or_default());

    // Nothing good yet: try again with only the first artist name.
    let good_enough = |r: &Record| {
        has_synced(r) && (!prefer_latin || r.synced_lyrics.as_deref().is_some_and(is_latin))
    };
    let first = main_artist(artist);
    if !records.iter().any(good_enough) && first != artist {
        records.extend(search(http, title, first).await?);
    }

    Ok(best(records, prefer_latin))
}

/// LRCLIB search by title (cleaned) and artist.
async fn search(http: &reqwest::Client, title: &str, artist: &str) -> Result<Vec<Record>> {
    let url = Url::parse_with_params(
        &format!("{API}/search"),
        &[("track_name", clean_title(title).as_str()), ("artist_name", artist)],
    )?;
    let response =
        http.get(url).timeout(Duration::from_secs(10)).send().await?.error_for_status()?;
    Ok(serde_json::from_slice(&read_limited(response, MAX_ANSWER).await?)?)
}

fn has_synced(record: &Record) -> bool {
    record.synced_lyrics.as_deref().is_some_and(|text| !parse_lrc(text).is_empty())
}

/// `true` when most letters are Latin (a–z with accents), so the terminal can
/// draw them. Digits, spaces and punctuation are ignored.
fn is_latin(text: &str) -> bool {
    let (mut latin, mut letters) = (0usize, 0usize);
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        if (c as u32) < 0x250 {
            latin += 1; // Basic Latin up to Latin Extended-B
        }
    }
    letters > 0 && latin * 10 >= letters * 8
}

/// The first text in Latin letters (when `latin_first`), or else the first text.
fn pick<'a>(texts: impl Iterator<Item = &'a str> + Clone, latin_first: bool) -> Option<&'a str> {
    let latin = if latin_first { texts.clone().find(|text| is_latin(text)) } else { None };
    latin.or_else(|| texts.into_iter().next())
}

/// Picks the best record: synced lyrics, then plain lyrics, then instrumental.
/// Within each, Latin-letter lyrics come first if `prefer_latin` (see [`is_latin`]).
fn best(records: Vec<Record>, prefer_latin: bool) -> Option<Lyrics> {
    let synced =
        records.iter().filter(|r| has_synced(r)).filter_map(|r| r.synced_lyrics.as_deref());
    if let Some(text) = pick(synced, prefer_latin) {
        return Some(Lyrics { lines: parse_lrc(text), synced: true });
    }
    let plain = pick(
        records
            .iter()
            .filter_map(|r| r.plain_lyrics.as_deref())
            .filter(|text| !text.trim().is_empty()),
        prefer_latin,
    );
    if let Some(text) = plain {
        let lines =
            text.lines().map(|line| Line { time: 0.0, text: line.trim().to_string() }).collect();
        return Some(Lyrics { lines, synced: false });
    }
    records.iter().any(|r| r.instrumental).then(|| Lyrics {
        lines: vec![Line { time: 0.0, text: "♪ Instrumental ♪".into() }],
        synced: false,
    })
}

/// `"Mithoon & Arijit Singh"` → `"Mithoon"`: searches match better on one name.
fn main_artist(artist: &str) -> &str {
    artist.split([',', '&']).next().unwrap_or(artist).trim()
}

/// Parses LRC text. Lines may carry several timestamps (`[00:10.00][01:20.00]text`).
/// Tags such as `[ar:Artist]` are skipped. The result is sorted by time.
pub fn parse_lrc(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(after_bracket) = rest.strip_prefix('[') {
            let Some(end) = after_bracket.find(']') else { break };
            let Some(time) = parse_timestamp(&after_bracket[..end]) else { break };
            times.push(time);
            rest = &after_bracket[end + 1..];
        }
        for time in times {
            lines.push(Line { time, text: rest.trim().to_string() });
        }
    }
    lines.sort_by(|a, b| a.time.total_cmp(&b.time));
    lines
}

/// `"01:23.45"` → `83.45` seconds.
fn parse_timestamp(tag: &str) -> Option<f64> {
    let (minutes, seconds) = tag.split_once(':')?;
    let minutes: f64 = minutes.trim().parse().ok()?;
    let seconds: f64 = seconds.trim().parse().ok()?;
    Some(minutes * 60.0 + seconds)
}

/// Removes parts that often differ between Apple Music and LRCLIB:
/// `"Song (feat. X) [Remastered]"` → `"Song"`.
fn clean_title(title: &str) -> String {
    let cut = title.find(['(', '[']).unwrap_or(title.len());
    let cleaned = title[..cut].split(" - ").next().unwrap_or("").trim();
    if cleaned.is_empty() { title.to_string() } else { cleaned.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_lines_and_tags() {
        let lines = parse_lrc("[ar:Someone]\n[00:01.50] Hello\n[00:00.00][00:03.00]Hey\n");
        let texts: Vec<_> = lines.iter().map(|l| (l.time, l.text.as_str())).collect();
        assert_eq!(texts, vec![(0.0, "Hey"), (1.5, "Hello"), (3.0, "Hey")]);
    }

    #[test]
    fn finds_current_line() {
        let lyrics = Lyrics { lines: parse_lrc("[00:01.00]a\n[00:05.00]b"), synced: true };
        assert_eq!(lyrics.current_line(0.5), None);
        assert_eq!(lyrics.current_line(1.0), Some(0));
        assert_eq!(lyrics.current_line(9.0), Some(1));
    }

    #[test]
    fn prefers_lyrics_over_wrong_instrumental_flag() {
        let wrong = Record { synced_lyrics: None, plain_lyrics: None, instrumental: true };
        let good = Record {
            synced_lyrics: Some("[00:01.00]hello".into()),
            plain_lyrics: None,
            instrumental: false,
        };
        let lyrics = best(vec![wrong, good], true).unwrap();
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines[0].text, "hello");
        assert_eq!(main_artist("Mithoon & Arijit Singh"), "Mithoon");
    }

    #[test]
    fn prefers_latin_letters() {
        let record = |text: &str| Record {
            synced_lyrics: Some(format!("[00:01.00]{text}")),
            plain_lyrics: None,
            instrumental: false,
        };
        let both = || vec![record("तुम ही हो"), record("Tum hi ho")];
        assert_eq!(best(both(), true).unwrap().lines[0].text, "Tum hi ho");
        // Setting off: the first (best matching) record wins.
        assert_eq!(best(both(), false).unwrap().lines[0].text, "तुम ही हो");
        // No Latin version: the other script is still used.
        let lyrics = best(vec![record("बिना माही")], true).unwrap();
        assert_eq!(lyrics.lines[0].text, "बिना माही");
        assert!(is_latin("Café, 2 times!") && !is_latin("ماہی وے"));
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(clean_title("Song (feat. X) [Remastered]"), "Song");
        assert_eq!(clean_title("Song - Live"), "Song");
        assert_eq!(clean_title("(Intro)"), "(Intro)");
    }
}
