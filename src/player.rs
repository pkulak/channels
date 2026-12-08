//! Plays recordings, and channels live, in one mpv. Playing something new replaces what's
//! playing, in the same window.
//!
//! A finished recording plays straight from the DVR. One still recording plays through the
//! local [`Proxy`]: mpv's playlist holds the recording pinned at its current size, so it
//! can seek, then a stream that follows it from there as it grows. mpv can't seek in that
//! stream, so seeks come here, and a seek beyond the pinned part reloads it at the
//! recording's new size.
//!
//! Subtitles start off. Files resume from the position saved on the DVR and save it back as
//! they play. Keys bound in mpv come back as [`Update::Key`], so the app can treat them
//! like its own.

use std::{
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::{
    process::{self, Child},
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
};
use url::Url;

use crate::{
    api::{Client, FileId},
    mpv::{Event, Mpv},
    proxy::Proxy,
};

const KEY_MESSAGE: &str = "channels-key";
/// A seek closer than this to the end of the pinned recording reloads it, to reach what has
/// been recorded since.
const PINNED_END_MARGIN: f64 = 5.0;
/// Far enough past the end of any recording that a seek to it plays the follow stream, from
/// the live edge.
const PAST_THE_END: f64 = 1e9;
/// How often to save the position to the DVR. The web player saves every 2 s.
const SAVE_INTERVAL: Duration = Duration::from_secs(2);
/// How often to tell the app where playback is.
const STATUS_INTERVAL: Duration = Duration::from_millis(250);
/// mpv properties to watch, by their observation IDs, starting at 1.
const OBSERVED: [&str; 4] = ["time-pos", "demuxer-start-time", "pause", "duration"];

#[derive(Clone, Debug, PartialEq)]
pub enum Media {
    /// `recording` is true while the file is still being recorded.
    File { file: FileId, recording: bool },
    /// A channel live, by its guide number.
    Live(String),
}

pub enum Command {
    /// Plays the media, replacing anything playing.
    Play(Media),
    Control(Control),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    TogglePause,
    /// Seeks by this many seconds.
    Skip(f64),
    /// Seeks to this many seconds from the start of a file.
    SeekTo(f64),
    /// Plays the newest part of a recording in progress or live channel.
    LiveEdge,
    /// Seeks a live channel to this many seconds before the live edge, or as far back as
    /// mpv has cached.
    BehindLive(f64),
    Stop,
}

/// Where playback is. For a live channel, it's within what mpv has cached: `duration` runs
/// from the oldest cached moment to the live edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub position: f64,
    pub duration: Option<f64>,
    pub paused: bool,
}

pub enum Update {
    Status(Status),
    /// One of the player's keys was pressed in mpv, by its mpv name.
    Key(String),
    /// mpv exited. `Media` is what it was playing last.
    Ended(Media, Result<()>),
}

pub struct Player {
    program: String,
    args: Vec<String>,
    /// mpv keys to send back as `Update::Key`.
    keys: Vec<String>,
    client: Client,
    proxy: Proxy,
}

impl Player {
    pub fn new(
        command: &[String],
        keys: Vec<String>,
        client: Client,
        proxy: Proxy,
    ) -> Result<Self> {
        let (program, args) = command
            .split_first()
            .context("the player command is empty")?;
        Ok(Self {
            program: program.clone(),
            args: args.to_vec(),
            keys,
            client,
            proxy,
        })
    }

    /// Runs commands until the app drops the sender. Each `Play` with nothing playing starts
    /// mpv, which runs until it exits.
    pub async fn run(
        self,
        mut commands: UnboundedReceiver<Command>,
        updates: UnboundedSender<Update>,
    ) {
        while let Some(command) = commands.recv().await {
            // controls with nothing playing were for a player that has since exited
            let Command::Play(mut media) = command else {
                continue;
            };
            let result = self.session(&mut media, &mut commands, &updates).await;
            if updates.send(Update::Ended(media, result)).is_err() {
                return;
            }
        }
    }

