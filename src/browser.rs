//! Starting, finding and stopping the hidden browser that actually plays music.
//!
//! Why a browser? Apple Music songs are DRM protected. Only Apple's MusicKit
//! player inside a browser with Widevine can decode them. riff keeps one small
//! browser window open on music.apple.com and remote-controls it.
//!
//! ```text
//! riff ──HTTP──▶ http://127.0.0.1:9333/json/…    (list pages, find the music tab)
//! riff ──WS────▶ ws://127.0.0.1:9333/devtools/…  (run MusicKit commands, see cdp.rs)
//! ```

use std::{
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::{
    cdp::Cdp,
    config::{self, BROWSER_CANDIDATES, DEBUG_PORT, LOGIN_CLASS, MUSIC_URL},
};

/// Base URL of the browser's DevTools HTTP endpoint.
fn devtools_url(path: &str) -> String {
    format!("http://127.0.0.1:{DEBUG_PORT}{path}")
}

// ─── Finding the browser ─────────────────────────────────────────────────────

/// Returns the browser to use: `$RIFF_BROWSER`, or the first candidate in `$PATH`.
pub fn find_browser() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("RIFF_BROWSER") {
        return Ok(PathBuf::from(path));
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for name in BROWSER_CANDIDATES {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    bail!("no supported browser found: install Brave, Chrome or Chromium, or set RIFF_BROWSER")
}

// ─── Preparing the private profile ───────────────────────────────────────────

/// Makes sure the private profile exists and can play DRM music.
///
/// The Widevine module (`WidevineCdm`) normally downloads on its own, which
/// can take a while and, in Brave, needs a click. To skip that we copy it from
/// your normal Brave/Chrome/Chromium profile once, and turn on Brave's opt-in.
pub fn prepare_profile() -> Result<()> {
    let profile = config::profile_dir();
    fs::create_dir_all(&profile)
        .with_context(|| format!("could not create {}", profile.display()))?;

    let widevine = profile.join("WidevineCdm");
    if !widevine.exists() {
        let config_dir = dirs::config_dir().unwrap_or_default();
        let source = ["BraveSoftware/Brave-Browser", "google-chrome", "chromium"]
            .iter()
            .map(|dir| config_dir.join(dir).join("WidevineCdm"))
            .find(|dir| dir.is_dir());
        if let Some(source) = source {
            copy_dir(&source, &widevine)
                .with_context(|| format!("could not copy Widevine from {}", source.display()))?;
        }
    }

    // The browser reads this small file to know which Widevine version to load.
    // The copied one still points at the old profile, so we point it at ours.
    if let Some(version_dir) = newest_widevine_version(&widevine) {
        let marker = widevine.join("latest-component-updated-widevine-cdm");
        fs::write(&marker, json!({ "Path": version_dir }).to_string())?;
    }

    enable_brave_widevine(&profile.join("Local State"))
}

/// Recursively copies a folder (files and sub-folders only).
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Finds the highest version folder (like `4.10.2934.0`) inside `WidevineCdm`.
fn newest_widevine_version(widevine: &Path) -> Option<PathBuf> {
    let version_key = |path: &PathBuf| -> Vec<u64> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        name.split('.').map(|part| part.parse().unwrap_or(0)).collect()
    };
    fs::read_dir(widevine)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.join("manifest.json").is_file())
        .max_by_key(version_key)
}

/// Brave asks before it uses Widevine. This sets the same "yes" in the profile.
/// Other browsers ignore this setting.
fn enable_brave_widevine(local_state: &Path) -> Result<()> {
    let mut state: Value = match fs::read_to_string(local_state) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            // Unknown format: leave the browser's own file alone.
            Err(_) => return Ok(()),
        },
        Err(_) => json!({}),
    };
    if state.pointer("/brave/widevine_opted_in") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    if !state.get("brave").is_some_and(Value::is_object) {
        state["brave"] = json!({});
    }
    state["brave"]["widevine_opted_in"] = Value::Bool(true);
    fs::write(local_state, serde_json::to_string(&state)?)?;
    Ok(())
}

