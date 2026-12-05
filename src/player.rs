//! Plays recordings, and channels live, in mpv.
//!
//! A finished recording plays straight from the DVR. One still recording plays through the
//! local [`Proxy`]: mpv's playlist holds the recording pinned at its current size, so it
//! can seek, then a stream that follows it from there as it grows. mpv can't seek in that
//! stream, so the seek keys come here, and a seek beyond the pinned part reloads it at the
//! recording's new size.
//!
//! Either way, subtitles start off, and playback resumes from the position saved on the DVR
//! and saves it back as it plays.

use std::{
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use serde_json::json;
use tokio::process::{Child, Command};

use crate::{
    api::{Client, FileId},
    mpv::{Event, Mpv},
    proxy::Proxy,
};

const SEEK_MESSAGE: &str = "channels-seek";
/// mpv's default seek keys, and their seconds.
const SEEK_KEYS: [(&str, i32); 4] = [("RIGHT", 5), ("LEFT", -5), ("UP", 60), ("DOWN", -60)];
/// A seek closer than this to the end of the pinned recording reloads it, to reach what has
/// been recorded since.
const PINNED_END_MARGIN: f64 = 5.0;
/// How often to save the position to the DVR. The web player saves every 2 s.
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

pub struct Player {
    program: String,
    args: Vec<String>,
    client: Client,
    proxy: Proxy,
}

impl Player {
    pub fn new(command: &[String], client: Client, proxy: Proxy) -> Result<Self> {
        let (program, args) = command
            .split_first()
            .context("the player command is empty")?;
        Ok(Self {
            program: program.clone(),
            args: args.to_vec(),
            client,
            proxy,
        })
    }

    /// Plays a file until mpv exits, from where it was left and saving the position to the
    /// DVR as it goes.
    pub async fn play(&self, file: &FileId, recording: bool) -> Result<()> {
        let resume = self
            .client
            .playback_time(file)
            .await
            .context("couldn't get the position to resume from")?;
        let socket_dir = tempfile::tempdir()?;
        let socket = socket_dir.path().join("mpv.sock");
        let mut command = self.command();
        command
            .arg(format!("--input-ipc-server={}", socket.display()))
            // recordings carry closed captions, which mpv would show
            .arg("--sid=no");
        if recording {
            let size = self.client.size(file).await?;
            command
                // keep the file's own timestamps, so positions agree across reloads
                .arg("--rebase-start-time=no")
                .arg(self.proxy.pinned_url(file, size).as_str())
                .arg(self.proxy.follow_url(file, size).as_str());
        } else {
            if resume > 0.0 {
                command.arg(format!("--start={resume}"));
            }
            command.arg(self.client.stream_url(file).as_str());
        }
        let mut child = self.spawn(&mut command)?;

        let (mut mpv, mut events) = tokio::select! {
            status = child.wait() => return check(status?),
            connected = Mpv::connect(&socket) => connected?,
        };
        if recording {
            for (key, seconds) in SEEK_KEYS {
                let command = format!("script-message {SEEK_MESSAGE} {seconds}");
                mpv.command(json!(["keybind", key, command])).await?;
            }
        }
        if recording {
            // Observation includes the current value even if playback has already started.
            mpv.command(json!(["observe_property", 2, "demuxer-start-time"]))
                .await?;
        }
        mpv.command(json!(["observe_property", 1, "time-pos"]))
            .await?;

        let mut state = PlaybackState::new(recording, resume);
        let mut saved = None;
        let mut save_timer = tokio::time::interval(SAVE_INTERVAL);
        loop {
            let event = tokio::select! {
                // events stop when mpv exits
                event = events.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
                _ = save_timer.tick() => {
                    if let Err(e) = self.save(file, state.position(), &mut saved).await {
                        let _ = mpv
                            .command(json!(["show-text", format!("Saving the position failed: {e:#}")]))
                            .await;
                    }
                    continue;
                }
            };
            let Some((seconds, from)) = state.on_event(event) else {
                continue;
            };
            match self.seek(&mut mpv, file, seconds, from).await {
                Ok(target) => state.seeking = Some(target),
                Err(e) => {
                    let _ = mpv
                        .command(json!(["show-text", format!("Seek failed: {e:#}")]))
                        .await;
                }
            }
        }
        let status = child.wait().await?;
        self.save(file, state.position(), &mut saved)
            .await
            .context("couldn't save the position")?;
        check(status)
    }

    /// Plays a channel live until mpv exits. mpv keeps what it has played, so it can pause
    /// and rewind a few minutes without the DVR.
    pub async fn play_live(&self, channel: &str) -> Result<()> {
        let mut command = self.command();
        command
            .arg("--sid=no")
            // MPEG-2 at 1080i runs to about 2 MB/s, so 1 GiB each way is several minutes
            .arg("--cache=yes")
            .arg("--demuxer-seekable-cache=yes")
            .arg("--demuxer-max-bytes=1GiB")
            .arg("--demuxer-max-back-bytes=1GiB")
            .arg(self.client.live_url(channel).as_str());
        let status = self.spawn(&mut command)?.wait().await?;
        check(status).with_context(|| format!("couldn't play {channel}; are both tuners busy?"))
    }

    /// Saves `position` to the DVR in whole seconds, unless that's what it last saved. Like
    /// the web player, it never saves 0.
    async fn save(
        &self,
        file: &FileId,
        position: Option<f64>,
        saved: &mut Option<u64>,
    ) -> Result<()> {
        let seconds = position.unwrap_or(0.0).max(0.0) as u64;
        if seconds == 0 || *saved == Some(seconds) {
            return Ok(());
        }
        self.client.set_playback_time(file, seconds).await?;
        *saved = Some(seconds);
        Ok(())
    }

    /// Seeks by `seconds` from the current position, or from `seeking` if an earlier seek
    /// hasn't finished, and returns the target.
    async fn seek(
        &self,
        mpv: &mut Mpv,
        file: &FileId,
        seconds: f64,
        seeking: Option<f64>,
    ) -> Result<f64> {
        let target = match seeking {
            Some(target) => target,
            None => mpv.get::<f64>("time-pos").await?,
        } + seconds;
        // start and duration are unavailable while a reload loads; reloading again is fine
        if mpv.get::<i64>("playlist-pos").await? == 0
            && let Ok(start) = mpv.get::<f64>("demuxer-start-time").await
            && let Ok(duration) = mpv.get::<f64>("duration").await
            && target < start + duration - PINNED_END_MARGIN
        {
            mpv.command(json!(["seek", target, "absolute"])).await?;
            return Ok(target);
        }

        // a target past the new end plays the follow stream, from the live edge
        let size = self.client.size(file).await?;
        mpv.command(json!({
            "name": "loadfile",
            "url": self.proxy.pinned_url(file, size).as_str(),
            "flags": "replace",
            "options": { "start": target.to_string() },
        }))
        .await?;
        mpv.command(json!({
            "name": "loadfile",
            "url": self.proxy.follow_url(file, size).as_str(),
            "flags": "append",
        }))
        .await?;
        Ok(target)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .kill_on_drop(true)
            .args(&self.args)
            // keep the player off the terminal the TUI is drawing on
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn spawn(&self, command: &mut Command) -> Result<Child> {
        command
            .spawn()
            .with_context(|| format!("couldn't start {}", self.program))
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

    /// Returns a relative seek and its origin (None means mpv's current time).
    fn on_event(&mut self, event: Event) -> Option<(f64, Option<f64>)> {
        match event {
            Event::ClientMessage { args } => return Some((seek_seconds(&args)?, self.seeking)),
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
        Some((resume, Some(start)))
    }
}

/// The seconds in a seek message from one of the `SEEK_KEYS`.
fn seek_seconds(args: &[String]) -> Option<f64> {
    match args {
        [message, seconds] if message == SEEK_MESSAGE => seconds.parse().ok(),
        _ => None,
    }
}

fn check(status: ExitStatus) -> Result<()> {
    match status.code() {
        Some(0) => Ok(()),
        // some playlist entries failed: the follow stream does when the recording finished
        // just as it opened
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
            assert_eq!(state.on_event(second), Some((60.0, Some(1000.0))));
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
}