    /// Plays `media`, then anything that replaces it, until mpv exits. Leaves `media` set to
    /// what played last.
    async fn session(
        &self,
        media: &mut Media,
        commands: &mut UnboundedReceiver<Command>,
        updates: &UnboundedSender<Update>,
    ) -> Result<()> {
        let socket_dir = tempfile::tempdir()?;
        let socket = socket_dir.path().join("mpv.sock");
        let mut command = self.command();
        command
            .arg(format!("--input-ipc-server={}", socket.display()))
            // wait for the first file over IPC, and exit once nothing is left to play
            .arg("--idle=once")
            // recordings carry closed captions, which mpv would show
            .arg("--sid=no");
        let mut child = self.spawn(&mut command)?;

        let (mut mpv, mut events) = tokio::select! {
            status = child.wait() => {
                check(status?)?;
                bail!("the player exited before it played anything");
            }
            connected = Mpv::connect(&socket) => connected?,
        };
        for key in &self.keys {
            let command = format!("script-message {KEY_MESSAGE} {key}");
            mpv.command(json!(["keybind", key, command])).await?;
        }
        for (id, property) in (1..).zip(OBSERVED) {
            mpv.command(json!(["observe_property", id, property]))
                .await?;
        }

        let mut current = self.load(&mut mpv, media.clone()).await?;
        let mut save_timer = tokio::time::interval(SAVE_INTERVAL);
        let mut status_timer = tokio::time::interval(STATUS_INTERVAL);
        loop {
            tokio::select! {
                // events stop when mpv exits
                event = events.recv() => {
                    let Some(event) = event else { break };
                    match current.on_event(event) {
                        Some(Reaction::Key(key)) => {
                            let _ = updates.send(Update::Key(key));
                        }
                        Some(Reaction::Seek(target)) => {
                            let result = self.seek_recording(&mut mpv, &mut current, target).await;
                            show_error(&mut mpv, "Seek failed", result).await;
                        }
                        None => {}
                    }
                }
                command = commands.recv() => match command {
                    // the app has quit, and dropping `child` closes mpv
                    None => return Ok(()),
                    Some(Command::Play(next)) => {
                        let result = self.save(&mut current).await;
                        show_error(&mut mpv, "Saving the position failed", result).await;
                        *media = next.clone();
                        current = self.load(&mut mpv, next).await?;
                    }
                    Some(Command::Control(control)) => {
                        let result = self.control(&mut mpv, &mut current, control).await;
                        show_error(&mut mpv, "That failed", result).await;
                    }
                },
                _ = save_timer.tick() => {
                    let result = self.save(&mut current).await;
                    show_error(&mut mpv, "Saving the position failed", result).await;
                }
                _ = status_timer.tick() => {
                    if let Some(status) = current.status(&mut mpv).await {
                        let _ = updates.send(Update::Status(status));
                    }
                }
            }
        }
        let status = child.wait().await?;
        self.save(&mut current)
            .await
            .context("couldn't save the position")?;
        if let Some(error) = current.error {
            return Err(match &current.media {
                Media::Live(channel) => {
                    anyhow!("couldn't play {channel} ({error}); are both tuners busy?")
                }
                Media::File { .. } => anyhow!("couldn't play it: {error}"),
            });
        }
        check(status)
    }

