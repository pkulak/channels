# channels

A terminal client for [Channels DVR](https://getchannels.com) that plays live TV and recordings in [mpv](https://mpv.io).

![The Live tab, listing what's on each channel now](docs/screenshot.png)

Browse the live guide or your library of shows, movies and videos, including recordings still in progress. Playback resumes where you left off and syncs back to the DVR. Quitting the client closes its players.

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
| `Tab` / `Shift-Tab` | Next / previous tab: Live, Shows, Movies, Videos |
| `↑` `↓` / `j` `k` | Move |
| `g` / `G` | First / last |
| `Enter` | Watch channel (Live), open show or video group, or play |
| `←` `→` / `h` `l` | Step guide by 30 minutes (Live), or back / open |
| `Esc` | Back to shows or video groups |
| `q` | Quit |
