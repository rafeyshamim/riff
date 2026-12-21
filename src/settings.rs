//! Your settings: `~/.config/riff/config.toml` (optional).
//!
//! Every value has a default, so the file may be missing or contain only the
//! lines you want to change. `riff config` writes a file with all defaults.
//!
//! ```text
//! config.toml ──toml──▶ RawSettings (strings, as written)
//!                            │ check: colors, numbers, keys (typos → clear error)
//!                            ▼
//!                        Settings (ready to use: Color, KeyMap, …)
//! ```

use std::{collections::HashMap, fmt, fs, path::PathBuf, str::FromStr};

use anyhow::{Context, Result, bail};
use ratatui::{crossterm::event::KeyCode, style::Color};
use serde::Deserialize;

/// The file with every option and its default value (written by `riff config`).
pub const DEFAULT_FILE: &str = r##"# riff settings. Delete a line to use its default.
# Colors: names (red, darkgray, light-blue, …) use your terminal theme's
# version of that color; "#rrggbb" is exact; 0-255 picks a palette entry.

[colors]
accent = "#fa2d48"   # highlights, focused panel, progress bar
dim = "darkgray"     # artists, durations, hints
status = "yellow"    # footer messages

[artwork]
size = 600           # pixels downloaded (100-3000); bigger = sharper
max_height = 60      # percent of the right column (20-90)

[lyrics]
prefer_latin = true  # Hinglish/Roman lyrics before Devanagari/Urdu

[limits]
search_results = 20  # per type: songs, albums, playlists (1-25)
queue = 500          # songs shown in the Queue list (10-5000)

[pet]
name = ""            # give it a name to turn the pet on, e.g. "Koki"
kind = "cat"         # cat | bunny | blob
talk = true          # speech bubbles now and then

# Keys: a list per action. Single characters ("a", "A", "?") or names:
# space enter esc tab backspace up down left right home end pageup pagedown
[keys]
quit = ["q"]
detach = ["d"]
help = ["?"]
play_pause = ["space"]
next = ["n"]
previous = ["p"]
seek_forward = ["right"]
seek_back = ["left"]
volume_up = ["+", "="]
volume_down = ["-"]
shuffle = ["s"]
repeat = ["r"]
search = ["/"]
switch_panel = ["tab"]
down = ["j", "down"]
up = ["k", "up"]
top = ["g", "home"]
bottom = ["G", "end"]
open = ["enter", "l"]
back = ["h", "backspace", "esc"]
refresh = ["u"]
like = ["L"]
add_to_playlist = ["a"]
lyrics_down = ["J"]
lyrics_up = ["K"]
lyrics_later = ["]"]
lyrics_earlier = ["["]
pet = ["P"]
"##;

/// Something a key can do. The names match the `[keys]` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Quit,
    Detach,
    Help,
    PlayPause,
    Next,
    Previous,
    SeekForward,
    SeekBack,
    VolumeUp,
    VolumeDown,
    Shuffle,
    Repeat,
    Search,
    SwitchPanel,
    Down,
    Up,
    Top,
    Bottom,
    Open,
    Back,
    Refresh,
    Like,
    AddToPlaylist,
    LyricsDown,
    LyricsUp,
    LyricsLater,
    LyricsEarlier,
    Pet,
}

/// Every action and its name in the `[keys]` section.
pub const ACTIONS: &[(Action, &str)] = &[
    (Action::PlayPause, "play_pause"),
    (Action::Next, "next"),
    (Action::Previous, "previous"),
    (Action::SeekForward, "seek_forward"),
    (Action::SeekBack, "seek_back"),
    (Action::VolumeUp, "volume_up"),
    (Action::VolumeDown, "volume_down"),
    (Action::Shuffle, "shuffle"),
    (Action::Repeat, "repeat"),
    (Action::Search, "search"),
    (Action::Down, "down"),
    (Action::Up, "up"),
    (Action::Top, "top"),
    (Action::Bottom, "bottom"),
    (Action::Open, "open"),
    (Action::Back, "back"),
    (Action::SwitchPanel, "switch_panel"),
    (Action::Refresh, "refresh"),
    (Action::Like, "like"),
    (Action::AddToPlaylist, "add_to_playlist"),
    (Action::LyricsDown, "lyrics_down"),
    (Action::LyricsUp, "lyrics_up"),
    (Action::LyricsLater, "lyrics_later"),
    (Action::LyricsEarlier, "lyrics_earlier"),
    (Action::Pet, "pet"),
    (Action::Help, "help"),
    (Action::Quit, "quit"),
    (Action::Detach, "detach"),
];

/// A key without modifiers. Shift is part of the character (`'G'`, `'?'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key(pub KeyCode);

