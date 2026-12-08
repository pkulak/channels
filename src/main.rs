mod api;
mod app;
mod config;
mod mpv;
mod player;
mod proxy;
mod ui;

use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::{
    api::Client,
    app::{App, Effect, Msg, PLAYER_KEYS},
    config::Config,
    player::{Command, Player, Update},
    proxy::Proxy,
};

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load()?;
    let client = Client::new(config.server);
    let proxy = Proxy::start(client.clone()).await?;
    let keys = PLAYER_KEYS
        .iter()
        .filter_map(|k| k.mpv)
        .map(String::from)
        .collect();
    let player = Player::new(&config.player, keys, client.clone(), proxy)?;
    let (commands, commands_rx) = mpsc::unbounded_channel();
    let (updates, updates_rx) = mpsc::unbounded_channel();
    // it stops, closing mpv, when `commands` drops
    tokio::spawn(player.run(commands_rx, updates));

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &client, &commands, updates_rx).await;
    ratatui::restore();
    result
}

async fn run(
    terminal: &mut DefaultTerminal,
    client: &Client,
    player: &UnboundedSender<Command>,
    mut updates: UnboundedReceiver<Update>,
) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut events = EventStream::new();
    let (mut app, effects) = App::new(Utc::now());
    // keeps "now" current in the Live tab
    let mut clock = tokio::time::interval(Duration::from_secs(15));
    for effect in effects {
        run_effect(effect, client, player, &tx);
    }
    let mut effect = None;

    loop {
        if let Some(effect) = effect.take() {
            run_effect(effect, client, player, &tx);
        }
        terminal.draw(|frame| ui::draw(frame, &mut app))?;

        let msg = tokio::select! {
            Some(event) = events.next() => match event? {
                Event::Key(key) if key.kind == KeyEventKind::Press => Msg::Key(key),
                // redraw, e.g. after a resize
                _ => continue,
            },
            Some(msg) = rx.recv() => msg,
            Some(update) = updates.recv() => match update {
                Update::Status(status) => Msg::PlayerStatus(status),
                Update::Key(key) => Msg::PlayerKey(key),
                Update::Ended(media, result) => Msg::PlaybackEnded(media, result),
            },
            _ = clock.tick() => Msg::Tick(Utc::now()),
            else => return Ok(()),
        };
        effect = app.update(msg);
        if app.quit {
            return Ok(());
        }
    }
}

/// Starts the effect in the background; its result arrives later as a `Msg`.
fn run_effect(
    effect: Effect,
    client: &Client,
    player: &UnboundedSender<Command>,
    tx: &UnboundedSender<Msg>,
) {
    let client = client.clone();
    let tx = tx.clone();
    // sends fail only once the app has quit, when nobody needs the result
    match effect {
        Effect::LoadShows => {
            tokio::spawn(async move {
                let _ = tx.send(Msg::ShowsLoaded(client.shows().await));
            });
        }
        Effect::LoadEpisodes(show) => {
            tokio::spawn(async move {
                let episodes = client.episodes(&show).await;
                let _ = tx.send(Msg::EpisodesLoaded(show, episodes));
            });
        }
        Effect::LoadMovies => {
            tokio::spawn(async move {
                let _ = tx.send(Msg::MoviesLoaded(client.movies().await));
            });
        }
        Effect::LoadVideoGroups => {
            tokio::spawn(async move {
                let _ = tx.send(Msg::VideoGroupsLoaded(client.video_groups().await));
            });
        }
        Effect::LoadVideos(group) => {
            tokio::spawn(async move {
                let videos = client.videos(&group).await;
                let _ = tx.send(Msg::VideosLoaded(group, videos));
            });
        }
        Effect::LoadGuide { start, duration } => {
            tokio::spawn(async move {
                let guide = client.guide(start, duration).await;
                let _ = tx.send(Msg::GuideLoaded(start, guide));
            });
        }
        Effect::ClearNotice { id, after } => {
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = tx.send(Msg::ClearNotice(id));
            });
        }
        // the player runs until the app quits
        Effect::Play(media) => {
            let _ = player.send(Command::Play(media));
        }
        Effect::Control(control) => {
            let _ = player.send(Command::Control(control));
        }
    }
}
