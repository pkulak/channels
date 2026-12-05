//! App state and how it changes. `update` never does I/O: it returns an `Effect`
//! for `main` to run, and the outcome comes back later as another `Msg`.

use std::{collections::HashSet, time::Duration};

use anyhow::Error;
use chrono::{DateTime, DurationRound, Local, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;

use crate::api::{
    Episode, FileId, GuideChannel, Movie, Show, ShowId, Video, VideoGroup, VideoGroupId,
};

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
    MoviesLoaded(Result<Vec<Movie>, Error>),
    VideoGroupsLoaded(Result<Vec<VideoGroup>, Error>),
    VideosLoaded(VideoGroupId, Result<Vec<Video>, Error>),
    /// The guide from the given start.
    GuideLoaded(DateTime<Utc>, Result<Vec<GuideChannel>, Error>),
    PlaybackEnded(FileId, Result<(), Error>),
    Error(Error),
    /// Its time is up.
    ClearNotice(u64),
}

pub enum Effect {
    LoadShows,
    LoadEpisodes(ShowId),
    LoadMovies,
    LoadVideoGroups,
    LoadVideos(VideoGroupId),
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
    Shows,
    Movies,
    Videos,
}

impl Tab {
    /// In the order the tab bar shows them.
    pub const ALL: [Tab; 4] = [Tab::Live, Tab::Shows, Tab::Movies, Tab::Videos];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&t| t == self)
            .expect("ALL has every tab")
    }

    pub fn title(self) -> &'static str {
        match self {
            Tab::Live => "Live",
            Tab::Shows => "Shows",
            Tab::Movies => "Movies",
            Tab::Videos => "Videos",
        }
    }
}

pub struct App {
    pub tab: Tab,
    pub now: DateTime<Utc>,
    pub shows: Listing<Show>,
    /// Set while a show is open.
    pub episodes: Option<Opened<Show, Episode>>,
    pub movies: Listing<Movie>,
    pub video_groups: Listing<VideoGroup>,
    /// Set while a video group is open.
    pub videos: Option<Opened<VideoGroup, Video>>,
    pub live: LiveView,
    /// Shown at the bottom of the screen in place of the key help.
    pub status: Option<String>,
    /// Shown over the status for a few seconds.
    pub notice: Option<Notice>,
    next_notice: u64,
    playing: HashSet<FileId>,
    pub quit: bool,
}

pub struct Notice {
    pub text: String,
    pub error: bool,
    id: u64,
}

pub struct Listing<T> {
    pub items: Vec<T>,
    pub list: ListState,
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            list: ListState::default(),
        }
    }
}

impl<T> Listing<T> {
    /// Replaces the items, selecting the first.
    fn set(&mut self, items: Vec<T>) {
        self.list.select((!items.is_empty()).then_some(0));
        self.items = items;
    }

    fn selected(&self) -> Option<&T> {
        self.items.get(self.list.selected()?)
    }
}

