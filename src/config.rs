//! Fixed settings and file locations used by riff.
//!
//! Everything riff stores lives under `~/.local/share/riff/`:
//!
//! ```text
//! ~/.local/share/riff/
//! ├── browser/          # private browser profile (Apple Music login, cookies, Widevine)
//! ├── search_history    # your last searches, one per line (↑/↓ in the search box)
//! └── token.json        # cached Apple Music web token (renewed automatically)
//!
//! Your own settings (colors, keys, …) are in `~/.config/riff/config.toml`,
//! see `settings.rs`.
//! ```
//!
//! Change the constants below if you want a different port or window class.

use std::path::PathBuf;

/// Local port the hidden browser opens for the Chrome DevTools Protocol (CDP).
/// riff talks to the browser through this port. Only reachable from this computer.
pub const DEBUG_PORT: u16 = 9333;

/// Window class of the visible window opened by `riff login`.
pub const LOGIN_CLASS: &str = "riff-login";

/// Apple's full web app. Used for `riff login` and, once, to get a web token.
pub const MUSIC_URL: &str = "https://music.apple.com/";

/// "Light mode" page: a tiny text file on the same site. riff loads only the
/// MusicKit player into it, which saves several hundred MB compared to the
/// full web app. Same site = same login cookies and a valid web token.
pub const LIGHT_URL: &str = "https://music.apple.com/robots.txt";

/// Apple's official MusicKit JS v3 player script.
pub const MUSICKIT_JS: &str = "https://js-cdn.music.apple.com/musickit/v3/musickit.js";

/// Browsers riff looks for in `$PATH`, in this order.
/// They must be Chromium based (DevTools Protocol) and support Widevine (DRM).
/// Set the `RIFF_BROWSER` environment variable to use any other path.
pub const BROWSER_CANDIDATES: &[&str] =
    &["brave", "brave-browser", "google-chrome-stable", "google-chrome", "chromium"];

/// Root data folder: `~/.local/share/riff`.
pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".local/share")).join("riff")
}

/// Private browser profile folder: `~/.local/share/riff/browser`.
/// It is separate from your normal browser, so riff never touches your own tabs.
pub fn profile_dir() -> PathBuf {
    data_dir().join("browser")
}

/// Cached web token: `~/.local/share/riff/token.json`.
pub fn token_file() -> PathBuf {
    data_dir().join("token.json")
}

/// Your last searches: `~/.local/share/riff/search_history`.
pub fn search_history_file() -> PathBuf {
    data_dir().join("search_history")
}