    /// Replaces whatever mpv is playing with `media`.
    async fn load(&self, mpv: &mut Mpv, media: Media) -> Result<Current> {
        // a pause carries over from the last file
        mpv.command(json!(["set_property", "pause", false])).await?;
        let (entry, state) = match &media {
            Media::File { file, recording } => {
                let resume = self
                    .client
                    .playback_time(file)
                    .await
                    .context("couldn't get the position to resume from")?;
                let entry = if *recording {
                    let size = self.client.size(file).await?;
                    self.load_recording(mpv, file, size, None).await?
                } else {
                    let options = if resume > 0.0 {
                        json!({ "start": resume.to_string() })
                    } else {
                        json!({})
                    };
                    load_file(mpv, &self.client.stream_url(file), "replace", options).await?
                };
                (entry, PlaybackState::new(*recording, resume))
            }
            Media::Live(channel) => {
                let options = json!({
                    // positions on the same scale as the cache's
                    "rebase-start-time": "no",
                    // MPEG-2 at 1080i runs to about 2 MB/s, so 1 GiB each way is several
                    // minutes to pause and rewind in
                    "cache": "yes",
                    "demuxer-seekable-cache": "yes",
                    "demuxer-max-bytes": "1GiB",
                    "demuxer-max-back-bytes": "1GiB",
                });
                let url = self.client.live_url(channel);
                let entry = load_file(mpv, &url, "replace", options).await?;
                (entry, PlaybackState::new(false, 0.0))
            }
        };
        Ok(Current {
            media,
            entry,
            started: false,
            state,
            paused: false,
            duration: None,
            saved: None,
            error: None,
        })
    }

    /// Loads a recording in progress, pinned at `size` and followed from there, and returns
    /// the pinned entry.
    async fn load_recording(
        &self,
        mpv: &mut Mpv,
        file: &FileId,
        size: u64,
        start: Option<f64>,
    ) -> Result<i64> {
        // keep the file's own timestamps, so positions agree across reloads
        let mut options = json!({ "rebase-start-time": "no" });
        let follow = options.clone();
        if let Some(start) = start {
            options["start"] = start.to_string().into();
        }
        let entry = load_file(mpv, &self.proxy.pinned_url(file, size), "replace", options).await?;
        load_file(mpv, &self.proxy.follow_url(file, size), "append", follow).await?;
        Ok(entry)
    }

    async fn control(&self, mpv: &mut Mpv, current: &mut Current, control: Control) -> Result<()> {
        let recording = matches!(
            current.media,
            Media::File {
                recording: true,
                ..
            }
        );
        let live = matches!(current.media, Media::Live(_));
        match control {
            Control::TogglePause => {
                mpv.command(json!(["cycle", "pause"])).await?;
            }
            Control::Stop => {
                mpv.command(json!(["quit"])).await?;
            }
            Control::Skip(seconds) if recording => {
                // consecutive seeks count from the last one's target
                let from = match current.state.seeking {
                    Some(target) => target,
                    None => mpv.get::<f64>("time-pos").await?,
                };
                self.seek_recording(mpv, current, from + seconds).await?;
            }
            Control::Skip(seconds) => {
                mpv.command(json!(["seek", seconds, "relative"])).await?;
            }
            Control::SeekTo(_) if live => {}
            Control::SeekTo(position) if recording => {
                let start = current.state.start.context("it hasn't started playing")?;
                self.seek_recording(mpv, current, start + position).await?;
            }
            Control::SeekTo(position) => {
                mpv.command(json!(["seek", position, "absolute"])).await?;
            }
            Control::LiveEdge if recording => {
                let start = current.state.start.context("it hasn't started playing")?;
                self.seek_recording(mpv, current, start + PAST_THE_END)
                    .await?;
            }
            Control::LiveEdge | Control::BehindLive(_) if live => {
                let behind = match control {
                    Control::BehindLive(seconds) => seconds,
                    _ => 0.0,
                };
                let (start, end) = cache_range(mpv).await?;
                let target = (end - behind).max(start);
                mpv.command(json!(["seek", target, "absolute"])).await?;
            }
            Control::LiveEdge | Control::BehindLive(_) => {}
        }
        Ok(())
    }

    /// Seeks a recording in progress to `target`, on the file's own timestamps.
    async fn seek_recording(
        &self,
        mpv: &mut Mpv,
        current: &mut Current,
        target: f64,
    ) -> Result<()> {
        let Media::File { file, .. } = &current.media else {
            return Ok(());
        };
        // start and duration are unavailable while a reload loads; reloading again is fine
        if mpv.get::<i64>("playlist-pos").await? == 0
            && let Ok(start) = mpv.get::<f64>("demuxer-start-time").await
            && let Ok(duration) = mpv.get::<f64>("duration").await
            && target < start + duration - PINNED_END_MARGIN
        {
            mpv.command(json!(["seek", target, "absolute"])).await?;
        } else {
            // a target past the new end plays the follow stream, from the live edge
            let size = self.client.size(file).await?;
            current.entry = self
                .load_recording(mpv, &file.clone(), size, Some(target))
                .await?;
        }
        current.state.seeking = Some(target);
        Ok(())
    }

