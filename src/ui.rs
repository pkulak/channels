use chrono::{DateTime, Local, Utc};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, List, ListState, Paragraph, Tabs},
};

use crate::{
    api::{Episode, FileId, GuideChannel},
    app::{Action, App, Listing, LiveView, NowPlaying, PLAYER_KEYS, PlayerKey, Tab, timestamp},
    player::Media,
};

const LIBRARY_HELP: &str = "↑↓ move · enter open · esc back · tab next · q quit";
const MOVIES_HELP: &str = "↑↓ move · enter play · tab next · q quit";
const LIVE_HELP: &str = "↑↓ move · ←→ time · enter watch · tab next · q quit";
const NOW_PLAYING_HELP: &str = "space pause · ←→ skip · s stop · tab next · q quit";
/// Less than this many seconds behind the live edge counts as live.
const LIVE_MARGIN: f64 = 15.0;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [tabs, main, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let shown = app.tabs();
    frame.render_widget(
        Tabs::new(shown.iter().map(|t| t.title()))
            .select(shown.iter().position(|&t| t == app.tab))
            .highlight_style(Style::new().bold().reversed()),
        tabs,
    );

    match &app.now_playing {
        Some(playing) if app.tab == Tab::NowPlaying => now_playing(frame, main, app, playing),
        _ => list(frame, main, app),
    }

    let help = match app.tab {
        Tab::Shows | Tab::Videos => LIBRARY_HELP,
        Tab::Movies => MOVIES_HELP,
        Tab::Live => LIVE_HELP,
        Tab::NowPlaying => NOW_PLAYING_HELP,
    };
    let line = match &app.notice {
        Some(notice) if notice.error => {
            Paragraph::new(format!(" {}", notice.text)).style(Style::new().white().on_red().bold())
        }
        Some(notice) => Paragraph::new(notice.text.as_str()).bold(),
        None => Paragraph::new(app.status.as_deref().unwrap_or(help)).dim(),
    };
    frame.render_widget(line, status);
}

fn list(frame: &mut Frame, area: Rect, app: &mut App) {
    let playing = app.playing().cloned();
    let (title, items, state): (String, Vec<Line>, _) = match app.tab {
        Tab::Live | Tab::NowPlaying => {
            let channel = match &playing {
                Some(Media::Live(number)) => Some(number.as_str()),
                _ => None,
            };
            (
                live_title(&app.live, app.now),
                live_lines(&app.live.channels, app.live.time(app.now), channel),
                &mut app.live.list,
            )
        }
        Tab::Shows => shows(app, playing.as_ref()),
        Tab::Movies => (
            "Movies".into(),
            app.movies
                .items
                .iter()
                .map(|m| {
                    let line = watched(Line::from(m.title.as_str()), m.watched);
                    mark_playing(line, is_file(playing.as_ref(), &m.id))
                })
                .collect(),
            &mut app.movies.list,
        ),
        Tab::Videos => videos(app, playing.as_ref()),
    };
    let list = List::new(items)
        .block(Block::bordered().title(title))
        .highlight_style(Style::new().reversed())
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, area, state);
}

