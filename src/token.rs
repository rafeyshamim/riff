//! The Apple Music web token and the "session refresh" schedule.
//!
//! MusicKit needs a "developer token" (a signed JWT). Apple's own web app has
//! one that is valid for about 70 days. riff reads it from the web app, saves
//! it to `~/.local/share/riff/token.json`, and renews it before it expires.
//!
//! Opening the web app also lets Apple refresh your login cookie
//! (`media-user-token`). Light mode never opens it, so riff does a
//! "session refresh" (open the web app once, then go back to light mode):
//!
//! ```text
//!                         token left        last refresh     player running?
//! must refresh (now)      < 1 day           any              any
//! refresh due (at start)  < 7 days    OR    > 3 days ago*    only when NOT running
//!                                           * only if you are signed in
//! ```
//!
//! A refresh restarts the hidden browser, so it never happens while a
//! detached player is playing music, unless the token is about to expire.

use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config;

const DAY: u64 = 24 * 60 * 60;
/// Below this much validity the token is unusable and must be renewed.
const MUST_RENEW: u64 = DAY;
/// Below this much validity the token is renewed at the next cold start.
const RENEW_SOON: u64 = 7 * DAY;
/// The login cookie is refreshed at a cold start if older than this.
const SESSION_MAX_AGE: u64 = 3 * DAY;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebToken {
    pub token: String,
    /// Expiry time, in seconds since 1970 (the JWT `exp` field).
    pub exp: u64,
    /// When the web app was last opened (session refresh), seconds since 1970.
    /// Missing in files from older riff versions, which counts as "long ago".
    #[serde(default)]
    pub refreshed_at: u64,
    /// You were signed in at the last refresh. Without a login there is no
    /// cookie to keep fresh, so the 3-day session refresh is skipped.
    #[serde(default = "default_true")]
    pub logged_in: bool,
}

fn default_true() -> bool {
    true
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl WebToken {
    /// Valid for at least one more day.
    pub fn is_usable(&self) -> bool {
        !self.token.is_empty() && self.exp > now() + MUST_RENEW
    }

    /// Should be renewed: the daemon then refreshes the session in a hidden tab.
    pub fn refresh_due(&self) -> bool {
        self.exp <= now() + RENEW_SOON
            || (self.logged_in && now().saturating_sub(self.refreshed_at) > SESSION_MAX_AGE)
    }
}

/// The saved token, whatever its age (check with the methods above).
pub fn load() -> Option<WebToken> {
    let text = fs::read_to_string(config::token_file()).ok()?;
    serde_json::from_str(&text).ok()
}

/// Saves the token, readable only by you (0600). Written to a temporary file
/// first and then renamed, so a crash never leaves a half-written file.
pub fn save(token: &WebToken) -> Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    config::private_dir(&config::data_dir())?;
    let path = config::token_file();
    let temp = path.with_extension("json.tmp");
    // A leftover temp file may have other permissions: start fresh.
    let _ = fs::remove_file(&temp);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
    file.write_all(serde_json::to_string_pretty(token)?.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temp, &path)?;
    Ok(())
}

/// Forgets the saved token (for example after Apple rejected it).
pub fn clear() {
    let _ = fs::remove_file(config::token_file());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(exp_in: u64, refreshed_ago: u64) -> WebToken {
        WebToken {
            token: "x".into(),
            exp: now() + exp_in,
            refreshed_at: now() - refreshed_ago,
            logged_in: true,
        }
    }

    #[test]
    fn schedule() {
        assert!(!token(30 * DAY, DAY).refresh_due()); // fresh
        assert!(token(5 * DAY, DAY).refresh_due()); // expires within 7 days
        assert!(token(30 * DAY, 4 * DAY).refresh_due()); // login cookie old
        assert!(token(5 * DAY, 0).is_usable());
        assert!(!token(DAY / 2, 0).is_usable()); // expires within a day
        let signed_out = WebToken { logged_in: false, ..token(30 * DAY, 4 * DAY) };
        assert!(!signed_out.refresh_due()); // no login cookie to refresh
    }
}
