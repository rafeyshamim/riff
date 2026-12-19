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
//! While the player runs, its private socket and lock files live in
//! `$XDG_RUNTIME_DIR/riff/` (only you can open that folder):
//!
//! ```text
//! /run/user/1000/riff/
//! ├── riff.sock     # the daemon listens here (TUI, `riff status`, `riff stop`)
//! ├── daemon.lock   # held by the running daemon (only one at a time)
//! └── login.lock    # held while `riff login` is open
//! ```
//!
//! The daemon's log is `~/.local/state/riff/daemon.log`.

use std::{
    fs::{self, DirBuilder},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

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

/// Folder for the socket and lock files (see the top of this file).
/// `$XDG_RUNTIME_DIR/riff`, or `~/.local/share/riff/run` without it.
pub fn runtime_dir() -> PathBuf {
    dirs::runtime_dir().map(|dir| dir.join("riff")).unwrap_or_else(|| data_dir().join("run"))
}

/// The daemon's socket.
pub fn socket_path() -> PathBuf {
    runtime_dir().join("riff.sock")
}

/// Lock file held by the running daemon.
pub fn daemon_lock_path() -> PathBuf {
    runtime_dir().join("daemon.lock")
}

/// Lock file held while `riff login` is open.
pub fn login_lock_path() -> PathBuf {
    runtime_dir().join("login.lock")
}

/// The daemon's log: `~/.local/state/riff/daemon.log`.
pub fn log_file() -> PathBuf {
    dirs::state_dir().unwrap_or_else(|| data_dir().join("state")).join("riff").join("daemon.log")
}

/// Creates `dir` (and missing parents) so that only you can open it (0700),
/// and checks that it really is yours. Refuses a symlink or a folder owned by
/// another user, which could let them read or replace riff's files.
pub fn private_dir(dir: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("could not create {}", dir.display()))?;
    let meta = fs::symlink_metadata(dir)?;
    // SAFETY: plain syscall without arguments.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != me {
        bail!("{} is not a folder owned by you; refusing to use it", dir.display());
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Takes an exclusive lock on `path` (created 0600) without waiting.
/// `Ok(Some(file))`: locked until `file` is dropped (or the process ends).
/// `Ok(None)`: another process holds it.
pub fn try_lock(path: &Path) -> Result<Option<fs::File>> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    // SAFETY: plain syscall on a descriptor owned by `file`.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(error).with_context(|| format!("could not lock {}", path.display()))
    }
}
