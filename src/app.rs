//! App state and how it changes. `update` never does I/O: it returns an `Effect`
//! for `main` to run, and the outcome comes back later as another `Msg`.

use std::time::Duration;

use anyhow::Error;
use chrono::{DateTime, DurationRound, Local, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;

use crate::api::{Episode, FileId, GuideChannel, Show, ShowId};

/// How far each step through the guide moves.
const STEP: TimeDelta = TimeDelta::minutes(30);
/// How much of the guide to load at once.
const GUIDE_WINDOW: TimeDelta = TimeDelta::hours(6);
/// How long a notice stays up.
const NOTICE_TIME: Duration = Duration::from_secs(8);

pub enum Msg {
    Key(KeyEvent),
    /// The clock, which `main` sends every so often.
    Tick(DateTime<Utc>),
    ShowsLoaded(Result<Vec<Show>, Error>),
    EpisodesLoaded(ShowId, Result<Vec<Episode>, Error>),
    /// The guide from the given start.
    GuideLoaded(DateTime<Utc>, Result<Vec<GuideChannel>, Error>),
    Error(Error),
    /// Its time is up.
    ClearNotice(u64),
}

pub enum Effect {
    LoadShows,
    LoadEpisodes(ShowId),
    LoadGuide {
        start: DateTime<Utc>,
        duration: TimeDelta,
    },
    /// `recording` is true while the file is still being recorded.
    Play {
        file: FileId,
        recording: bool,
    },
    /// Plays a channel live, by its guide number.
    PlayLive(String),
    /// Sends `Msg::ClearNotice(id)` after a while.
    ClearNotice {
        id: u64,
        after: Duration,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Live,
    Recordings,
}

pub struct App {
    pub tab: Tab,
    pub now: DateTime<Utc>,
    pub shows: Vec<Show>,
    pub show_list: ListState,
    /// Set while a show is open.
    pub episodes: Option<EpisodesView>,
    pub live: LiveView,
    /// Shown at the bottom of the screen in place of the key help.
    pub status: Option<String>,
    /// Shown over the status for a few seconds.
    pub notice: Option<Notice>,
    next_notice: u64,
    pub quit: bool,
}

pub struct Notice {
    pub text: String,
    pub error: bool,
    id: u64,
}

pub struct EpisodesView {
    pub show: Show,
    pub episodes: Vec<Episode>,
    pub list: ListState,
}

/// What's on each channel at a time the user picks: now, or a half hour after it.
pub struct LiveView {
    /// Every channel not hidden on the DVR, with its airings from the loaded window.
    pub channels: Vec<GuideChannel>,
    pub list: ListState,
    /// Half-hour steps from now. 0 is now.
    pub steps: i32,
    /// The times the guide has airings for.
    window: Option<(DateTime<Utc>, DateTime<Utc>)>,
    /// The start of the guide being loaded.
    loading: Option<DateTime<Utc>>,
}

impl LiveView {
    /// The time the guide shows: `now`, or a half hour from it.
    pub fn time(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self.steps {
            0 => now,
            steps => half_hour(now) + STEP * steps,
        }
    }
}

/// The start of the half hour `time` is in.
fn half_hour(time: DateTime<Utc>) -> DateTime<Utc> {
    time.duration_trunc(STEP).expect("times are in range")
}

impl App {
    pub fn new(now: DateTime<Utc>) -> (Self, Vec<Effect>) {
        let mut app = Self {
            tab: Tab::Live,
            now,
            shows: Vec::new(),
            show_list: ListState::default(),
            episodes: None,
            live: LiveView {
                channels: Vec::new(),
                list: ListState::default(),
                steps: 0,
                window: None,
                loading: None,
            },
            status: Some("Loading…".into()),
            notice: None,
            next_notice: 0,
            quit: false,
        };
        let guide = app.load_guide();
        (
            app,
            [Some(Effect::LoadShows), guide]
                .into_iter()
                .flatten()
                .collect(),
        )
    }

    pub fn update(&mut self, msg: Msg) -> Option<Effect> {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::Tick(now) => {
                self.now = now;
                self.load_guide()
            }
            Msg::ShowsLoaded(Ok(mut shows)) => {
                shows.sort_by_key(|s| std::cmp::Reverse(s.last_recorded_at));
                self.show_list.select((!shows.is_empty()).then_some(0));
                self.shows = shows;
                if self.tab == Tab::Recordings {
                    self.status = None;
                }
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
            Msg::GuideLoaded(start, result) => {
                // ignore it if a newer load replaced it
                if self.live.loading != Some(start) {
                    return None;
                }
                self.live.loading = None;
                match result {
                    Ok(channels) => {
                        let live = &mut self.live;
                        let selected = live
                            .list
                            .selected()
                            .and_then(|i| live.channels.get(i))
                            .map(|c| c.channel.number.clone());
                        live.channels =
                            channels.into_iter().filter(|c| !c.channel.hidden).collect();
                        live.window = Some((start, start + GUIDE_WINDOW));
                        // keep the same channel selected
                        let index = live
                            .channels
                            .iter()
                            .position(|c| Some(&c.channel.number) == selected.as_ref())
                            .unwrap_or(0);
                        live.list
                            .select((!live.channels.is_empty()).then_some(index));
                        if self.tab == Tab::Live {
                            self.status = None;
                        }
                        None
                    }
                    Err(e) => self.error(e.context("couldn't load the guide")),
                }
            }
            Msg::Error(e) => self.error(e),
            Msg::ClearNotice(id) => {
                // a newer notice has its own timer
                if self.notice.as_ref().is_some_and(|n| n.id == id) {
                    self.notice = None;
                }
                None
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> Option<Effect> {
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Tab | KeyCode::BackTab => {
                self.status = None;
                self.tab = match self.tab {
                    Tab::Recordings => Tab::Live,
                    Tab::Live => Tab::Recordings,
                };
                return self.load_guide();
            }
            _ if self.tab == Tab::Live => return self.on_live_key(key),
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

    fn on_live_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let live = &mut self.live;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => live.list.select_next(),
            KeyCode::Up | KeyCode::Char('k') => live.list.select_previous(),
            KeyCode::Home | KeyCode::Char('g') => live.list.select_first(),
            KeyCode::End | KeyCode::Char('G') => live.list.select_last(),
            KeyCode::Right | KeyCode::Char('l') => {
                live.steps += 1;
                return self.load_guide();
            }
            KeyCode::Left | KeyCode::Char('h') => {
                live.steps = (live.steps - 1).max(0);
                return self.load_guide();
            }
            KeyCode::Enter => {
                let channel = live.channels.get(live.list.selected()?)?;
                let airing = channel.airing_at(live.time(self.now));
                // whatever's on now plays, even from a later time it's still on at
                if live.steps == 0 || airing.is_some_and(|a| a.is_on_at(self.now)) {
                    return Some(Effect::PlayLive(channel.channel.number.clone()));
                }
                let text = match airing {
                    Some(a) => {
                        let start = a.time.with_timezone(&Local).format("%-I:%M %p");
                        format!("{} starts at {start}.", a.title)
                    }
                    None => "Only what's on now can play.".into(),
                };
                return self.notify(text, false);
            }
            _ => {}
        }
        None
    }

    /// Loads the guide around the time the Live tab shows, unless it's loaded or loading.
    fn load_guide(&mut self) -> Option<Effect> {
        if self.tab != Tab::Live {
            return None;
        }
        let live = &mut self.live;
        let time = live.time(self.now);
        if live
            .window
            .is_some_and(|(start, end)| start <= time && time < end)
        {
            return None;
        }
        let start = half_hour(time);
        if live.loading == Some(start) {
            return None;
        }
        live.loading = Some(start);
        self.status = Some("Loading…".into());
        Some(Effect::LoadGuide {
            start,
            duration: GUIDE_WINDOW,
        })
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
        // whatever was loading has failed
        self.status = None;
        self.notify(format!("{e:#}"), true)
    }

    fn notify(&mut self, text: String, error: bool) -> Option<Effect> {
        self.next_notice += 1;
        let id = self.next_notice;
        self.notice = Some(Notice { text, error, id });
        Some(Effect::ClearNotice {
            id,
            after: NOTICE_TIME,
        })
    }
}
