//! Drawing the screen. Nothing here changes state; it only reads [`App`].
//!
//! ```text
//! ┌ Library ─┐┌ List ───────────────┐┌ Album ─────────┐
//! │ Search   ││ ♪ Song — Artist 3:45││   ┌────────┐   │
//! │ Queue    ││ ◉ Album — Artist    ││   │  art   │   │
//! │ Playlist ││                     ││   └────────┘   │
//! │          ││                     │└────────────────┘
//! │          ││                     │┌ Lyrics ────────┐
//! │          ││                     ││ ▸ current line │
//! └──────────┘└─────────────────────┘└────────────────┘
//! ┌ Now Playing ───────────────────────────────────────┐
//! │ ▶ Title — Artist · Album        vol 80%  shuffle   │
//! │ 1:23 ━━━━━━━━━━━━━━──────────────────────── 3:45   │
//! └────────────────────────────────────────────────────┘
//!  key hints / search box / messages
//! ```
//!
//! Colors and keys come from your settings (`settings.rs`, `riff config`).

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, LineGauge, List, ListItem, Paragraph, Wrap},
};

use ratatui_image::{FilterType, Resize, StatefulImage};

use std::cell::Cell;

use crate::{
    app::{App, Focus, ListSource},
    player::Track,
    settings::{Action, KeyMap, Settings},
};

thread_local! {
    /// Colors for this frame: accent, dim, status. Set at the start of [`draw`]
    /// from the settings, so every helper below can use them.
    static COLORS: Cell<(Color, Color, Color)> =
        const { Cell::new((Color::Rgb(250, 45, 72), Color::DarkGray, Color::Yellow)) };
}

/// Highlights, focused panel, progress bar (default: Apple Music red).
fn accent() -> Color {
    COLORS.get().0
}

/// Secondary text: artists, durations, hints.
fn dim() -> Color {
    COLORS.get().1
}

/// Footer messages.
fn status_color() -> Color {
    COLORS.get().2
}
/// Panels narrower than this hide the lyrics column.
const MIN_WIDTH_FOR_LYRICS: u16 = 100;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let Settings { accent, dim, status, .. } = app.settings;
    COLORS.set((accent, dim, status));
    let [main, now_playing, footer] =
        Layout::vertical([Constraint::Min(6), Constraint::Length(4), Constraint::Length(1)])
            .areas(frame.area());

    if main.width >= MIN_WIDTH_FOR_LYRICS {
        let [sidebar, list, right] = Layout::horizontal([
            Constraint::Length(26),
            Constraint::Min(30),
            Constraint::Percentage(40),
        ])
        .areas(main);
        draw_sidebar(frame, app, sidebar);
        draw_list(frame, app, list);
        // Right column: big album art on top, lyrics below.
        let art_height = artwork_height(app, right);
        let [art, lyrics] =
            Layout::vertical([Constraint::Length(art_height), Constraint::Min(3)]).areas(right);
        draw_artwork(frame, app, art);
        draw_lyrics(frame, app, lyrics);
    } else {
        let [sidebar, list] =
            Layout::horizontal([Constraint::Length(22), Constraint::Min(20)]).areas(main);
        draw_sidebar(frame, app, sidebar);
        draw_list(frame, app, list);
    }
    draw_now_playing(frame, app, now_playing);
    draw_footer(frame, app, footer);

    if app.picker_popup.is_some() {
        draw_picker(frame, app);
    }
    if app.show_help {
        draw_help(frame, &app.settings.keys);
    }
}

/// The "add to playlist" popup.
fn draw_picker(frame: &mut Frame, app: &mut App) {
    let Some(picker) = app.picker_popup.as_mut() else { return };
    let area = frame.area();
    let width = 50.min(area.width);
    let height = (picker.playlists.len() as u16 + 3).clamp(5, 20).min(area.height);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let items: Vec<ListItem> =
        picker.playlists.iter().map(|p| ListItem::new(format!("☰ {}", p.title))).collect();
    let title = format!("Add \"{}\" to", picker.song.title);
    let list = List::new(items)
        .block(panel(&title, true).title_bottom(
            Line::styled(" Enter add · Esc cancel ", Style::new().fg(dim())).centered(),
        ))
        .highlight_style(highlight());
    frame.render_widget(Clear, popup);
    frame.render_stateful_widget(list, popup, &mut picker.state);
}

