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

## Usage

```sh
riff login    # first time: sign in to Apple Music in the window, then close it
riff          # open the player
riff stop     # stop music that keeps playing after `d`
riff status   # print what is playing
```

Control the music from any terminal, without opening the player:

```sh
riff play kesariya   # search and play the first song found
riff pause           # riff play resumes; riff toggle switches
riff next            # riff prev: previous song
riff now             # ▶ Kesariya — Arijit Singh  1:12 / 4:28  vol 40%
riff vol +10         # or riff vol 40, riff vol -10, riff vol (show)
riff seek 1:30       # or riff seek +10, riff seek -10
riff shuffle on      # on | off | (nothing: toggle)
riff repeat all      # off | one | all | (nothing: next mode)
riff like            # riff unlike
riff search "tum hi ho"
riff queue
```

`play`, `search` start the player if needed; the others only act on music
that is already playing.

The sidebar has Search, Queue, Recently Played, Albums, Artists and your
playlists. Media keys, `playerctl` and bars (MPRIS) can play/pause, skip,
seek, drag the position slider, and set volume, shuffle and repeat.
Lyrics in Latin letters (Hinglish) are preferred over Devanagari/Urdu script,
which terminals cannot draw properly.

### Settings

`riff config` creates `~/.config/riff/config.toml` with every option and its
default: colors, album art size, lyrics script preference, search / queue
limits and all keys. Delete a line to get its default back. Mistakes (unknown
color, key used twice, typo in a name) are reported before riff starts.

In the search box, `↑` / `↓` bring back earlier searches (saved in
`~/.local/share/riff/search_history`), `Ctrl+U` clears it.

### Pet

Give riff a small ASCII pet in the corner of the sidebar. It is off until you
name it in `~/.config/riff/config.toml`:

```toml
[pet]
name = "Koki"   # empty = no pet
kind = "cat"    # cat | bunny | blob
talk = true     # speech bubbles now and then
```

It dances while music plays, sings along to synced lyrics, falls asleep after
5 minutes of pause, cheers when you like a song, looks surprised when you skip
quickly, and says something now and then (at most once every 45 seconds).
Press `P` to pet it. It uses no extra timers or threads.

**Add your own pet:** copy `src/pet/kinds/cat.rs` to `src/pet/kinds/<id>.rs`,
draw your frames (4 lines, up to 12 columns, single-width characters), add
`pub mod <id>;` to `src/pet/kinds/mod.rs` and the constant to `ALL` in
`src/pet/species.rs`. Only `idle` is required; `cargo test` checks the art.

### Keys (press `?` inside riff)

| key            | action                             |
|----------------|------------------------------------|
| `space`        | play / pause                       |
| `n` / `p`      | next / previous                    |
| `←` / `→`      | seek 10 s                          |
| `+` / `-`      | volume                             |
| `s` / `r`      | shuffle / repeat (off → all → one) |
| `/`            | search                             |
| `j` `k` `g` `G`| move, top, bottom                  |
| `Enter` / `l`  | open or play                       |
| `h` / `Esc`    | back                               |
| `Tab`          | switch panel                       |
| `u`            | refresh                            |
| `L`            | like / unlike (selected or playing)|
| `a`            | add song to one of your playlists  |
| `J` / `K`      | scroll lyrics                      |
| `P`            | pet your pet (when it is on)       |
| `[` / `]`      | lyrics timing -/+ 0.5 s            |
| `q`            | quit and stop music                |
| `d`            | quit, keep music playing (detach)  |

## Code map

Each file starts with a comment that explains it. Read them in this order:

```
src/
├── main.rs     command line + TUI main loop (keys, events, redraw)
├── config.rs   paths, private folders (0700), lock files, browser list
├── settings.rs your config.toml: colors, keys, limits (with tests)  ← easy settings
├── cache.rs    disk cache (~/.cache/riff): lists, lyrics, album art
├── daemon.rs   background process: socket server, state poller, MPRIS
├── ipc.rs      messages between TUI and daemon, one JSON per line (with tests)
├── cli.rs      terminal commands: riff play/pause/next/vol/seek/…
├── client.rs   TUI side of the socket; starts the daemon when needed
├── browser.rs  start / stop the hidden browser (pipe, process group), Widevine setup
├── cdp.rs      tiny DevTools Protocol client over the pipe (with tests)
├── player.rs   light-mode start-up + every Apple Music command (MusicKit JS)
├── token.rs    saved web token + session refresh schedule (with tests)
├── lyrics.rs   LRCLIB lookup + LRC parser (with tests)
├── mpris.rs    media keys / bar integration (runs in the daemon)
├── pet/        the sidebar pet: mod.rs (moods, bubbles), species.rs (registry),
│               kinds/ (one file of ASCII art per pet), lines.rs (what it says)
├── app.rs      app state, what each key does (with tests)
└── ui.rs       drawing; colors come from settings (with render tests)
```

### Common changes

| I want to…                    | change                                               |
|-------------------------------|------------------------------------------------------|
| change a key, colors, art size | `riff config`, then edit `~/.config/riff/config.toml` |
| add a new key action          | `Action` + `ACTIONS` + `DEFAULT_FILE` in `src/settings.rs`, `on_key` in `src/app.rs`, `HELP_ROWS` in `src/ui.rs` |
| seek / volume step            | `SEEK_STEP` / `VOLUME_STEP` in `src/app.rs`          |
| add a MusicKit feature        | copy a function in `src/player.rs`                   |
| use another browser           | `RIFF_BROWSER=/path/to/chrome riff`                  |
| try JavaScript in the player  | `riff eval "MusicKit.getInstance().volume"`          |

## Build

```sh
cargo build --release
install -m755 target/release/riff ~/.local/bin/riff
cargo test    # unit + UI tests (no browser needed)
cargo fmt     # format (settings in rustfmt.toml)
```

Dependencies (all Rust crates, pulled by cargo): ratatui + crossterm (TUI), ratatui-image + image
(album art: kitty / sixel / iTerm2 graphics, colored blocks elsewhere), tokio (async),
reqwest (HTTP), serde/serde_json, toml, mpris-server (D-Bus), libc, dirs, anyhow.

Releases: pushing a tag `v*` runs `.github/workflows/release.yml`, which builds
x86_64 and aarch64 binaries and publishes them with a `SHA256SUMS` file
(used by `install.sh`). `.github/workflows/ci.yml` checks format, lints and tests.
At runtime: Brave, Chrome or Chromium.

## Memory use

Measured as PSS while playing:

| mode                         | RAM        |
|------------------------------|------------|
| full web app (old)           | ~990 MB    |
| light mode (now)             | ~550–570 MB |

What is left is mostly Brave itself (~200 MB) and its audio/network/DRM helper
processes. riff itself is small: the TUI ~14 MB and the daemon ~10 MB RSS
(with 438 albums and 350 artists loaded).

## Troubleshooting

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

## License

[MIT](LICENSE)
