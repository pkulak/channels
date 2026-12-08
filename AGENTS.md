# channels

A Rust TUI (Ratatui) client for a self-hosted Channels DVR. It browses recordings and plays them in mpv, untranscoded. See README.md for what it does and how to configure it.

## Working here

- Build and test through the flake: `nix develop -c cargo clippy --all-targets -- -D warnings`, `nix develop -c cargo test`, `nix build`.
- The repo uses jj, colocated with Git. Flakes only see files jj has tracked, so run `jj st` before `nix build` after adding a file.
- Use the latest crates and toolchain. Don't copy patterns from Phil's older projects because they're his.
- `App::update` (src/app.rs) does no I/O, and doesn't read the clock: `main` sends `Msg::Tick`. It returns an `Effect`, which `main` runs as a task that sends a `Msg` back. Keep new features in that shape.
- The player (src/player.rs) is one long-lived task, with one mpv at a time. `main` sends it `Command`s from `Effect::Play` and `Effect::Control`, and turns its `Update`s into `Msg`s. Keys pressed in mpv come back to `App` as `Msg::PlayerKey`, so the TUI and mpv share one table of keys, `PLAYER_KEYS`, which the Now Playing hints come from too.

## The DVR's API

The server is https://tv.kulak.us. It needs no authentication from Phil's network. Nobody documents this API: everything below was found by reading the web app's network traffic and `bundle.js`.

### Library

- `GET /api/v1/shows`: shows, with `id`, `name`, `summary`, `image_url`, `episode_count`, `number_unwatched` and more.
- `GET /api/v1/shows/{id}/episodes`: newest first, with these fields:
  - `id` (the file ID), `season_number`, `episode_number`, `episode_title`
  - `event_title`, which sports use in place of `episode_title`
  - `created_at`, in milliseconds
  - `duration`, `playback_time`, `watched`
  - `completed`, false while recording
  - `commercials`, a flat list of start/end pairs in seconds
  - `thumbnail_url`, `corrupted`, `path`