    /// Saves the position of a file to the DVR in whole seconds, unless that's what it last
    /// saved. Like the web player, it never saves 0.
    async fn save(&self, current: &mut Current) -> Result<()> {
        let Media::File { file, .. } = &current.media else {
            return Ok(());
        };
        let seconds = current.state.position().unwrap_or(0.0).max(0.0) as u64;
        if seconds == 0 || current.saved == Some(seconds) {
            return Ok(());
        }
        self.client.set_playback_time(file, seconds).await?;
        current.saved = Some(seconds);
        Ok(())
    }

    fn command(&self) -> process::Command {
        let mut command = process::Command::new(&self.program);
        command
            .kill_on_drop(true)
            .args(&self.args)
            // keep the player off the terminal the TUI is drawing on
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn spawn(&self, command: &mut process::Command) -> Result<Child> {
        command
            .spawn()
            .with_context(|| format!("couldn't start {}", self.program))
    }
}

/// Adds `url` to mpv's playlist and returns its entry.
async fn load_file(mpv: &mut Mpv, url: &Url, flags: &str, options: Value) -> Result<i64> {
    let reply = mpv
        .command(json!({
            "name": "loadfile",
            "url": url.as_str(),
            "flags": flags,
            "options": options,
        }))
        .await?;
    reply["playlist_entry_id"]
        .as_i64()
        .context("mpv didn't say what it loaded")
}

/// The oldest and newest timestamps mpv can seek to in its cache.
async fn cache_range(mpv: &mut Mpv) -> Result<(f64, f64)> {
    let cache: Value = mpv.get("demuxer-cache-state").await?;
    let range = cache["seekable-ranges"]
        .as_array()
        .and_then(|ranges| ranges.last())
        .context("nothing is cached yet")?;
    match (range["start"].as_f64(), range["end"].as_f64()) {
        (Some(start), Some(end)) => Ok((start, end)),
        _ => bail!("unexpected mpv demuxer-cache-state"),
    }
}

async fn show_error(mpv: &mut Mpv, what: &str, result: Result<()>) {
    if let Err(e) = result {
        let _ = mpv
            .command(json!(["show-text", format!("{what}: {e:#}")]))
            .await;
    }
}

/// What mpv is playing, and how far it's got.
struct Current {
    media: Media,
    /// mpv's playlist entry for the file, rather than the follow stream after it.
    entry: i64,
    /// Until mpv starts `entry`, its events are about what played before.
    started: bool,
    state: PlaybackState,
    paused: bool,
    duration: Option<f64>,
    saved: Option<u64>,
    /// Why mpv couldn't play `entry`.
    error: Option<String>,
}

enum Reaction {
    Key(String),
    /// Seek a recording in progress to this target.
    Seek(f64),
}

impl Current {
    fn on_event(&mut self, event: Event) -> Option<Reaction> {
        match event {
            Event::ClientMessage { args } => match args.as_slice() {
                [message, key] if message == KEY_MESSAGE => {
                    return Some(Reaction::Key(key.clone()));
                }
                _ => {}
            },
            Event::StartFile { playlist_entry_id } if playlist_entry_id == self.entry => {
                self.started = true;
            }
            // the follow stream fails when the recording finished just as it opened
            Event::EndFile {
                reason,
                playlist_entry_id,
                file_error,
            } if reason == "error" && playlist_entry_id == self.entry => {
                self.error = Some(file_error.unwrap_or(reason));
            }
            _ if !self.started => {}
            Event::PropertyChange { name, data } if name == "pause" => {
                self.paused = data.as_bool().unwrap_or(false);
            }
            Event::PropertyChange { name, data } if name == "duration" => {
                self.duration = data.as_f64();
            }
            event => return self.state.on_event(event).map(Reaction::Seek),
        }
        None
    }

