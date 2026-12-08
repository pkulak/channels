//! App state and how it changes. `update` never does I/O: it returns an `Effect`
//! for `main` to run, and the outcome comes back later as another `Msg`.

use std::time::Duration;

use anyhow::Error;
use chrono::{DateTime, DurationRound, Local, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;

use crate::{
    api::{Episode, GuideChannel, Movie, Show, ShowId, Video, VideoGroup, VideoGroupId},
    player::{Control, Media, Status},
};

/// How far each step through the guide moves.
const STEP: TimeDelta = TimeDelta::minutes(30);
/// How much of the guide to load at once.
const GUIDE_WINDOW: TimeDelta = TimeDelta::hours(6);
/// How long a notice stays up.
const NOTICE_TIME: Duration = Duration::from_secs(8);
/// Skipping a commercial that starts within this many seconds skips it, rather than waiting
/// for it.
const COMMERCIAL_LEAD: f64 = 10.0;

/// What the player's keys do, on the Now Playing tab and in mpv.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    TogglePause,
    /// Seconds to seek by.
    Skip(i32),
    /// Skips to the end of the commercial break that's on or about to start.
    SkipCommercial,
    /// Back to the start of the file, or of the show on a live channel.
    StartOver,
    /// To the newest part of a recording in progress or live channel.
    LiveEdge,
    Stop,
}

/// A key for the player, on the Now Playing tab and, if it has an mpv name, in mpv too.
pub struct PlayerKey {
    pub code: KeyCode,
    pub shift: bool,
    /// mpv's name for the key. mpv sends these back instead of doing what it would.
    pub mpv: Option<&'static str>,
    pub action: Action,
}

const fn key(code: KeyCode, shift: bool, mpv: Option<&'static str>, action: Action) -> PlayerKey {
    PlayerKey {
        code,
        shift,
        mpv,
        action,
    }
}

/// The player's keys. The Now Playing tab shows the first key for each action. mpv's own
/// space pauses, and its arrows are replaced because mpv can't seek in a recording in
/// progress.
pub const PLAYER_KEYS: [PlayerKey; 12] = [
    key(KeyCode::Char(' '), false, None, Action::TogglePause),
    key(KeyCode::Left, false, Some("LEFT"), Action::Skip(-7)),
    key(KeyCode::Left, true, Some("Shift+LEFT"), Action::Skip(-30)),
    key(KeyCode::Right, false, Some("RIGHT"), Action::Skip(30)),
    key(KeyCode::Right, true, Some("Shift+RIGHT"), Action::Skip(120)),
    key(KeyCode::Char(']'), false, Some("]"), Action::Skip(600)),
    key(KeyCode::Down, false, Some("DOWN"), Action::Skip(-30)),
    key(KeyCode::Up, false, Some("UP"), Action::Skip(120)),
    key(KeyCode::Char('c'), false, Some("c"), Action::SkipCommercial),
    key(KeyCode::Home, false, Some("HOME"), Action::StartOver),
    key(KeyCode::End, false, Some("END"), Action::LiveEdge),
    key(KeyCode::Char('s'), false, None, Action::Stop),
];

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
    /// Where the player has got to.
    PlayerStatus(Status),
    /// One of the `PLAYER_KEYS` was pressed in mpv.
    PlayerKey(String),
    /// The player exited, last playing this.
    PlaybackEnded(Media, Result<(), Error>),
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
    /// Plays the media, replacing anything playing.
    Play(Media),
    Control(Control),
    /// Sends `Msg::ClearNotice(id)` after a while.
    ClearNotice {
        id: u64,
        after: Duration,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Live,
    Shows,
    Movies,
    Videos,
    /// Only while something is playing.
    NowPlaying,
}

impl Tab {
    /// The tabs always there, in the order the tab bar shows them.
    pub const ALL: [Tab; 4] = [Tab::Live, Tab::Shows, Tab::Movies, Tab::Videos];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Live => "Live",
            Tab::Shows => "Shows",
            Tab::Movies => "Movies",
            Tab::Videos => "Videos",
            Tab::NowPlaying => "▶ Now Playing",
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
    pub now_playing: Option<NowPlaying>,
    pub quit: bool,
}

pub struct NowPlaying {
    pub media: Media,
    pub title: String,
    /// E.g. the episode, or the group a video is in. The Now Playing tab finds what's on a
    /// live channel itself.
    pub subtitle: Option<String>,
    /// Commercial breaks, as start and end pairs in seconds.
    pub commercials: Vec<(f64, f64)>,
    /// When a recording in progress started, which tells where its live edge is.
    pub recording_since: Option<DateTime<Utc>>,
    pub status: Option<Status>,
    /// The tab to return to when playback ends.
    back_to: Tab,
}

impl NowPlaying {
    /// How long the bar is: a file's duration, how much a recording in progress has
    /// recorded, or how much of a live channel mpv has cached.
    pub fn length(&self, now: DateTime<Utc>) -> Option<f64> {
        let status = self.status?;
        match self.recording_since {
            Some(since) => Some((now - since).as_seconds_f64().max(status.position)),
            None => status.duration,
        }
    }