/// Key names usable in the file (besides single characters).
const KEY_NAMES: &[(&str, KeyCode)] = &[
    ("space", KeyCode::Char(' ')),
    ("enter", KeyCode::Enter),
    ("esc", KeyCode::Esc),
    ("tab", KeyCode::Tab),
    ("backspace", KeyCode::Backspace),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pageup", KeyCode::PageUp),
    ("pagedown", KeyCode::PageDown),
];

impl FromStr for Key {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(Key(KeyCode::Char(c)));
        }
        let lower = text.to_lowercase();
        KEY_NAMES
            .iter()
            .find(|(name, _)| *name == lower)
            .map(|(_, code)| Key(*code))
            .ok_or_else(|| format!("unknown key \"{text}\""))
    }
}

impl fmt::Display for Key {
    /// Short form for the help window and footer: `space`, `←`, `G`.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let text = match self.0 {
            KeyCode::Char(' ') => "space".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Left => "←".into(),
            KeyCode::Right => "→".into(),
            KeyCode::Up => "↑".into(),
            KeyCode::Down => "↓".into(),
            KeyCode::Enter => "Enter".into(),
            KeyCode::Esc => "Esc".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Backspace => "Backspace".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::PageUp => "PgUp".into(),
            KeyCode::PageDown => "PgDn".into(),
            other => format!("{other:?}"),
        };
        f.write_str(&text)
    }
}

/// Which key does what.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyMap {
    by_key: HashMap<Key, Action>,
    /// Keys of each action, in the order written (for the help window).
    by_action: HashMap<Action, Vec<Key>>,
}

impl KeyMap {
    /// The action of a pressed key, if it has one.
    pub fn action(&self, code: KeyCode) -> Option<Action> {
        self.by_key.get(&Key(code)).copied()
    }

    /// Keys of an action, e.g. `"j ↓"` (empty if it has none).
    pub fn keys_of(&self, action: Action) -> String {
        let keys = self.by_action.get(&action).map(Vec::as_slice).unwrap_or_default();
        keys.iter().map(Key::to_string).collect::<Vec<_>>().join(" ")
    }

    /// The first key of an action (for short hints), e.g. `"space"`.
    pub fn first_key(&self, action: Action) -> Option<String> {
        self.by_action.get(&action).and_then(|keys| keys.first()).map(Key::to_string)
    }

    /// Builds the map from `name → keys`; missing actions use the defaults.
    fn build(custom: &HashMap<String, Vec<String>>) -> Result<Self> {
        let defaults = default_raw().keys;
        let mut by_key = HashMap::new();
        let mut by_action = HashMap::new();
        for name in custom.keys() {
            if !ACTIONS.iter().any(|(_, known)| known == name) {
                bail!("[keys]: unknown action \"{name}\"");
            }
        }
        for &(action, name) in ACTIONS {
            let texts =
                custom.get(name).or_else(|| defaults.get(name)).cloned().unwrap_or_default();
            let mut keys = Vec::new();
            for text in &texts {
                let key: Key = text.parse().map_err(|e| anyhow::anyhow!("[keys] {name}: {e}"))?;
                if let Some(other) = by_key.insert(key, action) {
                    let other = ACTIONS.iter().find(|(a, _)| *a == other).map_or("?", |a| a.1);
                    bail!("[keys]: \"{text}\" is used for both {other} and {name}");
                }
                keys.push(key);
            }
            by_action.insert(action, keys);
        }
        Ok(Self { by_key, by_action })
    }
}

/// Ready-to-use settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub accent: Color,
    pub dim: Color,
    pub status: Color,
    pub artwork_size: u32,
    pub artwork_max_height: u16,
    pub prefer_latin: bool,
    pub search_results: u32,
    pub queue_limit: u32,
    pub keys: KeyMap,
    /// `None`: no pet (no name in `[pet]`).
    pub pet: Option<PetSettings>,
}

/// The `[pet]` section, when a name is set.
#[derive(Debug, Clone, PartialEq)]
pub struct PetSettings {
    pub name: String,
    /// A species id from `pet::species::ALL` (checked).
    pub kind: &'static str,
    pub talk: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_raw(default_raw()).expect("the built-in defaults are valid")
    }
}

