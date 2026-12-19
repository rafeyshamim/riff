//! Starting and stopping the hidden browser that actually plays music.
//!
//! Why a browser? Apple Music songs are DRM protected. Only Apple's MusicKit
//! player inside a browser with Widevine can decode them. riff runs one
//! headless (windowless) browser on music.apple.com and remote-controls it.
//!
//! ```text
//! riff daemon ══ pipe (fd 3 / fd 4) ══▶ browser      no network port at all
//!      │
//!      └─ owns the browser process: same process group, killed with the daemon
//! ```
//!
//! Only the daemon (`daemon.rs`) starts the player browser. `riff login`
//! opens a normal window of the same private profile.

use std::{
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::{
    cdp::{Cdp, Page},
    config::{self, BROWSER_CANDIDATES, LIGHT_URL, LOGIN_CLASS, MUSIC_URL},
};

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
    // Only you may read riff's data: the profile holds your Apple Music login.
    // (Older riff versions created these folders readable by everyone.)
    config::private_dir(&config::data_dir())?;
    config::private_dir(&profile)?;
    let token = config::token_file();
    if token.exists() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600))?;
    }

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

/// Flags of the hidden player (besides [`common_args`]).
///
/// Headless mode: no window at all, on every desktop. Tested: Widevine (DRM)
/// and sound (PipeWire) work the same as with a window.
const PLAYER_ARGS: &[&str] = &[
    "--headless=new",
    // Commands come through a pipe (fd 3 / fd 4), not a network port.
    "--remote-debugging-pipe",
    // Allow music to start without a click inside the page.
    "--autoplay-policy=no-user-gesture-required",
    // A hidden window must not be slowed down or paused by the browser.
    "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding",
    "--disable-backgrounding-occluded-windows",
    // Memory savers: nothing that a music player does not need.
    "--disable-extensions",
    "--disable-sync",
    "--disable-gpu",
    "--renderer-process-limit=1",
    // HardwareMediaKeyHandling: no second "brave" media player next to riff's
    // own (riff already offers MPRIS, see mpris.rs).
    "--disable-features=Translate,MediaRouter,OptimizationHints,HardwareMediaKeyHandling",
];

