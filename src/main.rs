mod api;
mod app;
mod config;
mod mpv;
mod player;
mod proxy;
mod ui;

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use chrono::Utc;
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::{
    api::Client,
    app::{App, Effect, Msg},
    config::Config,
    player::Player,
    proxy::Proxy,
};

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load()?;
    let client = Client::new(config.server);
    let proxy = Proxy::start(client.clone()).await?;
    let player = Arc::new(Player::new(&config.player, client.clone(), proxy)?);

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &client, &player).await;
    ratatui::restore();
    result
}

async fn run(terminal: &mut DefaultTerminal, client: &Client, player: &Arc<Player>) -> Result<()> {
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
fn run_effect(effect: Effect, client: &Client, player: &Arc<Player>, tx: &UnboundedSender<Msg>) {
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
        Effect::PlayLive(channel) => {
            let player = player.clone();
            tokio::spawn(async move {
                if let Err(e) = player.play_live(&channel).await {
                    let _ = tx.send(Msg::Error(e));
                }
            });
        }
        Effect::Play { file, recording } => {
            let player = player.clone();
            tokio::spawn(async move {
                if let Err(e) = player.play(&file, recording).await {
                    let _ = tx.send(Msg::Error(e));
                }
            });
        }
    }
}