fn now_playing(frame: &mut Frame, area: Rect, app: &App, playing: &NowPlaying) {
    let block = Block::bordered().title("Now Playing");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = inner.width.saturating_sub(8).min(100);
    let [_, body, _] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(width),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let [_, body, _] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(9),
        Constraint::Fill(1),
    ])
    .areas(body);

    let live = matches!(playing.media, Media::Live(_));
    let subtitle = match &playing.media {
        Media::Live(number) => app
            .live
            .channels
            .iter()
            .find(|c| &c.channel.number == number)
            .and_then(|c| c.airing_at(app.now))
            .map(|a| {
                let start = a.time.with_timezone(&Local).format("%-I:%M");
                let end = a.end().with_timezone(&Local).format("%-I:%M");
                let event = a.event_title.as_deref().map(|e| format!(": {e}"));
                format!("{}{}  ·  {start}–{end}", a.title, event.unwrap_or_default())
            }),
        Media::File { .. } => playing.subtitle.clone(),
    };

    let mut lines = vec![
        Line::from(playing.title.as_str().bold()).centered(),
        Line::from(subtitle.unwrap_or_default().dim()).centered(),
        Line::default(),
    ];
    match (playing.status, playing.length(app.now)) {
        (Some(status), Some(length)) => {
            let (left, right) = if live {
                let clock = |behind: f64| {
                    let time = app.now - chrono::TimeDelta::milliseconds((behind * 1000.0) as i64);
                    time.with_timezone(&Local).format("%-I:%M %p").to_string()
                };
                (clock(length - status.position), clock(0.0))
            } else {
                (timestamp(status.position), timestamp(length))
            };
            let icon = if status.paused { "⏸" } else { "▶" };
            // as wide as the end's label, so the bar doesn't move as the position grows
            let label_width = right.chars().count();
            let left = format!("{icon}  {left:>label_width$}  ");
            let right = format!("  {right}");
            let bar_width =
                (width as usize).saturating_sub(left.chars().count() + right.chars().count());
            let mut spans = vec![left.into()];
            spans.extend(bar(
                bar_width,
                status.position,
                length,
                &playing.commercials,
            ));
            spans.push(right.into());
            lines.push(Line::from(spans));

            let text = match playing.behind_live(app.now) {
                Some(behind) if behind < LIVE_MARGIN => "● live".red().bold(),
                Some(behind) => format!("{} behind live", timestamp(behind)).dim(),
                None => format!("{} left", timestamp(length - status.position)).dim(),
            };
            let mut spans = vec![text];
            if status.paused {
                spans.insert(0, "paused · ".dim());
            }
            lines.push(Line::from(spans).centered());
        }
        _ => lines.extend([Line::from("Starting…".dim()).centered(), Line::default()]),
    }
    lines.extend([Line::default(), Line::default()]);

    // skips on one line, everything else on the next
    let paused = playing.status.is_some_and(|s| s.paused);
    let mut skips = Vec::new();
    let mut others = Vec::new();
    let mut seen = Vec::new();
    for key in &PLAYER_KEYS {
        if seen.contains(&key.action) {
            continue;
        }
        seen.push(key.action);
        let (list, action) = match key.action {
            Action::Skip(seconds) => (&mut skips, skip_label(seconds)),
            Action::TogglePause if paused => (&mut others, "play".into()),
            Action::TogglePause => (&mut others, "pause".into()),
            Action::StartOver => (&mut others, "start over".into()),
            Action::LiveEdge if playing.behind_live(app.now).is_some() => {
                (&mut others, "live edge".into())
            }
            Action::SkipCommercial if !playing.commercials.is_empty() => {
                (&mut others, "skip commercial".into())
            }
            Action::Stop => (&mut others, "stop".into()),
            Action::LiveEdge | Action::SkipCommercial => continue,
        };
        list.push((key_label(key), action));
    }
    lines.push(hints(skips));
    lines.push(hints(others));
    frame.render_widget(Paragraph::new(lines), body);
}

/// A progress bar `width` cells wide, played up to `position`, with commercials marked.
fn bar(width: usize, position: f64, length: f64, commercials: &[(f64, f64)]) -> Vec<Span<'static>> {
    let mut spans: Vec<Span> = Vec::new();
    for cell in 0..width {
        let time = (cell as f64 + 0.5) / width as f64 * length;
        let played = time <= position;
        let commercial = commercials
            .iter()
            .any(|&(start, end)| start <= time && time < end);
        let (glyph, style) = match (played, commercial) {
            (true, false) => ("━", Style::new()),
            (true, true) => ("━", Style::new().yellow()),
            (false, false) => ("─", Style::new().dark_gray()),
            (false, true) => ("─", Style::new().yellow().dim()),
        };
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(glyph),
            _ => spans.push(Span::styled(glyph, style)),
        }
    }
    spans
}

/// Keys and what they do, on one centered line.
fn hints(keys: Vec<(String, String)>) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (key, action)) in keys.into_iter().enumerate() {
        if i > 0 {
            spans.push("     ".into());
        }
        spans.push(key.bold());
        spans.push(format!(" {action}").dim());
    }
    Line::from(spans).centered()
}

/// E.g. "⇧←" or "space".
fn key_label(key: &PlayerKey) -> String {
    let name = match key.code {
        KeyCode::Left => "←".into(),
        KeyCode::Right => "→".into(),
        KeyCode::Up => "↑".into(),
        KeyCode::Down => "↓".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::Char(' ') => "space".into(),
        code => code.to_string(),
    };
    if key.shift {
        format!("⇧{name}")
    } else {
        name
    }
}

/// E.g. "−7s" or "+2m".
fn skip_label(seconds: i32) -> String {
    let sign = if seconds < 0 { '−' } else { '+' };
    let seconds = seconds.unsigned_abs();
    match seconds % 60 {
        0 => format!("{sign}{}m", seconds / 60),
        _ => format!("{sign}{seconds}s"),
    }
}

fn is_file(playing: Option<&Media>, id: &FileId) -> bool {
    matches!(playing, Some(Media::File { file, .. }) if file == id)
}

