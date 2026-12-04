//! Plays recordings in mpv.
//!
//! A finished recording plays straight from the DVR. One still recording plays through the
//! local [`Proxy`]: mpv's playlist holds the recording pinned at its current size, so it
//! can seek, then a stream that follows it from there as it grows. mpv can't seek in that
//! stream, so the seek keys come here, and a seek beyond the pinned part reloads it at the
//! recording's new size.

use std::process::{ExitStatus, Stdio};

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

    /// Plays a file until mpv exits.
    pub async fn play(&self, file: &FileId, recording: bool) -> Result<()> {
        if recording {
            self.play_recording(file).await
        } else {
            let url = self.client.stream_url(file);
            let mut child = self.spawn(self.command().arg(url.as_str()))?;
            check(child.wait().await?)
        }
    }

    async fn play_recording(&self, file: &FileId) -> Result<()> {
        let size = self.client.size(file).await?;
        let socket_dir = tempfile::tempdir()?;
        let socket = socket_dir.path().join("mpv.sock");
        let mut child = self.spawn(
            self.command()
                .arg(format!("--input-ipc-server={}", socket.display()))
                // keep the file's own timestamps, so positions agree across reloads
                .arg("--rebase-start-time=no")
                .arg(self.proxy.pinned_url(file, size).as_str())
                .arg(self.proxy.follow_url(file, size).as_str())
                // it streams through the proxy, which stops when we do
                .kill_on_drop(true),
        )?;

        let (mut mpv, mut events) = tokio::select! {
            status = child.wait() => return check(status?),
            connected = Mpv::connect(&socket) => connected?,
        };
        for (key, seconds) in SEEK_KEYS {
            let command = format!("script-message {SEEK_MESSAGE} {seconds}");
            mpv.command(json!(["keybind", key, command])).await?;
        }

        // Where the last seek went, until it plays: `time-pos` lags until then.
        let mut seeking = None;
        // messages stop when mpv exits
        while let Some(event) = events.recv().await {
            let seconds = match event {
                Event::ClientMessage { args } => seek_seconds(&args),
                Event::PlaybackRestart => {
                    seeking = None;
                    None
                }
                Event::Other => None,
            };
            let Some(seconds) = seconds else { continue };
            match self.seek(&mut mpv, file, seconds, seeking).await {
                Ok(target) => seeking = Some(target),
                Err(e) => {
                    let _ = mpv
                        .command(json!(["show-text", format!("Seek failed: {e:#}")]))
                        .await;
                }
            }
        }
        check(child.wait().await?)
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
