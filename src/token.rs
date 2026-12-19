//! The Apple Music web token, saved so light mode can start without the web app.
//!
//! MusicKit needs a "developer token" (a signed JWT). Apple's own web app has
//! one that is valid for about 70 days. riff reads it from the web app once,
//! saves it to `~/.local/share/riff/token.json`, and fetches a new one when it
//! is about to expire (or when Apple rejects it).

use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config;

/// Tokens closer than this to expiry are renewed (1 day, in seconds).
const RENEW_BEFORE: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebToken {
    pub token: String,
    /// Expiry time, in seconds since 1970 (the JWT `exp` field).
    pub exp: u64,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `true` when the token is still valid for at least a day.
pub fn is_fresh(token: &WebToken) -> bool {
    !token.token.is_empty() && token.exp > now() + RENEW_BEFORE
}

/// The saved token, if there is one that is still fresh.
pub fn load() -> Option<WebToken> {
    let text = fs::read_to_string(config::token_file()).ok()?;
    let token: WebToken = serde_json::from_str(&text).ok()?;
    is_fresh(&token).then_some(token)
}

pub fn save(token: &WebToken) -> Result<()> {
    fs::create_dir_all(config::data_dir())?;
    fs::write(config::token_file(), serde_json::to_string_pretty(token)?)?;
    Ok(())
}

/// Forgets the saved token (for example after Apple rejected it).
pub fn clear() {
    let _ = fs::remove_file(config::token_file());
}
