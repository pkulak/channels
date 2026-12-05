# channels

A terminal client for [Channels DVR](https://getchannels.com) that plays live TV and recordings in [mpv](https://mpv.io).

Browse the live guide or your recorded shows, including recordings still in progress. Playback resumes where you left off and syncs back to the DVR.

## Configuration

Create `channels/config.toml` in your config directory (`~/.config` on Linux, `~/Library/Application Support` on macOS):

```toml
server = "http://dvr.local:8089"

# Optional. Defaults to ["mpv"].
player = ["mpv", "--force-window=immediate"]
```

## Keys

| Key | Action |
| --- | --- |
| `Tab` | Switch between Live and Recordings |
| `↑` `↓` / `j` `k` | Move |
| `g` / `G` | First / last |
| `Enter` | Watch channel (Live) or open show / play episode (Recordings) |
| `←` `→` / `h` `l` | Step guide by 30 minutes (Live) or back / open (Recordings) |
| `Esc` | Back to shows |
| `q` | Quit |