/// The file as written. Each section and value is optional.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettings {
    #[serde(default)]
    colors: RawColors,
    #[serde(default)]
    artwork: RawArtwork,
    #[serde(default)]
    lyrics: RawLyrics,
    #[serde(default)]
    limits: RawLimits,
    #[serde(default)]
    pet: RawPet,
    #[serde(default)]
    keys: HashMap<String, Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPet {
    name: Option<String>,
    kind: Option<String>,
    talk: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawColors {
    accent: Option<String>,
    dim: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArtwork {
    size: Option<u32>,
    max_height: Option<u16>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLyrics {
    prefer_latin: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    search_results: Option<u32>,
    queue: Option<u32>,
}

fn default_raw() -> RawSettings {
    toml::from_str(DEFAULT_FILE).expect("DEFAULT_FILE is valid TOML")
}

/// `value` if it lies in `min..=max`, else a clear error.
fn in_range<T: PartialOrd + fmt::Display>(name: &str, value: T, min: T, max: T) -> Result<T> {
    if value < min || value > max {
        bail!("{name} = {value} is out of range ({min}-{max})");
    }
    Ok(value)
}

impl Settings {
    /// Parses the text of a config file.
    pub fn parse(text: &str) -> Result<Self> {
        Self::from_raw(toml::from_str(text)?)
    }

    fn from_raw(raw: RawSettings) -> Result<Self> {
        // Values left out fall back to the defaults in DEFAULT_FILE.
        let RawSettings { colors, artwork, lyrics, limits, .. } = default_raw();
        let color =
            |name: &str, custom: &Option<String>, default: Option<String>| -> Result<Color> {
                let text = custom.clone().or(default).unwrap_or_default();
                Color::from_str(&text)
                    .map_err(|_| anyhow::anyhow!("[colors] {name}: unknown color \"{text}\""))
            };
        Ok(Self {
            accent: color("accent", &raw.colors.accent, colors.accent)?,
            dim: color("dim", &raw.colors.dim, colors.dim)?,
            status: color("status", &raw.colors.status, colors.status)?,
            artwork_size: in_range(
                "[artwork] size",
                raw.artwork.size.or(artwork.size).unwrap_or(600),
                100,
                3000,
            )?,
            artwork_max_height: in_range(
                "[artwork] max_height",
                raw.artwork.max_height.or(artwork.max_height).unwrap_or(60),
                20,
                90,
            )?,
            prefer_latin: raw.lyrics.prefer_latin.or(lyrics.prefer_latin).unwrap_or(true),
            search_results: in_range(
                "[limits] search_results",
                raw.limits.search_results.or(limits.search_results).unwrap_or(20),
                1,
                25,
            )?,
            queue_limit: in_range(
                "[limits] queue",
                raw.limits.queue.or(limits.queue).unwrap_or(500),
                10,
                5000,
            )?,
            keys: KeyMap::build(&raw.keys)?,
            pet: pet_settings(raw.pet)?,
        })
    }
}

/// Longest pet name (it is shown in a small corner).
const MAX_PET_NAME: usize = 16;

/// Checks `[pet]`; no name (or an empty one) means "no pet".
fn pet_settings(raw: RawPet) -> Result<Option<PetSettings>> {
    let name = raw.name.unwrap_or_default().trim().to_string();
    if name.is_empty() {
        return Ok(None);
    }
    if name.chars().count() > MAX_PET_NAME || name.chars().any(char::is_control) {
        bail!("[pet] name: at most {MAX_PET_NAME} characters, on one line");
    }
    let wanted = raw.kind.unwrap_or_else(|| "cat".into()).trim().to_lowercase();
    let Some(species) = crate::pet::species::by_id(&wanted) else {
        let known: Vec<&str> = crate::pet::species::ALL.iter().map(|s| s.id).collect();
        bail!("[pet] kind: unknown pet \"{wanted}\" (choose one of: {})", known.join(", "));
    };
    Ok(Some(PetSettings { name, kind: species.id, talk: raw.talk.unwrap_or(true) }))
}

/// `~/.config/riff/config.toml`.
pub fn config_file() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config")).join("riff").join("config.toml")
}

/// Loads your settings; a missing file means "all defaults".
pub fn load() -> Result<Settings> {
    let path = config_file();
    match fs::read_to_string(&path) {
        Ok(text) => Settings::parse(&text).with_context(|| format!("in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

/// `riff config`: writes the default file if there is none, returns its path.
pub fn write_default() -> Result<(PathBuf, bool)> {
    let path = config_file();
    if path.exists() {
        return Ok((path, false));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&path, DEFAULT_FILE)?;
    Ok((path, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pet_is_off_without_a_name() {
        assert_eq!(Settings::default().pet, None);
        assert_eq!(Settings::parse("[pet]\nname = \"  \"").unwrap().pet, None);
        let pet = Settings::parse("[pet]\nname = \"Koki\"").unwrap().pet.unwrap();
        assert_eq!((pet.name.as_str(), pet.kind, pet.talk), ("Koki", "cat", true));
        let pet = Settings::parse("[pet]\nname = \"B\"\nkind = \"Bunny\"\ntalk = false")
            .unwrap()
            .pet
            .unwrap();
        assert_eq!((pet.kind, pet.talk), ("bunny", false));
        let error = Settings::parse("[pet]\nname = \"K\"\nkind = \"dragon\"").unwrap_err();
        assert!(error.to_string().contains("cat"), "{error}");
        assert!(Settings::parse("[pet]\nname = \"a very very long pet name\"").is_err());
    }

    #[test]
    fn empty_file_gives_defaults() {
        let settings = Settings::parse("").unwrap();
        assert_eq!(settings, Settings::default());
        assert_eq!(settings.accent, Color::Rgb(250, 45, 72));
        assert_eq!(settings.search_results, 20);
        assert_eq!(settings.queue_limit, 500);
    }

    #[test]
    fn default_keys_match_the_old_built_in_keys() {
        let keys = Settings::default().keys;
        let expect = [
            (KeyCode::Char('q'), Action::Quit),
            (KeyCode::Char('d'), Action::Detach),
            (KeyCode::Char('?'), Action::Help),
            (KeyCode::Char(' '), Action::PlayPause),
            (KeyCode::Char('n'), Action::Next),
            (KeyCode::Char('p'), Action::Previous),
            (KeyCode::Right, Action::SeekForward),
            (KeyCode::Left, Action::SeekBack),
            (KeyCode::Char('+'), Action::VolumeUp),
            (KeyCode::Char('='), Action::VolumeUp),
            (KeyCode::Char('-'), Action::VolumeDown),
            (KeyCode::Char('s'), Action::Shuffle),
            (KeyCode::Char('r'), Action::Repeat),
            (KeyCode::Char('/'), Action::Search),
            (KeyCode::Tab, Action::SwitchPanel),
            (KeyCode::Char('j'), Action::Down),
            (KeyCode::Down, Action::Down),
            (KeyCode::Char('k'), Action::Up),
            (KeyCode::Up, Action::Up),
            (KeyCode::Char('g'), Action::Top),
            (KeyCode::Home, Action::Top),
            (KeyCode::Char('G'), Action::Bottom),
            (KeyCode::End, Action::Bottom),
            (KeyCode::Enter, Action::Open),
            (KeyCode::Char('l'), Action::Open),
            (KeyCode::Char('h'), Action::Back),
            (KeyCode::Backspace, Action::Back),
            (KeyCode::Esc, Action::Back),
            (KeyCode::Char('u'), Action::Refresh),
            (KeyCode::Char('L'), Action::Like),
            (KeyCode::Char('a'), Action::AddToPlaylist),
            (KeyCode::Char('J'), Action::LyricsDown),
            (KeyCode::Char('K'), Action::LyricsUp),
            (KeyCode::Char(']'), Action::LyricsLater),
            (KeyCode::Char('['), Action::LyricsEarlier),
            (KeyCode::Char('P'), Action::Pet),
        ];
        for (code, action) in expect {
            assert_eq!(keys.action(code), Some(action), "{code:?}");
        }
        assert_eq!(keys.by_key.len(), expect.len()); // nothing extra
        assert_eq!(keys.keys_of(Action::Down), "j ↓");
    }

    #[test]
    fn partial_file_changes_only_its_values() {
        let s = Settings::parse(
            "[colors]\naccent = \"cyan\"\n[limits]\nqueue = 100\n[keys]\nlike = [\"f\"]\n",
        )
        .unwrap();
        assert_eq!(s.accent, Color::Cyan);
        assert_eq!(s.dim, Color::DarkGray); // default kept
        assert_eq!(s.queue_limit, 100);
        assert_eq!(s.search_results, 20);
        assert_eq!(s.keys.action(KeyCode::Char('f')), Some(Action::Like));
        assert_eq!(s.keys.action(KeyCode::Char('L')), None); // replaced, not added
        assert_eq!(s.keys.action(KeyCode::Char('q')), Some(Action::Quit));
    }

    #[test]
    fn mistakes_give_clear_errors() {
        let err = |text: &str| format!("{:#}", Settings::parse(text).unwrap_err());
        assert!(err("[colors]\naccent = \"pinkish\"").contains("unknown color"));
        assert!(err("[limits]\nsearch_results = 50").contains("out of range"));
        assert!(err("[colours]\naccent = \"red\"").contains("unknown field"));
        assert!(err("[keys]\nlike = [\"l\"]").contains("used for both open and like"));
        assert!(err("[keys]\nplay = [\"x\"]").contains("unknown action"));
        assert!(err("[keys]\nnext = [\"ctrl+n\"]").contains("unknown key"));
    }

    #[test]
    fn every_action_is_in_the_default_file() {
        let raw = default_raw();
        for (_, name) in ACTIONS {
            assert!(raw.keys.contains_key(*name), "{name} missing in DEFAULT_FILE");
        }
        assert_eq!(raw.keys.len(), ACTIONS.len());
    }
}
