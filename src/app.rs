//! App state and how it changes. `update` never does I/O: it returns an `Effect`
//! for `main` to run, and the outcome comes back later as another `Msg`.

use anyhow::Error;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;

use crate::api::{Episode, FileId, Show, ShowId};

pub enum Msg {
    Key(KeyEvent),
    ShowsLoaded(Result<Vec<Show>, Error>),
    EpisodesLoaded(ShowId, Result<Vec<Episode>, Error>),
    Error(Error),
}

pub enum Effect {
    LoadShows,
    LoadEpisodes(ShowId),
    /// `recording` is true while the file is still being recorded.
    Play { file: FileId, recording: bool },
}

pub struct App {
    pub shows: Vec<Show>,
    pub show_list: ListState,
    /// Set while a show is open.
    pub episodes: Option<EpisodesView>,
    /// Shown at the bottom of the screen in place of the key help.
    pub status: Option<String>,
    pub quit: bool,
}

pub struct EpisodesView {
    pub show: Show,
    pub episodes: Vec<Episode>,
    pub list: ListState,
}

impl App {
    pub fn new() -> (Self, Effect) {
        let app = Self {
            shows: Vec::new(),
            show_list: ListState::default(),
            episodes: None,
            status: Some("Loading…".into()),
            quit: false,
        };
        (app, Effect::LoadShows)
    }

    pub fn update(&mut self, msg: Msg) -> Option<Effect> {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::ShowsLoaded(Ok(mut shows)) => {
                shows.sort_by_key(|s| std::cmp::Reverse(s.last_recorded_at));
                self.show_list.select((!shows.is_empty()).then_some(0));
                self.shows = shows;
                self.status = None;
                None
            }
            Msg::ShowsLoaded(Err(e)) => self.error(e.context("couldn't load shows")),
            Msg::EpisodesLoaded(show, result) => {
                // ignore it if the user has already left that show
                let view = self.episodes.as_mut().filter(|v| v.show.id == show)?;
                match result {
                    Ok(episodes) => {
                        view.list.select((!episodes.is_empty()).then_some(0));
                        view.episodes = episodes;
                        self.status = None;
                        None
                    }
                    Err(e) => self.error(e.context("couldn't load episodes")),
                }
            }
            Msg::Error(e) => self.error(e),
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> Option<Effect> {
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Down | KeyCode::Char('j') => self.list().select_next(),
            KeyCode::Up | KeyCode::Char('k') => self.list().select_previous(),
            KeyCode::Home | KeyCode::Char('g') => self.list().select_first(),
            KeyCode::End | KeyCode::Char('G') => self.list().select_last(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => return self.open(),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                self.episodes = None;
                self.status = None;
            }
            _ => {}
        }
        None
    }

    /// Opens the selected show, or plays the selected episode.
    fn open(&mut self) -> Option<Effect> {
        if let Some(view) = &self.episodes {
            let episode = view.episodes.get(view.list.selected()?)?;
            return Some(Effect::Play {
                file: episode.id.clone(),
                recording: !episode.completed,
            });
        }
        let show = self.shows.get(self.show_list.selected()?)?.clone();
        let effect = Effect::LoadEpisodes(show.id.clone());
        self.episodes = Some(EpisodesView {
            show,
            episodes: Vec::new(),
            list: ListState::default(),
        });
        self.status = Some("Loading…".into());
        Some(effect)
    }

    fn list(&mut self) -> &mut ListState {
        match &mut self.episodes {
            Some(view) => &mut view.list,
            None => &mut self.show_list,
        }
    }

    fn error(&mut self, e: Error) -> Option<Effect> {
        self.status = Some(format!("{e:#}"));
        None
    }
}