/// A show or video group, open to its own list.
pub struct Opened<F, T> {
    pub folder: F,
    pub items: Listing<T>,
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
            shows: Listing::default(),
            episodes: None,
            movies: Listing::default(),
            video_groups: Listing::default(),
            videos: None,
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
            playing: HashSet::new(),
            quit: false,
        };
        let guide = app.load_guide();
        (
            app,
            [
                Some(Effect::LoadShows),
                Some(Effect::LoadMovies),
                Some(Effect::LoadVideoGroups),
                guide,
            ]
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
                self.shows.set(shows);
                self.loaded(Tab::Shows)
            }
            Msg::ShowsLoaded(Err(e)) => self.error(e.context("couldn't load shows")),
            Msg::EpisodesLoaded(show, result) => {
                // ignore it if the user has already left that show
                let view = self.episodes.as_mut().filter(|v| v.folder.id == show)?;
                match result {
                    Ok(episodes) => {
                        view.items.set(episodes);
                        self.loaded(Tab::Shows)
                    }
                    Err(e) => self.error(e.context("couldn't load episodes")),
                }
            }
            Msg::MoviesLoaded(Ok(mut movies)) => {
                movies.sort_by_cached_key(|m| m.title.to_lowercase());
                self.movies.set(movies);
                self.loaded(Tab::Movies)
            }
            Msg::MoviesLoaded(Err(e)) => self.error(e.context("couldn't load movies")),
            Msg::VideoGroupsLoaded(Ok(mut groups)) => {
                groups.sort_by_cached_key(|g| g.name.to_lowercase());
                self.video_groups.set(groups);
                self.loaded(Tab::Videos)
            }
            Msg::VideoGroupsLoaded(Err(e)) => self.error(e.context("couldn't load videos")),
            Msg::VideosLoaded(group, result) => {
                // ignore it if the user has already left that group
                let view = self.videos.as_mut().filter(|v| v.folder.id == group)?;
                match result {
                    // the DVR sends the newest import first, which puts halves backwards
                    Ok(mut videos) => {
                        videos.sort_by_cached_key(|v| v.video_title.to_lowercase());
                        view.items.set(videos);
                        self.loaded(Tab::Videos)
                    }
                    Err(e) => self.error(e.context("couldn't load videos")),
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
            Msg::PlaybackEnded(file, result) => {
                self.playing.remove(&file);
                result.err().and_then(|e| self.error(e))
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
                let step = if key.code == KeyCode::Tab {
                    1
                } else {
                    Tab::ALL.len() - 1
                };
                self.tab = Tab::ALL[(self.tab.index() + step) % Tab::ALL.len()];
                self.status = None;
                return self.load_guide();
            }
            _ if self.tab == Tab::Live => return self.on_live_key(key),
            KeyCode::Down | KeyCode::Char('j') => self.list().select_next(),
            KeyCode::Up | KeyCode::Char('k') => self.list().select_previous(),
            KeyCode::Home | KeyCode::Char('g') => self.list().select_first(),
            KeyCode::End | KeyCode::Char('G') => self.list().select_last(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => return self.open(),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                match self.tab {
                    Tab::Shows => self.episodes = None,
                    Tab::Videos => self.videos = None,
                    Tab::Live | Tab::Movies => {}
                }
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

    /// Opens the selected show or video group, or plays the selected file.
    fn open(&mut self) -> Option<Effect> {
        let mut play = |file: &FileId, recording| {
            self.playing.insert(file.clone()).then(|| Effect::Play {
                file: file.clone(),
                recording,
            })
        };
        match self.tab {
            Tab::Live => None,
            Tab::Shows => match &self.episodes {
                Some(view) => {
                    let episode = view.items.selected()?;
                    play(&episode.id, !episode.completed)
                }
                None => {
                    let show = self.shows.selected()?.clone();
                    let effect = Effect::LoadEpisodes(show.id.clone());
                    self.episodes = Some(Opened {
                        folder: show,
                        items: Listing::default(),
                    });
                    self.status = Some("Loading…".into());
                    Some(effect)
                }
            },
            Tab::Movies => play(&self.movies.selected()?.id, false),
            Tab::Videos => match &self.videos {
                Some(view) => play(&view.items.selected()?.id, false),
                None => {
                    let group = self.video_groups.selected()?.clone();
                    let effect = Effect::LoadVideos(group.id.clone());
                    self.videos = Some(Opened {
                        folder: group,
                        items: Listing::default(),
                    });
                    self.status = Some("Loading…".into());
                    Some(effect)
                }
            },
        }
    }

    /// The list the keys move through.
    fn list(&mut self) -> &mut ListState {
        match self.tab {
            Tab::Live => &mut self.live.list,
            Tab::Shows => match &mut self.episodes {
                Some(view) => &mut view.items.list,
                None => &mut self.shows.list,
            },
            Tab::Movies => &mut self.movies.list,
            Tab::Videos => match &mut self.videos {
                Some(view) => &mut view.items.list,
                None => &mut self.video_groups.list,
            },
        }
    }

    /// Clears "Loading…" if what loaded is for the tab on screen.
    fn loaded(&mut self, tab: Tab) -> Option<Effect> {
        if self.tab == tab {
            self.status = None;
        }
        None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_can_be_opened_again_only_after_playback_ends() {
        let (mut app, _) = App::new(DateTime::UNIX_EPOCH);
        app.tab = Tab::Movies;
        let movie: Movie = serde_json::from_value(serde_json::json!({
            "id": "1", "title": "Movie", "watched": false
        }))
        .unwrap();
        let id = movie.id.clone();
        app.movies.set(vec![movie]);
        for result in [Err(anyhow::anyhow!("failed to start")), Ok(())] {
            assert!(matches!(app.open(), Some(Effect::Play { .. })));
            assert!(app.open().is_none());
            app.update(Msg::PlaybackEnded(id.clone(), result));
        }
        assert!(matches!(app.open(), Some(Effect::Play { .. })));
    }
}
