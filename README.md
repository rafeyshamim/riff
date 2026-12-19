# riff

Apple Music in your terminal: play, pause, search, playlists, queue, big album art and synced lyrics.

```
┌ Library ───────────┐┌ Search: arijit (30) ─────────────┐┌ Lyrics ─────────────┐
│ ⌕ Search           ││ ♪ Gehra Hua — Arijit Singh  4:12 ││    previous line    │
│ ≡ Queue            ││ ♪ Tum Hi Ho — Arijit Singh  4:22 ││  ▸ current line ◂   │
│ ☰ My Playlist      ││ ◉ Aashiqui 2 — Mithoon           ││    next line        │
└────────────────────┘└──────────────────────────────────┘└─────────────────────┘
┌ Now Playing ───────────────────────────────────────────────────────────────────┐
│ ▶ Tum Hi Ho — Arijit Singh · Aashiqui 2              vol  80%  shuffle  repeat │
│ 1:23 / 4:22 ━━━━━━━━━━━━━━━━━━━━──────────────────────────────────────────────── │
└────────────────────────────────────────────────────────────────────────────────┘
```

## How it works

Apple Music songs are DRM protected, so no terminal program can decode them directly.
riff keeps a **hidden browser window** on music.apple.com (Apple's own MusicKit
player plays the sound there) and remote-controls it.

**Light mode:** instead of Apple's heavy web app, the window shows a tiny page
(`music.apple.com/robots.txt`) with only the MusicKit player loaded into it. The web
app opens just once (and about every 70 days) to read Apple's web token, which is
saved in `~/.local/share/riff/token.json`.

```
riff (Rust TUI) ──Chrome DevTools Protocol──▶ hidden Brave window ──▶ Apple Music
      │                                (music.apple.com/robots.txt + MusicKit JS)
      ├──▶ LRCLIB (free synced lyrics)
      └──▶ MPRIS (media keys, Noctalia bar, playerctl)
```

- Free: no Apple Developer account, no Cider. You need an Apple Music subscription.
- The browser uses its **own profile** (`~/.local/share/riff/browser`), separate from
  your normal Brave.
- The browser runs **headless** (`--headless=new`): no window on any desktop.
  Widevine (DRM) and sound through PipeWire work the same.
- **Session refresh** (details in `src/token.rs`): Apple's web app is opened
  briefly at start-up when the web token expires within 7 days or the login
  cookie was last refreshed more than 3 days ago. A running (detached) player is
  never restarted for this. If Apple stops accepting the login while riff runs,
  riff refreshes once by itself; if that fails it asks for `riff login`.

## Usage

```sh
riff login    # first time: sign in to Apple Music in the window, then close it
riff          # open the player
riff stop     # stop music that keeps playing after `d`
riff status   # print what is playing
```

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
| `[` / `]`      | lyrics timing -/+ 0.5 s            |
| `q`            | quit and stop music                |
| `d`            | quit, keep music playing (detach)  |

## Code map

Each file starts with a comment that explains it. Read them in this order:

```
src/
├── main.rs     command line + main loop (keys, events, redraw)
├── config.rs   port 9333, paths, window class, browser list
├── settings.rs your config.toml: colors, keys, limits (with tests)  ← easy settings
├── browser.rs  start / find / stop the hidden browser, Widevine setup
├── cdp.rs      tiny DevTools Protocol client (WebSocket + JSON)
├── player.rs   light-mode start-up + every Apple Music command (MusicKit JS)
├── token.rs    saved web token + session refresh schedule (with tests)
├── lyrics.rs   LRCLIB lookup + LRC parser (with tests)
├── mpris.rs    media keys / bar integration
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
cargo test    # lyrics parser tests
cargo fmt     # format (settings in rustfmt.toml)
```

Dependencies (all Rust crates, pulled by cargo): ratatui + crossterm (TUI), ratatui-image + image
(album art: kitty / sixel / iTerm2 graphics, colored blocks elsewhere), tokio (async),
tokio-tungstenite (WebSocket), reqwest (HTTP), serde/serde_json, mpris-server (D-Bus), dirs, anyhow.
At runtime: Brave, Chrome or Chromium.

## Memory use

Measured as PSS while playing:

| mode                         | RAM        |
|------------------------------|------------|
| full web app (old)           | ~990 MB    |
| light mode (now)             | ~550–570 MB |

What is left is mostly Brave itself (~200 MB) and its audio/network/DRM helper
processes. riff's own TUI uses a few MB.

## Troubleshooting

- **"Not signed in"**: quit with `q`, run `riff login`, sign in, close the window.
- **Player won't start after a long time**: `rm ~/.local/share/riff/token.json` and
  start riff again (it fetches a fresh web token).
- **No sound**: run `riff login`, play a song in the window; if Brave asks to enable
  Widevine, allow it.
- **Not signed in even after the automatic refresh**: run `riff login` again.
- **"browser profile is in use"**: the `riff login` window is still open; close it.
- **Debug**: `riff status`, `riff eval "location.href"`.
