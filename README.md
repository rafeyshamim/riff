# riff

Apple Music in your terminal: play, pause, search, playlists, queue, big album art and synced lyrics.

![riff playing a song: search results, album art and synced lyrics](docs/screenshots/playing.png)

| Your library (opens instantly from the cache) | Keys (press `?`) |
|---|---|
| ![Albums list](docs/screenshots/albums.png) | ![Help popup with all keys](docs/screenshots/help.png) |

## Install

Needs Linux (x86_64 or aarch64), an Apple Music subscription, and Brave,
Chrome or Chromium (Apple's DRM only plays inside such a browser).

```sh
curl -fsSL https://raw.githubusercontent.com/rafeyshamim/riff/main/install.sh | sh
riff login    # once: sign in, then close the window
riff
```

The script downloads the latest release for your CPU, checks its SHA-256 and
installs it to `~/.local/bin` (`RIFF_INSTALL_DIR` changes that). Nothing runs
as root. To uninstall: `riff stop`, then delete `~/.local/bin/riff`,
`~/.local/share/riff`, `~/.config/riff` and `~/.local/state/riff`.

From source: `cargo install --locked --path .` (see [Build](#build)).

> riff is an unofficial client. It plays music through Apple's own web player
> (MusicKit JS) with your own subscription; it does not download or copy songs.
> Use it within Apple's terms of service.

## How it works

Apple Music songs are DRM protected, so no terminal program can decode them directly.
riff keeps a **hidden browser** on music.apple.com (Apple's own MusicKit
player plays the sound there) and remote-controls it.

Two processes: the TUI, and a small background **daemon** (`riff daemon`,
started automatically) that owns the browser. That is why music and media keys
keep working after you close the TUI with `d`.

**Light mode:** instead of Apple's heavy web app, the window shows a tiny page
(`music.apple.com/robots.txt`) with only the MusicKit player loaded into it. The web
app opens just once (and about every 70 days) to read Apple's web token, which is
saved in `~/.local/share/riff/token.json`.

```
riff (TUI) ──Unix socket──▶ riff daemon ══pipe (DevTools Protocol)══▶ headless Brave ──▶ Apple Music
   │          (0600, you only)      │                      (music.apple.com/robots.txt + MusicKit JS)
   └──▶ LRCLIB (lyrics)             └──▶ MPRIS (media keys, Noctalia bar, playerctl)
```

- Free: no Apple Developer account, no Cider. You need an Apple Music subscription.
- The browser uses its **own profile** (`~/.local/share/riff/browser`), separate from
  your normal Brave.
- The browser runs **headless** (`--headless=new`): no window on any desktop.
  Widevine (DRM) and sound through PipeWire work the same.
- **No network port**: the browser is controlled through a pipe
  (`--remote-debugging-pipe`), and the TUI talks to the daemon through
  `$XDG_RUNTIME_DIR/riff/riff.sock` (folder 0700, socket 0600, and the daemon
  checks that every client is the same user). riff's data folders are 0700 and
  the token file 0600.
- The browser dies with the daemon, even if the daemon crashes
  (`PR_SET_PDEATHSIG`), and a leftover one is cleaned up on the next start.
- **Instant lists:** your library (Recently Played, Albums, Artists, the songs
  of your first 20 playlists) is loaded in the background when riff opens and
  every 15 minutes, and saved in `~/.cache/riff` (0700). A list opens from there
  in milliseconds and is refreshed quietly. The lyrics and album art of the next
  song are loaded ahead too. Limits: 100 lists, 500 lyrics, 200 pictures
  (oldest go first). Deleting `~/.cache/riff` is always safe; `riff login`
  clears it (it may be another account).
- **Session refresh** (details in `src/token.rs`): every 3 days (or when the
  web token expires within 7 days) the daemon opens Apple's web app in a hidden
  second tab, which renews the login cookie and gives a fresh web token, then
  closes it. Start-up never waits for this and the music keeps playing; the
  browser keeps ~30 MB more until its next restart. Only without any usable
  token (first start, or Apple rejected the login) does start-up wait for it.
  If Apple stops accepting the login while riff runs, riff refreshes once by
  itself; if that fails it asks for `riff login`.
- **"Not signed in"**: quit with `q`, run `riff login`, sign in, close the window.
- **Player won't start after a long time**: `rm ~/.local/share/riff/token.json` and
  start riff again (it fetches a fresh web token).
- **No sound**: run `riff login`, play a song in the window; if Brave asks to enable
  Widevine, allow it.
- **Not signed in even after the automatic refresh**: run `riff login` again.
- **"`riff login` is open"**: close the login window first.
- **"the running player is riff X, this is riff Y"** (after an update): `riff stop`, then `riff`.
- **Debug**: `riff status`, `riff eval "location.href"`, and the daemon log
  `~/.local/state/riff/daemon.log` (new for each start; contains no tokens).
