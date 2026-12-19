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
//! Colors live in the constants below; change them to restyle riff.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, LineGauge, List, ListItem, Paragraph, Wrap},
};

use ratatui_image::{FilterType, Resize, StatefulImage};

use crate::{
    app::{App, Focus, ListSource},
    player::Track,
};

/// The album art may use at most this share of the right column's height (percent).
const ARTWORK_MAX_HEIGHT: u16 = 60;

/// Apple Music red, used for highlights.
const ACCENT: Color = Color::Rgb(250, 45, 72);
/// Secondary text (artists, durations, hints).
const DIM: Color = Color::DarkGray;
/// Panels narrower than this hide the lyrics column.
const MIN_WIDTH_FOR_LYRICS: u16 = 100;

pub fn draw(frame: &mut Frame, app: &mut App) {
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
        draw_help(frame);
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
            Line::styled(" Enter add · Esc cancel ", Style::new().fg(DIM)).centered(),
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
        .border_style(Style::new().fg(if focused { ACCENT } else { DIM }))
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
    Style::new().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)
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
    let list = List::new(items)
        .block(panel("Library", app.focus == Focus::Sidebar))
        .highlight_style(highlight());
    frame.render_stateful_widget(list, area, &mut app.sidebar);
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
            Span::styled("▶ ", Style::new().fg(ACCENT))
        } else {
            Span::raw(format!("{} ", icon(&track.kind)))
        },
        Span::raw(track.title.as_str()),
    ];
    if !track.subtitle.is_empty() {
        spans.push(Span::styled(format!(" — {}", track.subtitle), Style::new().fg(DIM)));
    }
    if track.duration > 0.0 {
        spans
            .push(Span::styled(format!("  {}", format_time(track.duration)), Style::new().fg(DIM)));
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
    let max_rows = (column.height as u32 * ARTWORK_MAX_HEIGHT as u32 / 100) as u16;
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
            Paragraph::new(Span::styled(text, Style::new().fg(DIM))).alignment(Alignment::Center),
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
        Paragraph::new(Span::styled(text.to_string(), Style::new().fg(DIM)))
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
                Style::new().fg(ACCENT).bold()
            } else if lyrics.synced {
                Style::new().fg(DIM)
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
        frame.render_widget(Paragraph::new(Span::styled(text, Style::new().fg(ACCENT))), info_row);
        return;
    }

    let state = &app.state;
    let [song_area, flags_area] =
        Layout::horizontal([Constraint::Min(10), Constraint::Length(34)]).areas(info_row);

    let song = if state.title.is_empty() {
        Line::styled("Nothing playing — press / to search", Style::new().fg(DIM))
    } else {
        let mut details = vec![state.artist.as_str(), state.album.as_str()];
        details.retain(|part| !part.is_empty());
        Line::from(vec![
            Span::styled(if state.playing { "▶ " } else { "⏸ " }, Style::new().fg(ACCENT)),
            Span::styled(state.title.as_str(), Style::new().bold()),
            Span::styled(format!(" — {}", details.join(" · ")), Style::new().fg(DIM)),
            Span::styled(if app.liked == Some(true) { "  ♥" } else { "" }, Style::new().fg(ACCENT)),
        ])
    };
    frame.render_widget(Paragraph::new(song), song_area);

    let on_off = |active: bool| Style::new().fg(if active { ACCENT } else { DIM });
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
        .filled_style(Style::new().fg(ACCENT))
        .unfilled_style(Style::new().fg(DIM));
    frame.render_widget(gauge, progress_row);
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let line = if let Some(input) = &app.input {
        Line::from(vec![
            Span::styled(" Search: ", Style::new().fg(ACCENT).bold()),
            Span::raw(input.as_str()),
            Span::styled("█", Style::new().fg(ACCENT)),
            Span::styled("   Enter search · Esc cancel", Style::new().fg(DIM)),
        ])
    } else if let Some(status) = app.status() {
        Line::styled(format!(" {status}"), Style::new().fg(Color::Yellow))
    } else {
        Line::styled(
            " space play/pause · n/p next/prev · ←/→ seek · +/- volume · / search · L like · a add · ? help · q quit",
            Style::new().fg(DIM),
        )
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// All key bindings, shown with `?`.
const HELP: &[(&str, &str)] = &[
    ("space", "play / pause"),
    ("n / p", "next / previous song"),
    ("← / →", "seek 10 s back / forward"),
    ("+ / -", "volume up / down"),
    ("s", "shuffle on / off"),
    ("r", "repeat: off → all → one"),
    ("/", "search Apple Music"),
    ("j / k  ↓ / ↑", "move down / up"),
    ("g / G", "go to top / bottom"),
    ("Enter / l", "open or play the selection"),
    ("h / Esc", "go back"),
    ("Tab", "switch panel"),
    ("u", "refresh playlists and list"),
    ("L", "like / unlike (selected or playing song)"),
    ("a", "add song to one of your playlists"),
    ("J / K", "scroll lyrics"),
    ("[ / ]", "lyrics timing -/+ 0.5 s"),
    ("q", "quit and stop the music"),
    ("d", "quit but keep the music playing"),
];

fn draw_help(frame: &mut Frame) {
    let area = frame.area();
    let width = 60.min(area.width);
    let height = (HELP.len() as u16 + 4).min(area.height);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let mut lines: Vec<Line> = HELP
        .iter()
        .map(|(key, action)| {
            Line::from(vec![
                Span::styled(format!("{key:>14}  "), Style::new().fg(ACCENT).bold()),
                Span::raw(*action),
            ])
        })
        .collect();
    lines.push(
        Line::styled("press any key to close", Style::new().fg(DIM)).alignment(Alignment::Center),
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(panel("Keys", true)), popup);
}