/// One end of a pipe, moved to a file descriptor number of at least 10 so it
/// cannot clash with fd 3 / fd 4 in the child. Closed on exec (`CLOEXEC`).
fn high_fd(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: `fd` is a valid descriptor we own; `F_DUPFD_CLOEXEC` returns a new
    // one (or -1). The original is closed right after, so nothing leaks.
    let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
    let error = io::Error::last_os_error();
    // SAFETY: we own `fd` and never use it again.
    unsafe { libc::close(fd) };
    if moved < 0 {
        return Err(error);
    }
    // SAFETY: `moved` is a fresh descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

/// A pipe: (read end, write end), both `CLOEXEC` and numbered 10 or higher.
fn make_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` has room for the two descriptors `pipe2` writes.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let read = high_fd(fds[0]);
    let write = high_fd(fds[1]);
    Ok((read?, write?))
}

/// Sends `signal` to the whole process group `pgid` (the browser and helpers).
fn kill_group(pgid: u32, signal: libc::c_int) {
    if let Ok(pgid) = i32::try_from(pgid)
        && pgid > 1
    {
        // SAFETY: plain syscall; a negative pid means "this process group".
        unsafe { libc::kill(-pgid, signal) };
    }
}

/// The running player browser. Dropping it stops the browser.
pub struct Browser {
    child: tokio::process::Child,
    pub cdp: Arc<Cdp>,
}

impl Browser {
    /// Starts the hidden player on `url` and waits until it answers.
    ///
    /// Must be called on the daemon's main thread: the browser gets
    /// `PR_SET_PDEATHSIG`, so it is killed if the daemon dies, even by a crash.
    pub async fn launch(url: &str) -> Result<Self> {
        let path = find_browser()?;
        // `riff login` holds this lock while its window uses the profile.
        if config::try_lock(&config::login_lock_path())?.is_none() {
            bail!("`riff login` is open: close the login window first");
        }
        prepare_profile()?;
        stop_orphans().await?;

        // to_browser: we write, the browser reads it as fd 3.
        // from_browser: the browser writes fd 4, we read.
        let (browser_reads, we_write) = make_pipe()?;
        let (we_read, browser_writes) = make_pipe()?;
        let (child_in, child_out) = (browser_reads.as_raw_fd(), browser_writes.as_raw_fd());
        let parent = std::process::id() as libc::pid_t;

        let mut command = tokio::process::Command::new(&path);
        command
            .args(common_args())
            .args(PLAYER_ARGS)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Own process group: the whole browser can be stopped at once, and
            // closing the terminal does not kill the music.
            .process_group(0);
        // SAFETY: only async-signal-safe calls (dup2, prctl, getppid, _exit) run
        // between fork and exec, as `pre_exec` requires.
        unsafe {
            command.pre_exec(move || {
                // The child's ends of the pipes become fd 3 and fd 4 (dup2 clears
                // CLOEXEC on the copies; the originals close at exec).
                if libc::dup2(child_in, 3) < 0 || libc::dup2(child_out, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                // Die with the daemon (the browser ignores a closed pipe).
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 {
                    return Err(io::Error::last_os_error());
                }
                // The daemon died before prctl: do not run without an owner.
                if libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let child =
            command.spawn().with_context(|| format!("could not start {}", path.display()))?;
        // Our copies of the child's ends: close them, or we never see EOF.
        drop((browser_reads, browser_writes));

        let browser = Browser { child, cdp: Arc::new(Cdp::from_pipes(we_write, we_read)?) };
        // The first answer shows the browser is up. If it exits, the pipe closes
        // and this fails at once. Dropping `browser` on error stops it.
        browser
            .cdp
            .call(None, "Browser.getVersion", json!({}))
            .await
            .context("the player browser did not start")?;
        Ok(browser)
    }

    /// `true` while the browser runs and its pipe is open.
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None)) && !self.cdp.is_closed()
    }

    /// Connects to the music.apple.com page, opening one if it is missing.
    pub async fn music_page(&self) -> Result<Page> {
        let started = Instant::now();
        let mut opened_new = false;
        loop {
            let targets = self.cdp.call(None, "Target.getTargets", json!({})).await?;
            let infos = targets["targetInfos"].as_array().cloned().unwrap_or_default();
            let is_music = |t: &&Value, light_only: bool| {
                t["type"] == "page"
                    && t["url"].as_str().is_some_and(|url| {
                        if light_only {
                            url.starts_with(LIGHT_URL)
                        } else {
                            url.contains("music.apple.com")
                        }
                    })
            };
            // The light page first: a second tab may be open for a session refresh.
            let music = infos
                .iter()
                .find(|t| is_music(t, true))
                .or_else(|| infos.iter().find(|t| is_music(t, false)));
            if let Some(target_id) = music.and_then(|t| t["targetId"].as_str()) {
                let attached = self
                    .cdp
                    .call(
                        None,
                        "Target.attachToTarget",
                        json!({ "targetId": target_id, "flatten": true }),
                    )
                    .await?;
                let Some(session) = attached["sessionId"].as_str() else {
                    bail!("the browser did not open a session for the music page");
                };
                // With a pipe, nothing activates the page by itself, and a headless
                // browser does not start media (not even plain audio) on an
                // inactive page: `play()` would hang forever. Found by testing.
                self.cdp
                    .call(None, "Target.activateTarget", json!({ "targetId": target_id }))
                    .await?;
                self.cdp.call(Some(session), "Page.bringToFront", json!({})).await?;
                return Ok(Page { cdp: self.cdp.clone(), session: session.to_string() });
            }
            if started.elapsed() > Duration::from_secs(5) && !opened_new {
                self.cdp.call(None, "Target.createTarget", json!({ "url": MUSIC_URL })).await?;
                opened_new = true;
            }
            if started.elapsed() > Duration::from_secs(15) {
                bail!("could not find the Apple Music page in the player browser");
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Closes the browser cleanly (stops the music) and waits until it exited.
    /// Escalates to SIGTERM and SIGKILL if it hangs.
    pub async fn close(mut self) {
        // The browser exits before it can answer, so an error here is expected.
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            self.cdp.call(None, "Browser.close", json!({})),
        )
        .await;
        for (wait, signal) in [(5, libc::SIGTERM), (3, libc::SIGKILL), (2, 0)] {
            let exited =
                tokio::time::timeout(Duration::from_secs(wait), self.child.wait()).await.is_ok();
            if exited {
                return;
            }
            if signal != 0
                && let Some(pid) = self.child.id()
            {
                kill_group(pid, signal);
            }
        }
    }
}

impl Drop for Browser {
    /// Never leave a browser behind (error paths, panics). After `close` the
    /// child was waited for, `id()` is `None` and nothing is sent.
    fn drop(&mut self) {
        if let Some(pid) = self.child.id() {
            kill_group(pid, libc::SIGTERM);
        }
        // tokio reaps the dropped child in the background: no zombie.
    }
}

// ─── Who uses the profile? ───────────────────────────────────────────────────

/// A process that holds riff's browser profile (Chromium's `SingletonLock`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProfileUser {
    Nobody,
    /// The `riff login` window.
    LoginWindow,
    /// A player browser without an owner: the daemon crashed, or an older riff
    /// version started it. Safe to stop.
    Orphan {
        pid: u32,
    },
}

/// Who holds the profile right now.
fn profile_user() -> ProfileUser {
    let lock = config::profile_dir().join("SingletonLock");
    let Ok(target) = fs::read_link(&lock) else { return ProfileUser::Nobody };
    // The link points to "hostname-pid".
    let Some(pid) = target.to_string_lossy().rsplit('-').next().and_then(|p| p.parse().ok()) else {
        return ProfileUser::Nobody;
    };
    let profile_flag = format!("--user-data-dir={}", config::profile_dir().display());
    match fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(cmdline) => {
            let args: Vec<String> = cmdline
                .split(|&b| b == 0)
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            if !args.contains(&profile_flag) {
                // The pid now belongs to another program: the lock is stale.
                return ProfileUser::Nobody;
            }
            if args.iter().any(|arg| *arg == format!("--class={LOGIN_CLASS}")) {
                ProfileUser::LoginWindow
            } else {
                ProfileUser::Orphan { pid }
            }
        }
        Err(_) => ProfileUser::Nobody, // process gone: stale lock
    }
}

/// Stops a leftover player browser (see [`ProfileUser::Orphan`]), so a new one
/// can use the profile. Fails if the login window is open.
pub async fn stop_orphans() -> Result<()> {
    match profile_user() {
        ProfileUser::Nobody => Ok(()),
        ProfileUser::LoginWindow => {
            bail!("the `riff login` window is open: close it first")
        }
        ProfileUser::Orphan { pid } => {
            // Its process group if it leads one (riff starts it that way).
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let pgrp = stat
                .rsplit(')')
                .next()
                .and_then(|rest| rest.split_whitespace().nth(2))
                .and_then(|p| p.parse::<u32>().ok());
            let kill = |signal| match pgrp {
                Some(group) if group == pid => kill_group(pid, signal),
                // SAFETY: plain syscall on the pid we just checked.
                _ => unsafe {
                    libc::kill(pid as i32, signal);
                },
            };
            kill(libc::SIGTERM);
            let gone = || !Path::new(&format!("/proc/{pid}")).exists();
            let started = Instant::now();
            while !gone() && started.elapsed() < Duration::from_secs(5) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !gone() {
                kill(libc::SIGKILL);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(())
        }
    }
}

/// Opens a normal, visible window of the private profile so you can sign in.
/// Blocks until that window is closed.
pub fn run_login() -> Result<()> {
    let browser = find_browser()?;
    prepare_profile()?;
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