/// A rounded panel; the focused one gets an accent border.
fn panel(title: &str, focused: bool) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(if focused { accent() } else { dim() }))
        .title(Span::styled(format!(" {title} "), Style::new().bold()))
}

/// `225.4` → `"3:45"`.
fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Icon for each kind of row.
fn icon(kind: &str) -> &'static str {
    match kind {
        "albums" | "library-albums" => "◉",
        "playlists" | "library-playlists" => "☰",
        "library-artists" => "☺",
        _ => "♪",
    }
}

fn highlight() -> Style {
    Style::new().fg(Color::Black).bg(accent()).add_modifier(Modifier::BOLD)
}

fn draw_sidebar(frame: &mut Frame, app: &mut App, area: Rect) {
    let entries = app.sidebar_entries();
    let items: Vec<ListItem> = entries
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let symbol = match index {
                0 => "⌕",
                1 => "≡",
                2 => "↺",
                3 => "◉",
                4 => "☺",
                _ => "☰",
            };
            ListItem::new(format!("{symbol} {name}"))
        })
        .collect();
    let block = panel("Library", app.focus == Focus::Sidebar);
    let inner = block.inner(area);
    // The pet takes the bottom rows, if it is on and there is room.
    let pet = app.pet_view().map(|view| {
        (view.frame, view.width, view.bubble.map(str::to_string), view.name.to_string())
    });
    let pet_fits = inner.height >= PET_ROWS + 5 && inner.width >= 14;
    let list_area = match &pet {
        Some(_) if pet_fits => Rect { height: inner.height - PET_ROWS, ..inner },
        _ => inner,
    };
    frame.render_widget(block, area);
    let list = List::new(items).highlight_style(highlight());
    frame.render_stateful_widget(list, list_area, &mut app.sidebar);
    if let Some((art, width, bubble, name)) = pet
        && pet_fits
    {
        let pet_area = Rect { y: inner.y + inner.height - PET_ROWS, height: PET_ROWS, ..inner };
        draw_pet(frame, pet_area, list_area, art, width, bubble.as_deref(), &name);
    }
}

/// Rows the pet uses at the bottom of the sidebar.
const PET_ROWS: u16 = crate::pet::species::HEIGHT as u16;

/// Draws the pet in `area` and its speech bubble just above it (over the
/// bottom of the list, for a few seconds).
fn draw_pet(
    frame: &mut Frame,
    area: Rect,
    above: Rect,
    art: &[&str],
    width: usize,
    bubble: Option<&str>,
    name: &str,
) {
    let left = (area.width as usize).saturating_sub(width) / 2;
    let lines: Vec<Line> = art
        .iter()
        .map(|line| Line::from(format!("{}{line}", " ".repeat(left))).style(accent()))
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
    // The name, small, in the bottom-right corner.
    let name_width = name.chars().count() as u16;
    if name_width + 1 < area.width.saturating_sub(width as u16 + left as u16) {
        let corner = Rect {
            x: area.x + area.width - name_width,
            y: area.y + area.height - 1,
            width: name_width,
            height: 1,
        };
        frame.render_widget(Paragraph::new(name).style(dim()), corner);
    }
    let Some(text) = bubble else { return };
    let text_width = area.width.saturating_sub(2) as usize;
    let wrapped = wrap(text, text_width, 3);
    let height = wrapped.len() as u16 + 2;
    if text_width < 6 || above.height < height {
        return;
    }
    // Full width: covers the list's icons completely (some fonts draw them wide).
    let bubble_area = Rect { y: above.y + above.height - height, height, ..area };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(dim())
        .title(Line::from(format!(" {name} ")).style(accent()));
    let lines: Vec<Line> = wrapped.into_iter().map(Line::from).collect();
    frame.render_widget(Clear, bubble_area);
    frame.render_widget(Paragraph::new(lines).block(block), bubble_area);
}

