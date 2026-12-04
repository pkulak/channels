mod api;
mod app;
mod config;
mod player;
mod ui;

use anyhow::{Result, anyhow};
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::{
    api::Client,
    app::{App, Effect, Msg},
    config::Config,
    player::Player,
};

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load()?;
    let client = Client::new(config.server);
    let player = Player::new(&config.player)?;

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &client, &player).await;
    ratatui::restore();
    result
}

async fn run(terminal: &mut DefaultTerminal, client: &Client, player: &Player) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut events = EventStream::new();
    let (mut app, effect) = App::new();
    let mut effect = Some(effect);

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
            else => return Ok(()),
        };
        effect = app.update(msg);
        if app.quit {
            return Ok(());
        }
    }
}

/// Starts the effect in the background; its result arrives later as a `Msg`.
fn run_effect(effect: Effect, client: &Client, player: &Player, tx: &UnboundedSender<Msg>) {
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
        Effect::Play(file) => match player.play(&client.stream_url(&file)) {
            Ok(mut child) => {
                tokio::spawn(async move {
                    let error = match child.wait().await {
                        Ok(status) if status.success() => return,
                        Ok(status) => anyhow!("the player exited with {status}"),
                        Err(e) => e.into(),
                    };
                    let _ = tx.send(Msg::Error(error));
                });
            }
            Err(e) => {
                let _ = tx.send(Msg::Error(e));
            }
        },
    }
}
