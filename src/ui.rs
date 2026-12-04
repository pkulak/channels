use chrono::Local;
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, List, Paragraph},
};

use crate::{api::Episode, app::App};

const HELP: &str = "↑↓ move · enter open · esc back · q quit";

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [main, status] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());

    let (title, items, state): (&str, Vec<Line>, _) = match &mut app.episodes {
        None => (
            "Shows",
            app.shows
                .iter()
                .map(|s| {
                    Line::from(vec![
                        s.name.as_str().into(),
                        format!("  {}", s.episode_count).dim(),
                    ])
                })
                .collect(),
            &mut app.show_list,
        ),
        Some(view) => (
            view.show.name.as_str(),
            view.episodes.iter().map(episode_line).collect(),
            &mut view.list,
        ),
    };
    let list = List::new(items)
        .block(Block::bordered().title(title))
        .highlight_style(Style::new().reversed())
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, main, state);

    frame.render_widget(
        Paragraph::new(app.status.as_deref().unwrap_or(HELP)).dim(),
        status,
    );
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
    let line = Line::from(spans);
    if episode.watched { line.dim() } else { line }
}