/// Splits `text` into at most `max_lines` lines of `width` columns (by words;
/// a too long word is cut). The last line ends with `…` if text was left over.
fn wrap(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let word: String = word.chars().take(width).collect();
        let needed =
            current.chars().count() + usize::from(!current.is_empty()) + word.chars().count();
        if needed > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            let keep: String = last.chars().take(width.saturating_sub(1)).collect();
            *last = format!("{keep}…");
        }
    }
    lines
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect) {
    let title = format!("{} ({})", app.view.title, app.view.items.len());
    // Library songs (queue, your playlists) can have other ids than the playing
    // song, so those lists also match by title + artist. Search results do not
    // (several versions of one song would all get the marker).
    let match_by_name = matches!(
        app.view.source,
        ListSource::Queue | ListSource::Container { .. } | ListSource::Recent
    );
    let state = &app.state;
    let is_playing = |track: &Track| {
        (!state.item_id.is_empty() && track.id == state.item_id)
            || (match_by_name
                && !state.title.is_empty()
                && track.title == state.title
                && track.subtitle == state.artist)
    };
    let items: Vec<ListItem> =
        app.view.items.iter().map(|track| list_row(track, is_playing(track))).collect();
    let list = List::new(items)
        .block(panel(&title, app.focus == Focus::List))
        .highlight_style(highlight());
    frame.render_stateful_widget(list, area, &mut app.view.state);
}

/// One row: `♪ Title — Artist  3:45`. The playing song gets `▶` in accent.
fn list_row(track: &Track, playing: bool) -> ListItem<'_> {
    let mut spans = vec![
        if playing {
            Span::styled("▶ ", Style::new().fg(accent()))
        } else {
            Span::raw(format!("{} ", icon(&track.kind)))
        },
        Span::raw(track.title.as_str()),
    ];
    if !track.subtitle.is_empty() {
        spans.push(Span::styled(format!(" — {}", track.subtitle), Style::new().fg(dim())));
    }
    if track.duration > 0.0 {
        spans.push(Span::styled(
            format!("  {}", format_time(track.duration)),
            Style::new().fg(dim()),
        ));
    }
    ListItem::new(Line::from(spans))
}

/// Height (in rows, with border) of the album art panel so the image is square
/// and as big as the column allows.
fn artwork_height(app: &App, column: Rect) -> u16 {
    let (cell_w, cell_h) = app.cell_size();
    let inner_width = column.width.saturating_sub(2) as u32;
    // Rows needed for a square image as wide as the panel.
    let rows_for_width = (inner_width * cell_w as u32 / cell_h as u32) as u16;
    let max_rows = (column.height as u32 * app.settings.artwork_max_height as u32 / 100) as u16;
    rows_for_width.min(max_rows.saturating_sub(2)) + 2
}

fn draw_artwork(frame: &mut Frame, app: &mut App, area: Rect) {
    let (cell_w, cell_h) = app.cell_size();
    let nothing_playing = app.state.title.is_empty();
    let block = panel("Album", false);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(artwork) = app.artwork.as_mut() else {
        let text = if nothing_playing { "♪" } else { "No artwork" };
        let y = inner.y + inner.height / 2;
        let line = Rect { y, height: 1.min(inner.height), ..inner };
        frame.render_widget(
            Paragraph::new(Span::styled(text, Style::new().fg(dim()))).alignment(Alignment::Center),
            line,
        );
        return;
    };

    // Center a square: width in cells = rows × (cell height / cell width).
    let width = ((inner.height as u32 * cell_h as u32 / cell_w as u32) as u16).min(inner.width);
    let square = Rect { x: inner.x + (inner.width - width) / 2, width, ..inner };
    let image = StatefulImage::default().resize(Resize::Scale(Some(FilterType::Triangle)));
    frame.render_stateful_widget(image, square, artwork);
}

