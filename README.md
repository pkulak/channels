# channels

A terminal client for [Channels DVR](https://getchannels.com). Browse your recorded shows and play an episode in [mpv](https://mpv.io), streaming the original recording without transcoding, or see what's on and watch it live.

## Configuration

Create `config.toml` in `channels/` under your config directory (`~/.config` on Linux, `~/Library/Application Support` on macOS):

```toml
server = "http://dvr.local:8089"
# optional: the mpv command, with any options. Defaults to ["mpv"].
player = ["mpv", "--force-window=immediate"]
```

## Playback

Subtitles start off; broadcasts carry closed captions, which mpv would otherwise show. Press `v` in mpv to show them.

Episodes resume where you left off, in this client or any other. While you watch, the client saves your position to the DVR every couple of seconds, as its web player does.

## Recordings in progress

The DVR can't tell mpv how long a recording still in progress is, so the client streams it through a small local proxy instead. mpv sees the recording as a finished file of its current size, which it can seek in, followed by a stream that keeps up as the recording grows. Playback moves from one to the other on its own, however far behind live you are.

mpv can't seek in that following stream, so the client takes over mpv's seek keys (`←` `→` 5 s, `↑` `↓` 60 s) for these recordings. Seeking past what was recorded when playback started reloads the recording at its new size; seeking past the live edge goes to it. Other ways to seek, like the progress bar, work only within the part recorded when playback started or last reloaded.

mpv shows the broadcast's own timestamps for these recordings, so its clock doesn't start at 0:00.

## Live TV

The Live tab, where the client starts, lists what's on every channel now. `←` and `→` move through the guide in half hours, so you can see what's on later; only what's on now can play.

A live channel plays untranscoded, like a recording, and takes one of the DVR's tuners while you watch. mpv keeps what it has played, so you can pause and rewind a few minutes.

## Keys

| Key | Action |
| --- | --- |
| `Tab` | Switch between Live and Recordings |
| `↑` `↓` / `j` `k` | Move |
| `g` / `G` | First / last |
| `Enter` / `l` | Open show, play episode |
| `Esc` / `h` | Back to shows |
| `←` `→` / `h` `l` | Live: earlier, later |
| `Enter` | Live: watch the channel |
| `q` | Quit |
