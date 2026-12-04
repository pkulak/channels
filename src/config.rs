use anyhow::{Context, Result};
use serde::Deserialize;
use url::Url;

#[derive(Deserialize)]
pub struct Config {
    /// Base URL of the Channels DVR server, e.g. `http://dvr.local:8089`.
    pub server: Url,
    /// The mpv command, with any options; the client adds the stream and, for recordings
    /// in progress, options to control mpv.
    #[serde(default = "default_player")]
    pub player: Vec<String>,
}

fn default_player() -> Vec<String> {
    vec!["mpv".into()]
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = dirs::config_dir()
            .context("couldn't find the config directory")?
            .join("channels/config.toml");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("couldn't read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("couldn't parse {}", path.display()))
    }
}