fn draw_lyrics(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Lyrics", false);
    let inner_height = block.inner(area).height as usize;

    let message = |text: &str| {
        Paragraph::new(Span::styled(text.to_string(), Style::new().fg(dim())))
            .alignment(Alignment::Center)
            .block(panel("Lyrics", false))
    };
    let Some(lyrics) = &app.lyrics else {
        let text = if app.lyrics_loading {
            "Searching lyrics…"
        } else if app.state.item_id.is_empty() {
            "Nothing playing"
        } else {
            "No lyrics found"
        };
        frame.render_widget(message(text), area);
        return;
    };

    let current = lyrics.current_line(app.position() + app.lyrics_offset);
    // Keep the current line in the middle of the panel; J/K move away from it.
    let middle = current.map_or(0, |index| index.saturating_sub(inner_height / 2));
    let last = lyrics.lines.len().saturating_sub(1) as isize;
    let start = (middle as isize + app.lyrics_scroll()).clamp(0, last.max(0)) as usize;
    let lines: Vec<Line> = lyrics
        .lines
        .iter()
        .enumerate()
        .skip(start)
        .take(inner_height.max(1) * 2)
        .map(|(index, line)| {
            let style = if Some(index) == current {
                Style::new().fg(accent()).bold()
            } else if lyrics.synced {
                Style::new().fg(dim())
            } else {
                Style::new()
            };
            Line::styled(line.text.clone(), style)
        })
        .collect();
    let mut title = if lyrics.synced { "Lyrics".to_string() } else { "Lyrics (not synced)".into() };
    if app.lyrics_offset != 0.0 {
        title.push_str(&format!(" {:+.1}s", app.lyrics_offset));
    }
    let paragraph = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .block(panel(&title, false));
    frame.render_widget(paragraph, area);
}