- `GET /api/v1/episodes/{id}`: one episode, with the same fields, by file ID.
- `GET /api/v1/movies`: a flat list with `title` in place of `episode_title`. Phil's are all imported `.mkv` and `.mp4` files.
- `GET /api/v1/video_groups`: groups with `id` (a string like `videos-<hash>`), `name` and `video_count`. A group is the folder its videos are in. Groups don't nest, and higher folders don't appear.
- `GET /api/v1/video_groups/{id}/videos`: newest import first, with `video_title` (the file's name), `video_group_id` and the episode fields. Imported videos say `completed: false` even though they've finished.
- `GET /api/v1/all`: every file, including shows, movies and videos.
- `stream.mpg` serves movies and videos as their original files (`.mkv`, `.mp4`, `.webm` and so on), with byte ranges, and `/api/v1/episodes/{id}` works for their file IDs too.

### Files

- `GET /dvr/files/{id}/stream.mpg`: the original MPEG-TS, untranscoded. The video is MPEG-2 at 720p or 1080i, with AC-3 audio in 5.1 and stereo tracks.
  - **The server ignores the end of a byte range.** It sends from the start of the range to the end of the file, and for a recording in progress it keeps sending as the file grows. Never request a range without a reader that stops it, or `curl -o` will download the whole recording.
  - A recording in progress answers a range request with `content-range: bytes …/*`, with no total size. That's why mpv can't seek in it directly. `HEAD` does return its current `content-length`.
- `PUT /dvr/files/{id}/playback_time/{secs}`, `PUT /dvr/files/{id}/watch`, `PUT /dvr/files/{id}/unwatch`: resume position and watched state. The web player sends `playback_time` every few seconds.
- `/dvr/files/{id}/hls/master.m3u8`: HLS, which the web player uses. **Avoid it.** See below.

### Server state, read-only

- `GET /dvr`: status, with `activity` (recordings and streams running now) and `disk` (`free`, `used`, `total`).
- `GET /dvr/jobs`: scheduled and running recordings, with `FileID`.
- `GET /hls`: HLS sessions.
- `GET /log`: the last 5,000 lines of the server's log.

### Live TV

- `GET /devices`: the tuners. There's one HDHomeRun HDFX-2US, with **2 tuners**, receiving 87 over-the-air channels in MPEG-2 and AC-3, like the recordings.
- `GET /devices/ANY/guide?time={unix secs}&duration={secs}`: a list of `{Channel, Airings}`, one per channel.
  - `Channel` has `Number` (e.g. `2.1`), `Name` (e.g. `ABC`) and `Hidden`.
  - `Airings` include any already on at `time`. Each has `Time` (Unix seconds), `Duration` (seconds), `Title`, `EventTitle` for sports and `Summary`.
- `/devices/ANY/channels/{n}/stream.mpg?format=ts&codec=copy`: the channel live, as the server's own `channels.m3u` links it. It's a stream mpv can't seek, but mpv still pauses and rewinds within its own cache.
- `/devices/ANY/channels/{n}/hls`: avoid it, as with recordings.
- Each live stream occupies a tuner, so don't test with them.

## Why recordings in progress don't use HLS

We tried HLS first and dropped it:

- **Every HLS session writes a remux or transcode to `/shares/DVR/Streaming/sessions/` on the recordings disk.** Testing helped fill that disk once, and a recording failed (file 914 is now `corrupted`). The web UI's settings have a button that clears this cache.
- **Sessions are keyed by file and client IP.** Everyone behind `tv.kulak.us` comes from the proxy's IP (`immich.home`, 192.168.1.140), so all clients share one session per file. The master playlist hands back whatever settings that session last used, so asking for `?codec=copy` may get an H.264 transcode instead.
- The remuxed playlist (`indexed=true`) fails with `Playlist index is out of date` for files the server can't index.

What src/proxy.rs and src/player.rs do instead relies on behavior we tested:

- **Positions:** mpv runs with `--rebase-start-time=no`, so positions are the stream's own timestamps and agree across reloads. Under that option, `start=<t>` is absolute on the same scale.
- **Hand-off:** mpv moves from the pinned file to the follow stream in about 0.06 s, with positions continuous across the switch.
- **Reloads:** loading the recording again at a new size and position takes about 0.6 s.
- **Seek keys:** `keybind` over IPC plus `script-message` gets mpv's seek keys to the client.
- **Pending seeks:** while a seek is still under way, `time-pos` reports the old position until `playback-restart`. So consecutive seeks measure from the last seek's target.
- **Exit code 3** means some playlist entries failed. That's normal when a recording finishes just as the follow stream opens. mpv also exits with 3 when `--idle=once` runs out of files after a failure, so the player catches failures from `end-file` events instead.
- **Replacing:** mpv starts with `--idle=once` and gets every file through `loadfile`, whose reply gives a `playlist_entry_id`. Options passed to `loadfile` last only for that entry. Events up to the new entry's `start-file` still belong to the last file, so the player ignores them.

## Testing playback

- Point the client at `scripts/dvr-proxy.py`, not at the DVR. It passes reads through, logs writes (`playback_time`, `watch`) without sending them, and refuses live streams so a test can't take a tuner. Its log shows what the client asked for. Start it with `nix develop -c python3 -I scripts/dvr-proxy.py --log <file>`.
- Run mpv headless. Make a config directory with `channels/config.toml`:

  ```toml
  server = "http://127.0.0.1:8189"
  player = ["mpv", "--no-config", "--vo=null", "--ao=null", "--log-file=…"]
  ```

  Run the TUI in tmux with `XDG_CONFIG_HOME` pointing at that directory, e.g. `nix develop -c tmux new-session -d -s ch -x 120 -y 35 'XDG_CONFIG_HOME=… ./target/debug/channels'`. Press keys with `tmux send-keys -t ch` and read the screen with `tmux capture-pane -p -t ch`.
- The client's mpv socket is at `/tmp/.tmpXXXXXX/mpv.sock`, in a hidden directory. You can open a second IPC connection to it to press keys (`keypress`) and read properties.
- The nixpkgs mpv wrapper adds `--script=…` before your arguments, so match mpv processes on something like `input-ipc-server`, not on their first arguments.
- Quitting the TUI or killing its tmux session also kills every mpv it launched (`kill_on_drop`).
- **Phil watches this server.** Before testing a file, check `GET /dvr` activity. Don't write `playback_time` or watched state on real files without asking: test through the proxy, and connect to the DVR directly only when a test needs real writes or live TV.