    /// Seconds behind the live edge, for a recording in progress or live channel.
    pub fn behind_live(&self, now: DateTime<Utc>) -> Option<f64> {
        let live = matches!(self.media, Media::Live(_)) || self.recording_since.is_some();
        live.then(|| Some((self.length(now)? - self.status?.position).max(0.0)))?
    }
}

/// Seconds as e.g. "1:02:03" or "2:03".
pub fn timestamp(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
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
            now_playing: None,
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
            Msg::PlayerStatus(status) => {
                if let Some(playing) = &mut self.now_playing {
                    playing.status = Some(status);
                }
                None
            }
            Msg::PlayerKey(key) => {
                let player_key = PLAYER_KEYS.iter().find(|k| k.mpv == Some(key.as_str()))?;
                self.act(player_key.action)
            }
            Msg::PlaybackEnded(media, result) => {
                // unless something else has replaced it, as mpv exited
                if let Some(playing) = self.now_playing.take_if(|p| p.media == media)
                    && self.tab == Tab::NowPlaying
                {
                    self.tab = playing.back_to;
                }
                match result {
                    Ok(()) => self.load_guide(),
                    Err(e) => self.error(e),
                }
            }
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
                let tabs = self.tabs();
                let step = if key.code == KeyCode::Tab {
                    1
                } else {
                    tabs.len() - 1
                };
                let index = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
                self.tab = tabs[(index + step) % tabs.len()];
                self.status = None;
                return self.load_guide();
            }
            _ if self.tab == Tab::NowPlaying => return self.on_now_playing_key(key),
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
                    Tab::Live | Tab::Movies | Tab::NowPlaying => {}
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
                    let channel = &channel.channel;
                    let (number, title) = (
                        channel.number.clone(),
                        format!("{} {}", channel.number, channel.name),
                    );
                    return self.play(NowPlaying {
                        media: Media::Live(number),
                        title,
                        subtitle: None,
                        commercials: Vec::new(),
                        recording_since: None,
                        status: None,
                        back_to: self.tab,
                    });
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

    fn on_now_playing_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let player_key = PLAYER_KEYS
            .iter()
            .find(|k| k.code == key.code && k.shift == shift)?;
        self.act(player_key.action)
    }

    fn act(&mut self, action: Action) -> Option<Effect> {
        let playing = self.now_playing.as_ref()?;
        let control = match action {
            Action::TogglePause => Control::TogglePause,
            Action::Skip(seconds) => Control::Skip(seconds.into()),
            Action::Stop => Control::Stop,
            Action::LiveEdge => Control::LiveEdge,
            Action::StartOver => match &playing.media {
                Media::File { .. } => Control::SeekTo(0.0),
                Media::Live(number) => {
                    // as far back as mpv has cached, if the guide doesn't know the show
                    let behind = self
                        .live
                        .channels
                        .iter()
                        .find(|c| &c.channel.number == number)
                        .and_then(|c| c.airing_at(self.now))
                        .map_or(f64::INFINITY, |a| (self.now - a.time).as_seconds_f64());
                    Control::BehindLive(behind)
                }
            },
            Action::SkipCommercial => {
                let position = playing.status?.position;
                let commercials = &playing.commercials;
                if let Some(&(_, end)) = commercials
                    .iter()
                    .find(|&&(start, end)| start - COMMERCIAL_LEAD <= position && position < end)
                {
                    Control::SeekTo(end)
                } else {
                    let text = match commercials.iter().find(|&&(start, _)| start > position) {
                        Some(&(start, _)) => {
                            format!("The next commercial is at {}.", timestamp(start))
                        }
                        None if commercials.is_empty() => "No commercials are marked.".into(),
                        None => "No commercials are left.".into(),
                    };
                    return self.notify(text, false);
                }
            }
        };
        Some(Effect::Control(control))
    }

    /// The tabs to show, which include Now Playing while something is.
    pub fn tabs(&self) -> Vec<Tab> {
        let mut tabs = Tab::ALL.to_vec();
        if self.now_playing.is_some() {
            tabs.push(Tab::NowPlaying);
        }
        tabs
    }

    /// What's playing, if anything.
    pub fn playing(&self) -> Option<&Media> {
        Some(&self.now_playing.as_ref()?.media)
    }

    /// Plays something, replacing anything playing, and shows it on the Now Playing tab.
    /// Playing what's already playing only shows it. Either way, ending returns to the tab
    /// it was played from.
    fn play(&mut self, playing: NowPlaying) -> Option<Effect> {
        self.status = None;
        self.tab = Tab::NowPlaying;
        if let Some(current) = &mut self.now_playing
            && current.media == playing.media
        {
            current.back_to = playing.back_to;
            return None;
        }
        let media = playing.media.clone();
        self.now_playing = Some(playing);
        Some(Effect::Play(media))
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
        let back_to = self.tab;
        let file = |title: &str, subtitle: Option<String>, file, recording| NowPlaying {
            media: Media::File { file, recording },
            title: title.into(),
            subtitle,
            commercials: Vec::new(),
            recording_since: None,
            status: None,
            back_to,
        };
        match self.tab {
            Tab::Live | Tab::NowPlaying => None,
            Tab::Shows => match &self.episodes {
                Some(view) => {
                    let episode = view.items.selected()?;
                    let recording = !episode.completed;
                    let playing = NowPlaying {
                        commercials: episode
                            .commercials
                            .as_chunks()
                            .0
                            .iter()
                            .map(|&[start, end]| (start, end))
                            .collect(),
                        recording_since: recording.then_some(episode.created_at),
                        ..file(
                            &view.folder.name,
                            Some(episode_name(episode)),
                            episode.id.clone(),
                            recording,
                        )
                    };
                    self.play(playing)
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
            Tab::Movies => {
                let movie = self.movies.selected()?;
                self.play(file(&movie.title, None, movie.id.clone(), false))
            }
            Tab::Videos => match &self.videos {
                Some(view) => {
                    let video = view.items.selected()?;
                    let group = Some(view.folder.name.clone());
                    self.play(file(&video.video_title, group, video.id.clone(), false))
                }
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
            Tab::Live | Tab::NowPlaying => &mut self.live.list,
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

/// E.g. "S02E09 · My Worthless Peon", or a game's event title.
fn episode_name(episode: &Episode) -> String {
    let title = episode
        .episode_title
        .as_ref()
        .or(episode.event_title.as_ref());
    match (episode.season_number, episode.episode_number, title) {
        (Some(season), Some(number), Some(title)) => format!("S{season:02}E{number:02} · {title}"),
        (Some(season), Some(number), None) => format!("S{season:02}E{number:02}"),
        (_, _, Some(title)) => title.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movies(app: &mut App, titles: &[&str]) {
        let movies = titles
            .iter()
            .enumerate()
            .map(|(id, title)| {
                serde_json::from_value(serde_json::json!({
                    "id": id.to_string(), "title": title, "watched": false
                }))
                .unwrap()
            })
            .collect();
        app.movies.set(movies);
    }

    fn played(effect: Option<Effect>) -> Media {
        match effect {
            Some(Effect::Play(media)) => media,
            _ => panic!("expected Play"),
        }
    }

    #[test]
    fn playing_replaces_what_plays_and_ending_returns_to_the_tab() {
        let (mut app, _) = App::new(DateTime::UNIX_EPOCH);
        movies(&mut app, &["One", "Two"]);
        app.tab = Tab::Movies;
        let one = played(app.open());
        assert!(app.tab == Tab::NowPlaying);
        assert_eq!(app.tabs().last(), Some(&Tab::NowPlaying));

        // the same file again only shows it
        app.tab = Tab::Movies;
        assert!(app.open().is_none());
        assert!(app.tab == Tab::NowPlaying);

        app.tab = Tab::Movies;
        app.movies.list.select_next();
        let two = played(app.open());
        assert_ne!(one, two);

        // mpv exiting as the second file was asked for doesn't end it
        app.update(Msg::PlaybackEnded(one, Ok(())));
        assert!(app.tab == Tab::NowPlaying);
        app.update(Msg::PlaybackEnded(two, Err(anyhow::anyhow!("failed"))));
        assert!(app.tab == Tab::Movies);
        assert!(app.notice.as_ref().is_some_and(|n| n.error));
        assert_eq!(app.tabs(), Tab::ALL);
    }

    #[test]
    fn player_keys_are_each_bound_once() {
        for (i, a) in PLAYER_KEYS.iter().enumerate() {
            for b in &PLAYER_KEYS[i + 1..] {
                assert!(a.code != b.code || a.shift != b.shift, "{:?} twice", a.code);
                assert!(a.mpv.is_none() || a.mpv != b.mpv, "{:?} twice", a.mpv);
            }
        }
    }

    #[test]
    fn skip_commercial_skips_the_break_on_or_about_to_start() {
        let (mut app, _) = App::new(DateTime::UNIX_EPOCH);
        movies(&mut app, &["Game"]);
        app.tab = Tab::Movies;
        app.open();
        let playing = app.now_playing.as_mut().unwrap();
        playing.commercials = vec![(100.0, 200.0), (500.0, 600.0)];
        let skip_from = |app: &mut App, position| {
            app.update(Msg::PlayerStatus(Status {
                position,
                duration: Some(1000.0),
                paused: false,
            }));
            app.update(Msg::Key(KeyEvent::from(KeyCode::Char('c'))))
        };
        assert!(matches!(
            skip_from(&mut app, 150.0),
            Some(Effect::Control(Control::SeekTo(200.0)))
        ));
        assert!(matches!(
            skip_from(&mut app, 495.0),
            Some(Effect::Control(Control::SeekTo(600.0)))
        ));
        assert!(matches!(
            skip_from(&mut app, 300.0),
            Some(Effect::ClearNotice { .. })
        ));
        assert_eq!(
            app.notice.as_ref().map(|n| n.text.as_str()),
            Some("The next commercial is at 8:20.")
        );
    }
}