fn draw_now_playing(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Now Playing", false);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [info_row, progress_row] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);

    // Problems first: they explain why nothing plays.
    let problem = if let Some(error) = &app.connection_error {
        Some(format!("Player not reachable: {error}"))
    } else if !app.got_state {
        Some("Starting the player…".to_string())
    } else if !app.state.ready {
        Some("Loading Apple Music…".to_string())
    } else if !app.state.authorized {
        Some("Not signed in. Quit with q, run `riff login`, then start riff again.".to_string())
    } else {
        None
    };
    if let Some(text) = problem {
        frame
            .render_widget(Paragraph::new(Span::styled(text, Style::new().fg(accent()))), info_row);
        return;
    }

    let state = &app.state;
    let [song_area, flags_area] =
        Layout::horizontal([Constraint::Min(10), Constraint::Length(34)]).areas(info_row);

    let song = if state.title.is_empty() {
        Line::styled("Nothing playing — press / to search", Style::new().fg(dim()))
    } else {
        let mut details = vec![state.artist.as_str(), state.album.as_str()];
        details.retain(|part| !part.is_empty());
        Line::from(vec![
            Span::styled(if state.playing { "▶ " } else { "⏸ " }, Style::new().fg(accent())),
            Span::styled(state.title.as_str(), Style::new().bold()),
            Span::styled(format!(" — {}", details.join(" · ")), Style::new().fg(dim())),
            Span::styled(
                if app.liked == Some(true) { "  ♥" } else { "" },
                Style::new().fg(accent()),
            ),
        ])
    };
    frame.render_widget(Paragraph::new(song), song_area);

    let on_off = |active: bool| Style::new().fg(if active { accent() } else { dim() });
    let repeat = match state.repeat {
        1 => "repeat one",
        2 => "repeat all",
        _ => "repeat off",
    };
    let flags = Line::from(vec![
        Span::raw(format!("vol {:>3}%  ", (state.volume * 100.0).round() as u32)),
        Span::styled("shuffle", on_off(state.shuffle)),
        Span::raw("  "),
        Span::styled(repeat, on_off(state.repeat != 0)),
    ])
    .alignment(Alignment::Right);
    frame.render_widget(Paragraph::new(flags), flags_area);

    let position = app.position();
    let ratio =
        if state.duration > 0.0 { (position / state.duration).clamp(0.0, 1.0) } else { 0.0 };
    let gauge = LineGauge::default()
        .ratio(ratio)
        .label(format!("{} / {}", format_time(position), format_time(state.duration)))
        .filled_style(Style::new().fg(accent()))
        .unfilled_style(Style::new().fg(dim()));
    frame.render_widget(gauge, progress_row);
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let line = if let Some(input) = &app.input {
        Line::from(vec![
            Span::styled(" Search: ", Style::new().fg(accent()).bold()),
            Span::raw(input.as_str()),
            Span::styled("█", Style::new().fg(accent())),
            Span::styled("   Enter search · Esc cancel", Style::new().fg(dim())),
        ])
    } else if let Some(status) = app.status() {
        Line::styled(format!(" {status}"), Style::new().fg(status_color()))
    } else {
        Line::styled(footer_hints(&app.settings.keys), Style::new().fg(dim()))
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// Short key hints for the footer, from your keys: `space play/pause · …`.
fn footer_hints(keys: &KeyMap) -> String {
    let pair = |a: Action, b: Action| match (keys.first_key(a), keys.first_key(b)) {
        (Some(a), Some(b)) => Some(format!("{a}/{b}")),
        _ => None,
    };
    let hints = [
        (keys.first_key(Action::PlayPause), "play/pause"),
        (pair(Action::Next, Action::Previous), "next/prev"),
        (pair(Action::SeekBack, Action::SeekForward), "seek"),
        (pair(Action::VolumeUp, Action::VolumeDown), "volume"),
        (keys.first_key(Action::Search), "search"),
        (keys.first_key(Action::Like), "like"),
        (keys.first_key(Action::AddToPlaylist), "add"),
        (keys.first_key(Action::Help), "help"),
        (keys.first_key(Action::Quit), "quit"),
    ];
    let parts: Vec<String> = hints
        .into_iter()
        .filter_map(|(key, what)| key.map(|key| format!("{key} {what}")))
        .collect();
    format!(" {}", parts.join(" · "))
}

/// Rows of the help window: actions shown together, and what they do.
const HELP_ROWS: &[(&[Action], &str)] = &[
    (&[Action::PlayPause], "play / pause"),
    (&[Action::Next, Action::Previous], "next / previous song"),
    (&[Action::SeekBack, Action::SeekForward], "seek 10 s back / forward"),
    (&[Action::VolumeUp, Action::VolumeDown], "volume up / down"),
    (&[Action::Shuffle], "shuffle on / off"),
    (&[Action::Repeat], "repeat: off → all → one"),
    (&[Action::Search], "search (↑/↓: earlier searches)"),
    (&[Action::Down, Action::Up], "move down / up"),
    (&[Action::Top, Action::Bottom], "go to top / bottom"),
    (&[Action::Open], "open or play the selection"),
    (&[Action::Back], "go back"),
    (&[Action::SwitchPanel], "switch panel"),
    (&[Action::Refresh], "refresh playlists and list"),
    (&[Action::Like], "like / unlike (selected or playing)"),
    (&[Action::AddToPlaylist], "add song to a playlist"),
    (&[Action::LyricsDown, Action::LyricsUp], "scroll lyrics down / up"),
    (&[Action::LyricsEarlier, Action::LyricsLater], "lyrics timing -/+ 0.5 s"),
    (&[Action::Pet], "pet your pet ([pet] in config)"),
    (&[Action::Help], "this help"),
    (&[Action::Quit], "quit and stop the music"),
    (&[Action::Detach], "quit, keep the music playing"),
];

/// All key bindings (from your settings), shown with `?`.
fn draw_help(frame: &mut Frame, keys: &KeyMap) {
    let rows: Vec<(String, &str)> = HELP_ROWS
        .iter()
        .map(|&(actions, what)| {
            let parts: Vec<String> = actions
                .iter()
                .map(|&action| keys.keys_of(action))
                .filter(|key| !key.is_empty())
                .collect();
            (parts.join(" / "), what)
        })
        .filter(|(key, _)| !key.is_empty())
        .collect();
    let area = frame.area();
    let width = 64.min(area.width);
    let height = (rows.len() as u16 + 4).min(area.height);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let mut lines: Vec<Line> = rows
        .iter()
        .map(|(key, action)| {
            Line::from(vec![
                Span::styled(format!("{key:>20}  "), Style::new().fg(accent()).bold()),
                Span::raw(*action),
            ])
        })
        .collect();
    lines.push(
        Line::styled("press any key to close", Style::new().fg(dim())).alignment(Alignment::Center),
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(panel("Keys", true)), popup);
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::{app::tests::test_app, settings::ACTIONS};

    #[test]
    fn every_action_is_in_the_help_window() {
        for (action, name) in ACTIONS {
            assert!(HELP_ROWS.iter().any(|(actions, _)| actions.contains(action)), "{name}");
        }
    }

    #[test]
    fn footer_hints_show_your_keys() {
        let default = Settings::default();
        assert_eq!(
            footer_hints(&default.keys),
            " space play/pause · n/p next/prev · ←/→ seek · +/- volume · / search · \
             L like · a add · ? help · q quit"
        );
        let custom = Settings::parse("[keys]\nplay_pause = [\"x\"]\nlike = []").unwrap();
        let hints = footer_hints(&custom.keys);
        assert!(hints.starts_with(" x play/pause") && !hints.contains("like"));
    }

    /// Draws the whole screen (with help and popup) into memory: no panics,
    /// custom colors are used.
    #[test]
    fn draws_the_pet_at_every_size() {
        let settings = Settings::parse("[pet]\nname = \"Koki\"").unwrap();
        let mut app = test_app(settings);
        for (width, height) in [(160, 45), (80, 24), (60, 14), (30, 8), (10, 3), (1, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let text: String =
                terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
            if height >= 24 {
                // The cat's ears and its hello bubble.
                assert!(text.contains("/\\_/\\") || text.contains("/\\_/|"), "{width}x{height}");
                assert!(text.contains("Koki"), "{width}x{height}");
            }
        }
        // Without a name there is no pet.
        let mut plain = test_app(Settings::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut plain)).unwrap();
        let text: String =
            terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(!text.contains("/\\_/\\"));
    }

    #[test]
    fn wraps_bubbles() {
        assert_eq!(wrap("hi! i'm Koki", 20, 3), vec!["hi! i'm Koki"]);
        assert_eq!(wrap("one two three four", 9, 3), vec!["one two", "three", "four"]);
        assert_eq!(wrap("a b c d e f", 3, 2), vec!["a b", "c …"]);
        assert_eq!(wrap("supercalifragilistic", 5, 3), vec!["super"]);
        assert!(wrap("", 10, 3).is_empty());
    }

    #[test]
    fn draws_every_screen() {
        let settings = Settings::parse("[colors]\naccent = \"cyan\"").unwrap();
        let mut app = test_app(settings);
        app.state.title = "Tum Hi Ho".into();
        app.state.catalog_id = "1".into();
        app.playlists = vec![Track {
            id: "p.1".into(),
            kind: "library-playlists".into(),
            title: "Ishq".into(),
            editable: true,
            ..Track::default()
        }];
        for (width, height) in [(160, 45), (80, 24), (30, 8)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            app.show_help = true;
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            app.show_help = false;
            app.on_key(ratatui::crossterm::event::KeyEvent::from(
                ratatui::crossterm::event::KeyCode::Char('a'),
            ));
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let text: String =
                terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
            assert!(text.contains("Ishq"), "{width}x{height}");
            app.picker_popup = None;
        }
        assert_eq!(accent(), Color::Cyan);
    }
}