    async fn status(&self, mpv: &mut Mpv) -> Option<Status> {
        let (position, duration) = match self.media {
            Media::Live(_) => {
                let (start, end) = cache_range(mpv).await.ok()?;
                (self.state.time? - start, Some(end - start))
            }
            Media::File { .. } => (
                self.state.seeking.or(self.state.time)? - self.state.start?,
                self.duration,
            ),
        };
        Some(Status {
            position,
            duration,
            paused: self.paused,
        })
    }
}

struct PlaybackState {
    // Keep the first file's origin across reloads and the switch to the follow stream.
    start: Option<f64>,
    time: Option<f64>,
    resume: Option<f64>,
    seeking: Option<f64>,
}

impl PlaybackState {
    fn new(recording: bool, resume: f64) -> Self {
        Self {
            start: (!recording).then_some(0.0),
            time: None,
            resume: (recording && resume > 0.0).then_some(resume),
            seeking: None,
        }
    }

    /// Seconds to save. Don't overwrite the resume point before the resume seek plays.
    fn position(&self) -> Option<f64> {
        Some(self.time? - self.start?)
    }

    /// Returns where to seek to resume a recording in progress, once that's known.
    fn on_event(&mut self, event: Event) -> Option<f64> {
        match event {
            Event::PlaybackRestart => self.seeking = None,
            Event::PropertyChange { name, data } if name == "demuxer-start-time" => {
                self.start.get_or_insert(data.as_f64()?);
            }
            Event::PropertyChange { name, data }
                if name == "time-pos" && self.seeking.is_none() =>
            {
                self.time = Some(data.as_f64()?);
            }
            _ => return None,
        }
        let start = self.start?;
        self.time?;
        let resume = self.resume.take()?;
        self.time = None;
        Some(start + resume)
    }
}

fn check(status: ExitStatus) -> Result<()> {
    match status.code() {
        Some(0) => Ok(()),
        // some playlist entries failed: the follow stream does when the recording finished
        // just as it opened, and failures of the file itself are caught as they happen
        Some(3) => Ok(()),
        _ => Err(anyhow!("the player exited with {status}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn property(name: &str, data: serde_json::Value) -> Event {
        Event::PropertyChange {
            name: name.into(),
            data,
        }
    }

    #[test]
    fn growing_file_resumes_from_initial_properties_in_either_order() {
        for start_first in [true, false] {
            let mut state = PlaybackState::new(true, 60.0);
            let start = property("demuxer-start-time", json!(1000.0));
            let time = property("time-pos", json!(1002.0));
            let (first, second) = if start_first {
                (start, time)
            } else {
                (time, start)
            };
            assert_eq!(state.on_event(first), None);
            assert_eq!(
                state.on_event(property("demuxer-start-time", json!(null))),
                None
            );
            assert_eq!(state.on_event(second), Some(1060.0));
            assert_eq!(state.position(), None);
            state.seeking = Some(1060.0);
            state.on_event(property("time-pos", json!(1003.0)));
            assert_eq!(state.position(), None);
            state.on_event(Event::PlaybackRestart);
            state.on_event(property("demuxer-start-time", json!(1050.0)));
            state.on_event(property("time-pos", json!(1061.0)));
            assert_eq!(state.position(), Some(61.0));
        }
    }

    #[test]
    fn events_before_the_new_file_starts_are_ignored() {
        let mut current = Current {
            media: Media::Live("2.1".into()),
            entry: 2,
            started: false,
            state: PlaybackState::new(false, 0.0),
            paused: false,
            duration: None,
            saved: None,
            error: None,
        };
        // the last file's position, sent before mpv switched
        current.on_event(property("time-pos", json!(500.0)));
        current.on_event(Event::StartFile {
            playlist_entry_id: 2,
        });
        assert_eq!(current.state.time, None);
        current.on_event(property("time-pos", json!(3.0)));
        assert_eq!(current.state.time, Some(3.0));
    }
}
