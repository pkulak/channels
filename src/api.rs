//! Client for the Channels DVR HTTP API.

use std::fmt;

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::header::{CONTENT_LENGTH, RANGE};
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct ShowId(String);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct VideoGroupId(String);

/// A file in the library, such as one episode, movie or video.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(transparent)]
pub struct FileId(String);

impl fmt::Display for ShowId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for VideoGroupId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Show {
    pub id: ShowId,
    pub name: String,
    pub episode_count: u32,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    pub last_recorded_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Episode {
    pub id: FileId,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub episode_title: Option<String>,
    /// Set instead of `episode_title` for sports, e.g. "Utah Jazz at Portland Trail Blazers".
    pub event_title: Option<String>,
    #[serde(with = "chrono::serde::ts_milliseconds")]
    pub created_at: DateTime<Utc>,
    pub watched: bool,
    /// False while the recording is still in progress.
    pub completed: bool,
    /// Commercial breaks as start and end pairs, in seconds from the start. Missing until
    /// the DVR has scanned the recording for them.
    #[serde(default)]
    pub commercials: Vec<f64>,
}

/// Imported movies are all finished, so `completed` doesn't matter.
#[derive(Clone, Debug, Deserialize)]
pub struct Movie {
    pub id: FileId,
    pub title: String,
    pub watched: bool,
}

/// The videos in one folder of the library. Groups don't nest: each is the folder its
/// videos are in, whatever folders that's in.
#[derive(Clone, Debug, Deserialize)]
pub struct VideoGroup {
    pub id: VideoGroupId,
    pub name: String,
    pub video_count: u32,
}

/// Imported videos are all finished, though the DVR says `completed: false`.
#[derive(Clone, Debug, Deserialize)]
pub struct Video {
    pub id: FileId,
    /// The file's name. `title` is the group's.
    pub video_title: String,
    pub watched: bool,
}

/// One channel's airings in the guide.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GuideChannel {
    pub channel: Channel,
    pub airings: Vec<Airing>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Channel {
    /// The guide number, e.g. "2.1".
    pub number: String,
    /// The network, e.g. "ABC".
    pub name: String,
    /// Hidden in the DVR's settings.
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Airing {
    #[serde(with = "chrono::serde::ts_seconds")]
    pub time: DateTime<Utc>,
    /// In seconds.
    pub duration: i64,
    pub title: String,
    /// Set for sports, e.g. "Big 12 Championship: Texas Tech vs. Utah".
    pub event_title: Option<String>,
}

impl GuideChannel {
    /// What's on at `time`, if the guide knows.
    pub fn airing_at(&self, time: DateTime<Utc>) -> Option<&Airing> {
        self.airings.iter().find(|a| a.is_on_at(time))
    }
}

impl Airing {
    pub fn end(&self) -> DateTime<Utc> {
        self.time + TimeDelta::seconds(self.duration)
    }

    pub fn is_on_at(&self, time: DateTime<Utc>) -> bool {
        self.time <= time && time < self.end()
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    server: Url,
}

impl Client {
    pub fn new(server: Url) -> Self {
        Self {
            http: reqwest::Client::new(),
            server,
        }
    }

    pub async fn shows(&self) -> Result<Vec<Show>> {
        self.get("api/v1/shows").await
    }

    /// Newest first.
    pub async fn episodes(&self, show: &ShowId) -> Result<Vec<Episode>> {
        self.get(&format!("api/v1/shows/{show}/episodes")).await
    }

    pub async fn movies(&self) -> Result<Vec<Movie>> {
        self.get("api/v1/movies").await
    }

    pub async fn video_groups(&self) -> Result<Vec<VideoGroup>> {
        self.get("api/v1/video_groups").await
    }

    pub async fn videos(&self, group: &VideoGroupId) -> Result<Vec<Video>> {
        self.get(&format!("api/v1/video_groups/{group}/videos"))
            .await
    }

    /// The airings on every channel between `start` and `start + duration`, including any
    /// already on at `start`.
    pub async fn guide(
        &self,
        start: DateTime<Utc>,
        duration: TimeDelta,
    ) -> Result<Vec<GuideChannel>> {
        let (start, duration) = (start.timestamp(), duration.num_seconds());
        self.get(&format!(
            "devices/ANY/guide?time={start}&duration={duration}"
        ))
        .await
    }

    /// A channel live, untranscoded. Each stream takes one of the DVR's tuners.
    pub fn live_url(&self, channel: &str) -> Url {
        self.url(&format!(
            "devices/ANY/channels/{channel}/stream.mpg?format=ts&codec=copy"
        ))
    }

    /// The original recording, untranscoded, with byte-range support for seeking.
    pub fn stream_url(&self, file: &FileId) -> Url {
        self.url(&format!("dvr/files/{file}/stream.mpg"))
    }

    /// The recording's size in bytes, which grows while it records.
    pub async fn size(&self, file: &FileId) -> Result<u64> {
        let response = self.http.head(self.stream_url(file)).send().await?;
        response
            .error_for_status()?
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok()?.parse().ok())
            .context("the DVR didn't give the recording's size")
    }

    /// The recording from byte `offset` to its end. The DVR ignores the end of a range, and
    /// while recording it keeps sending as the file grows.
    pub async fn stream_from(&self, file: &FileId, offset: u64) -> Result<reqwest::Response> {
        let response = self
            .http
            .get(self.stream_url(file))
            .header(RANGE, format!("bytes={offset}-"))
            .send()
            .await?;
        Ok(response.error_for_status()?)
    }

    /// Where playback got to, in seconds from the start of the recording, as last saved by
    /// any client. 0 once it's been watched.
    pub async fn playback_time(&self, file: &FileId) -> Result<f64> {
        #[derive(Deserialize)]
        struct Episode {
            playback_time: f64,
        }
        let episode: Episode = self.get(&format!("api/v1/episodes/{file}")).await?;
        Ok(episode.playback_time)
    }

    /// Saves where playback got to, in seconds from the start of the recording.
    pub async fn set_playback_time(&self, file: &FileId, seconds: u64) -> Result<()> {
        let url = self.url(&format!("dvr/files/{file}/playback_time/{seconds}"));
        self.http.put(url).send().await?.error_for_status()?;
        Ok(())
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self.http.get(self.url(path)).send().await?;
        Ok(response.error_for_status()?.json().await?)
    }

    fn url(&self, path: &str) -> Url {
        self.server
            .join(path)
            .expect("API paths are valid relative URLs")
    }
}
