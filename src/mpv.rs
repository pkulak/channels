//! A client for mpv's JSON IPC (<https://mpv.io/manual/stable/#json-ipc>).

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixStream, unix::OwnedWriteHalf},
    sync::{mpsc, oneshot},
};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

/// An event mpv sent on its own, rather than in reply to a command.
#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    /// Sent by the `script-message` command, e.g. from a key binding.
    ClientMessage { args: Vec<String> },
    /// Playback started, or resumed after a seek or a file loading.
    PlaybackRestart,
    /// A playlist entry began loading. Events before it may still be about the last one.
    StartFile { playlist_entry_id: i64 },
    /// A playlist entry stopped, e.g. with `reason` "eof", "stop" or "error".
    EndFile {
        reason: String,
        playlist_entry_id: i64,
        file_error: Option<String>,
    },
    /// A property given to `observe_property` changed. `data` is null while it's unavailable.
    PropertyChange {
        name: String,
        #[serde(default)]
        data: Value,
    },
    #[serde(other)]
    Other,
}

pub struct Mpv {
    writer: OwnedWriteHalf,
    pending: Pending,
    next_id: u64,
}

impl Mpv {
    /// Connects to the socket of an mpv started with `--input-ipc-server`, waiting for mpv to
    /// create it. Events arrive on the receiver until mpv exits.
    pub async fn connect(socket: &Path) -> Result<(Self, mpsc::UnboundedReceiver<Event>)> {
        let mut attempts = 0;
        let stream = loop {
            match UnixStream::connect(socket).await {
                Ok(stream) => break stream,
                Err(_) if attempts < 50 => {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(e) => return Err(e).context("couldn't connect to mpv"),
            }
        };
        let (reader, writer) = stream.into_split();
        let pending = Pending::default();
        let (events_tx, events) = mpsc::unbounded_channel();

        let replies = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match message.get("request_id").and_then(Value::as_u64) {
                    Some(id) => {
                        if let Some(reply) = replies.lock().unwrap().remove(&id) {
                            let _ = reply.send(match message["error"].as_str() {
                                Some("success") => Ok(message["data"].clone()),
                                error => Err(anyhow!("mpv: {}", error.unwrap_or("bad reply"))),
                            });
                        }
                    }
                    None => {
                        if let Ok(event) = serde_json::from_value(message) {
                            let _ = events_tx.send(event);
                        }
                    }
                }
            }
            // dropping the pending senders fails any command still waiting
            replies.lock().unwrap().clear();
        });

        Ok((
            Self {
                writer,
                pending,
                next_id: 0,
            },
            events,
        ))
    }

    /// Runs a command, given as an array of arguments or an object of named ones, and returns
    /// its result.
    pub async fn command(&mut self, command: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let (reply, result) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, reply);
        let mut line = json!({ "command": command, "request_id": id }).to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        result.await.context("mpv closed the connection")?
    }

    pub async fn get<T: DeserializeOwned>(&mut self, property: &str) -> Result<T> {
        let value = self.command(json!(["get_property", property])).await?;
        serde_json::from_value(value).with_context(|| format!("unexpected mpv {property}"))
    }
}
