# channels

A terminal client for [Channels DVR](https://getchannels.com). Browse your recorded shows and play an episode in an external player, streaming the original recording without transcoding.

## Configuration

Create `config.toml` in `channels/` under your config directory (`~/.config` on Linux, `~/Library/Application Support` on macOS):

```toml
server = "http://dvr.local:8089"
# optional; the stream URL is appended. Defaults to ["mpv"].
player = ["mpv", "--force-window=immediate"]
```

## Keys

| Key | Action |
| --- | --- |
| `↑` `↓` / `j` `k` | Move |
| `g` / `G` | First / last |
| `Enter` / `l` | Open show, play episode |
| `Esc` / `h` | Back to shows |
| `q` | Quit |
