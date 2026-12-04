use std::process::Stdio;

use anyhow::{Context, Result};
use tokio::process::{Child, Command};
use url::Url;

/// An external video player, started once per stream.
pub struct Player {
    program: String,
    args: Vec<String>,
}

impl Player {
    pub fn new(command: &[String]) -> Result<Self> {
        let (program, args) = command
            .split_first()
            .context("the player command is empty")?;
        Ok(Self {
            program: program.clone(),
            args: args.to_vec(),
        })
    }

    pub fn play(&self, url: &Url) -> Result<Child> {
        Command::new(&self.program)
            .args(&self.args)
            .arg(url.as_str())
            // keep the player off the terminal the TUI is drawing on
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("couldn't start {}", self.program))
    }
}
