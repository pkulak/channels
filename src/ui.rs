use chrono::{DateTime, Local, Utc};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, List, ListState, Paragraph, Tabs},
};

use crate::{
    api::{Episode, GuideChannel},
    app::{App, Listing, LiveView, Tab},
};

const LIBRARY_HELP: &str = "↑↓ move · enter open · esc back · tab next · q quit";
const MOVIES_HELP: &str = "↑↓ move · enter play · tab next · q quit";
const LIVE_HELP: &str = "↑↓ move · ←→ time · enter watch · tab next · q quit";

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [tabs, main, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    frame.render_widget(
        Tabs::new(Tab::ALL.map(Tab::title))
            .select(app.tab.index())
            .highlight_style(Style::new().bold().reversed()),
        tabs,
    );

    let (title, items, state): (String, Vec<Line>, _) = match app.tab {
        Tab::Live => (
            live_title(&app.live, app.now),
            live_lines(&app.live.channels, app.live.time(app.now)),
            &mut app.live.list,
        ),
        Tab::Shows => shows(app),
        Tab::Movies => (
            "Movies".into(),
            app.movies
                .items
                .iter()
                .map(|m| watched(Line::from(m.title.as_str()), m.watched))
                .collect(),
            &mut app.movies.list,
        ),
        Tab::Videos => videos(app),
    };
    let list = List::new(items)
        .block(Block::bordered().title(title))
        .highlight_style(Style::new().reversed())
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, main, state);

    let help = match app.tab {
        Tab::Shows | Tab::Videos => LIBRARY_HELP,
        Tab::Movies => MOVIES_HELP,
        Tab::Live => LIVE_HELP,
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

fn live_title(live: &LiveView, now: DateTime<Utc>) -> String {
    let time = live.time(now).with_timezone(&Local);
    match live.steps {
        0 => format!("On now · {}", time.format("%-I:%M %p")),
        _ => format!("On at {}", time.format("%a %-I:%M %p")),
    }
}

fn live_lines(channels: &[GuideChannel], time: DateTime<Utc>) -> Vec<Line<'_>> {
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
            Line::from(spans)
        })
        .collect()
}

fn shows(app: &mut App) -> (String, Vec<Line<'_>>, &mut ListState) {
    match &mut app.episodes {
        None => folders(
            "Shows",
            &mut app.shows,
            |s| s.name.as_str(),
            |s| s.episode_count,
        ),
        Some(view) => (
            view.folder.name.clone(),
            view.items.items.iter().map(episode_line).collect(),
            &mut view.items.list,
        ),
    }
}

fn videos(app: &mut App) -> (String, Vec<Line<'_>>, &mut ListState) {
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
                .map(|v| watched(Line::from(v.video_title.as_str()), v.watched))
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