// ─── Launching ───────────────────────────────────────────────────────────────

/// Flags shared by the hidden player and the login window.
/// Both must use the same profile and password store, or the login is lost.
fn common_args() -> Vec<String> {
    vec![
        format!("--user-data-dir={}", config::profile_dir().display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        // Keep cookies in the profile instead of asking for a keyring password.
        "--password-store=basic".into(),
        "--disable-session-crashed-bubble".into(),
        "--hide-crash-restore-bubble".into(),
    ]
}

/// The browser this riff process started: its process id and whether it exited.
/// Used to stop a browser that is still starting (it does not answer CDP yet).
struct Launched {
    pid: u32,
    exited: Arc<AtomicBool>,
}

static LAUNCHED: Mutex<Option<Launched>> = Mutex::new(None);

/// `true` while the browser started by this riff process is still alive.
fn launched_alive() -> bool {
    LAUNCHED.lock().unwrap().as_ref().is_some_and(|l| !l.exited.load(Ordering::SeqCst))
}

/// Stops the browser this riff process started, if it is still running.
/// Safe to call any time; does nothing for a browser started by another riff.
pub fn kill_launched() {
    if let Some(launched) = LAUNCHED.lock().unwrap().as_ref()
        && !launched.exited.load(Ordering::SeqCst)
    {
        // SAFETY: plain syscall. The negative pid targets the browser's own process
        // group (it was started with `process_group(0)`), so all its helper
        // processes stop too. The reaper thread has not seen it exit, so the pid
        // still belongs to our browser and cannot have been reused.
        unsafe {
            libc::kill(-(launched.pid as i32), libc::SIGTERM);
        }
    }
}

/// `true` when another browser process holds the profile (for example the
/// `riff login` window). Chromium keeps a `SingletonLock` link "host-pid".
fn profile_in_use() -> bool {
    let Ok(target) = fs::read_link(config::profile_dir().join("SingletonLock")) else {
        return false;
    };
    let target = target.to_string_lossy();
    let pid = target.rsplit('-').next().and_then(|pid| pid.parse::<u32>().ok());
    pid.is_some_and(|pid| Path::new(&format!("/proc/{pid}")).exists())
}

/// Starts the hidden player on `url` in the background. It keeps running after
/// riff exits when you detach (`d`), and stops with `q` or `riff stop`.
///
/// Headless mode: no window at all, on every desktop. Tested: Widevine (DRM)
/// and sound (PipeWire) work the same as with a window.
pub fn launch_hidden(url: &str) -> Result<()> {
    let browser = find_browser()?;
    let mut args = common_args();
    args.extend([
        "--headless=new".into(),
        format!("--remote-debugging-port={DEBUG_PORT}"),
        // Allow music to start without a click inside the page.
        "--autoplay-policy=no-user-gesture-required".into(),
        // A hidden window must not be slowed down or paused by the browser.
        "--disable-background-timer-throttling".into(),
        "--disable-renderer-backgrounding".into(),
        "--disable-backgrounding-occluded-windows".into(),
        // Memory savers: nothing that a music player does not need.
        "--disable-extensions".into(),
        "--disable-sync".into(),
        "--disable-gpu".into(),
        "--renderer-process-limit=1".into(),
        // HardwareMediaKeyHandling: no second "brave" media player next to riff's
        // own (riff already offers MPRIS, see mpris.rs).
        "--disable-features=Translate,MediaRouter,OptimizationHints,HardwareMediaKeyHandling"
            .into(),
        url.to_string(),
    ]);
    let mut child = Command::new(&browser)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Own process group: closing the terminal does not kill the music.
        .process_group(0)
        .spawn()
        .with_context(|| format!("could not start {}", browser.display()))?;

    // A finished child stays a "zombie" until someone waits for it. This small
    // thread waits, and records the exit for `kill_launched`.
    let exited = Arc::new(AtomicBool::new(false));
    *LAUNCHED.lock().unwrap() = Some(Launched { pid: child.id(), exited: exited.clone() });
    std::thread::Builder::new().name("riff-browser-reaper".into()).spawn(move || {
        let _ = child.wait();
        exited.store(true, Ordering::SeqCst);
    })?;
    Ok(())
}

/// Opens a normal, visible window of the private profile so you can sign in.
/// Blocks until that window is closed.
pub fn run_login() -> Result<()> {
    let browser = find_browser()?;
    // The login uses the full web app, which also refreshes your login cookies.
    let mut args = common_args();
    args.extend([
        // X11 (XWayland) so that `--class` reliably sets the window class.
        "--ozone-platform=x11".into(),
        format!("--class={LOGIN_CLASS}"),
        // App mode: a single window without tabs or toolbar.
        format!("--app={MUSIC_URL}"),
    ]);
    let status = Command::new(&browser)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("could not start {}", browser.display()))?;
    // Closing an app-mode window can end the process with a signal (seen: SIGKILL),
    // so only a real error exit code counts as a failure.
    if status.code().is_some_and(|code| code != 0) {
        bail!("the login window exited with {status}");
    }
    Ok(())
}