/// Marks what's playing.
fn mark_playing(mut line: Line<'_>, playing: bool) -> Line<'_> {
    if playing {
        line.push_span("  ▶ playing".green());
    }
    line
}

fn live_title(live: &LiveView, now: DateTime<Utc>) -> String {
    let time = live.time(now).with_timezone(&Local);
    match live.steps {
        0 => format!("On now · {}", time.format("%-I:%M %p")),
        _ => format!("On at {}", time.format("%a %-I:%M %p")),
    }
}

fn live_lines<'a>(
    channels: &'a [GuideChannel],
    time: DateTime<Utc>,
    playing: Option<&str>,
) -> Vec<Line<'a>> {
    let number_width = channels
        .iter()
        .map(|c| c.channel.number.len())
        .max()
        .unwrap_or(0);
    let name_width = channels
        .iter()
        .map(|c| c.channel.name.len())
        .max()
        .unwrap_or(0);
    channels
        .iter()
        .map(|c| {
            let mut spans = vec![
                format!("{:>number_width$}  ", c.channel.number).into(),
                format!("{:<name_width$}  ", c.channel.name).dim(),
            ];
            match c.airing_at(time) {
                Some(airing) => {
                    let start = airing.time.with_timezone(&Local).format("%-I:%M");
                    let end = airing.end().with_timezone(&Local).format("%-I:%M");
                    spans.push(format!("{start:>5}–{end:<5}  ").dim());
                    spans.push(airing.title.as_str().into());
                    if let Some(event) = &airing.event_title {
                        spans.push(format!(": {event}").into());
                    }
                }
                None => spans.push("no guide data".dim()),
            }
            mark_playing(
                Line::from(spans),
                playing == Some(c.channel.number.as_str()),
            )
        })
        .collect()
}

fn shows<'a>(
    app: &'a mut App,
    playing: Option<&Media>,
) -> (String, Vec<Line<'a>>, &'a mut ListState) {
    match &mut app.episodes {
        None => folders(
            "Shows",
            &mut app.shows,
            |s| s.name.as_str(),
            |s| s.episode_count,
        ),
        Some(view) => (
            view.folder.name.clone(),
            view.items
                .items
                .iter()
                .map(|e| mark_playing(episode_line(e), is_file(playing, &e.id)))
                .collect(),
            &mut view.items.list,
        ),
    }
}

fn videos<'a>(
    app: &'a mut App,
    playing: Option<&Media>,
) -> (String, Vec<Line<'a>>, &'a mut ListState) {
    match &mut app.videos {
        None => folders(
            "Videos",
            &mut app.video_groups,
            |g| g.name.as_str(),
            |g| g.video_count,
        ),
        Some(view) => (
            view.folder.name.clone(),
            view.items
                .items
                .iter()
                .map(|v| {
                    let line = watched(Line::from(v.video_title.as_str()), v.watched);
                    mark_playing(line, is_file(playing, &v.id))
                })
                .collect(),
            &mut view.items.list,
        ),
    }
}

/// Shows or video groups, each with how many files it has.
fn folders<'a, T>(
    title: &str,
    listing: &'a mut Listing<T>,
    name: impl Fn(&T) -> &str,
    count: impl Fn(&T) -> u32,
) -> (String, Vec<Line<'a>>, &'a mut ListState) {
    let lines = listing
        .items
        .iter()
        .map(|f| Line::from(vec![name(f).into(), format!("  {}", count(f)).dim()]))
        .collect();
    (title.into(), lines, &mut listing.list)
}

/// Dims what's been watched.
fn watched(line: Line<'_>, watched: bool) -> Line<'_> {
    if watched { line.dim() } else { line }
}

fn episode_line(episode: &Episode) -> Line<'_> {
    let date = episode.created_at.with_timezone(&Local).format("%Y-%m-%d");
    let mut spans = vec![Span::raw(format!("{date}  "))];
    if let (Some(season), Some(number)) = (episode.season_number, episode.episode_number) {
        spans.push(format!("S{season:02}E{number:02}  ").into());
    }
    if let Some(title) = episode
        .episode_title
        .as_ref()
        .or(episode.event_title.as_ref())
    {
        spans.push(title.as_str().into());
    }
    if !episode.completed {
        spans.push("  ● recording".red());
    }
    watched(Line::from(spans), episode.watched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_labels_use_minutes_when_whole() {
        assert_eq!(skip_label(-7), "−7s");
        assert_eq!(skip_label(30), "+30s");
        assert_eq!(skip_label(90), "+90s");
        assert_eq!(skip_label(120), "+2m");
        assert_eq!(skip_label(-600), "−10m");
    }
}