// ─── Talking to the running browser ──────────────────────────────────────────

/// `true` when the hidden player is running and answering on [`DEBUG_PORT`].
pub async fn is_running(http: &reqwest::Client) -> bool {
    http.get(devtools_url("/json/version"))
        .timeout(Duration::from_secs(1))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

/// Starts the hidden player on `url` if needed and waits until it answers.
/// A player that is already running is used as it is (whatever page it shows).
pub async fn ensure_running(http: &reqwest::Client, url: &str) -> Result<()> {
    if is_running(http).await {
        return Ok(());
    }
    // A browser we started earlier may still be starting: wait for it instead
    // of starting a second one.
    if !launched_alive() {
        if profile_in_use() {
            bail!("riff's browser profile is in use: close the `riff login` window first");
        }
        prepare_profile()?;
        launch_hidden(url)?;
    }
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if is_running(http).await {
            return Ok(());
        }
        if !launched_alive() {
            bail!("the player browser exited right after starting");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    kill_launched(); // Do not leave a half-started browser behind.
    bail!("the player browser did not start within 20 seconds")
}

/// Returns the WebSocket address of the music.apple.com page.
/// Opens a new one if the window is there but the page is missing.
pub async fn page_ws_url(http: &reqwest::Client) -> Result<String> {
    let started = Instant::now();
    let mut opened_new = false;
    loop {
        let pages: Vec<Value> = http.get(devtools_url("/json/list")).send().await?.json().await?;
        let music_page = pages.iter().find(|page| {
            page["type"] == "page"
                && page["url"].as_str().is_some_and(|url| url.contains("music.apple.com"))
        });
        if let Some(url) = music_page.and_then(|page| page["webSocketDebuggerUrl"].as_str()) {
            return Ok(url.to_string());
        }
        if started.elapsed() > Duration::from_secs(5) && !opened_new {
            // `PUT /json/new?<url>` opens a new page in the browser.
            http.put(devtools_url(&format!("/json/new?{MUSIC_URL}"))).send().await?;
            opened_new = true;
        }
        if started.elapsed() > Duration::from_secs(15) {
            bail!("could not find the Apple Music page in the player browser");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Closes the hidden player cleanly (stops the music) and waits for it to exit.
pub async fn close(http: &reqwest::Client) -> Result<()> {
    if !is_running(http).await {
        return Ok(());
    }
    let version: Value = http.get(devtools_url("/json/version")).send().await?.json().await?;
    let Some(ws_url) = version["webSocketDebuggerUrl"].as_str() else {
        bail!("the player browser did not report its control address");
    };
    let browser = Cdp::connect(ws_url).await?;
    // The browser exits before it can answer, so an error here is expected.
    let _ = browser.call("Browser.close", json!({})).await;

    let started = Instant::now();
    while is_running(http).await && started.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Give the browser a moment to release the profile lock.
    tokio::time::sleep(Duration::from_millis(500)).await;
    Ok(())
}
