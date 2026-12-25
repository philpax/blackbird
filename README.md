# blackbird

`blackbird` is a Subsonic protocol client by me, for me. I don't expect anyone to match my kind of freak, but I open-source most of my software, so here it is. It's designed to get as close to my original foobar2000 theme as possible, while being at least somewhat practical to use.

I would still use foobar2000, but I run Linux these days, and I don't really feel like running it under Wine. I also want my music to be streamable, so I'm using Navidrome to host my music collection.

Unfortunately, the existing Navidrome/Subsonic clients don't really hit the right spot. They're not dense enough, they're not optimised for my workflow, or they're on their third rewrite.

`blackbird` is my workaround for that.

---

When I was a younger lad, I used to main foobar2000. This is what my highly-customised theme looked like:

![foobar2000 theme](./docs/fb2k.png)

`blackbird` is not quite that dense, I'm afraid, but all things considered, it's probably nicer on the eyes.

## Building and running

`blackbird` is a terminal UI written in Rust. With a Rust toolchain installed, build and run it with:

```sh
cargo build --release
cargo run --release
```

On Linux, it needs the ALSA development libraries, and on x86_64 the build links with clang and lld. The `flake.nix` provides these: run `nix develop` to get a shell with them. The flake can also build and run `blackbird` directly with `nix build .#blackbird` and `nix run .`, and exposes `overlays.default` for use in a wider Nix configuration.

Media keys and the system's now-playing display work on Linux (MPRIS) and Windows (SMTC). There is no support for them on macOS yet; `blackbird-media-controls` is where it would go.

## Connecting to a server

`blackbird` reads the server to connect to from the `[server]` section of `config.toml` (see below for where that lives):

```toml
[server]
base_url = "http://localhost:4533"
username = "YOUR_USERNAME"
password = "YOUR_PASSWORD"
transcode = false
```

- `base_url` is the server's address, without the `/rest` suffix (default `http://localhost:4533`, Navidrome's default port).
- `username` and `password` are your account's credentials. The password is stored in plain text in the config file, so keep the file private.
- `transcode` asks the server to transcode tracks to MP3 before streaming them (default `false`).

`blackbird` saves its config when it exits, so the file appears with these defaults after the first run if you haven't created it yourself.

## File locations

`blackbird` stores its files in platform-specific directories using the [etcetera](https://crates.io/crates/etcetera) crate's app strategy, which follows the XDG base directories on Linux and macOS (honouring `$XDG_CONFIG_HOME`, `$XDG_CACHE_HOME`, and `$XDG_DATA_HOME`) and uses Known Folders on Windows:

| Purpose | Linux and macOS | Windows |
|---|---|---|
| Config (`config.toml`) | `~/.config/blackbird/` | `%APPDATA%/philpax/blackbird/config/` |
| Cache (library and album art) | `~/.cache/blackbird/` | `%LOCALAPPDATA%/philpax/blackbird/cache/` |
| Data (logs) | `~/.local/share/blackbird/` | `%APPDATA%/philpax/blackbird/data/` |

The cache directory holds `library/`, the library cache with one file per server and user, and `album-art-cache/`, low-resolution album art thumbnails with one subdirectory per server named after a hash of its base URL. `now-playing/` holds the covers of the last few tracks played, for programs that show what is playing. Any of them can be deleted at any time; they are fetched again from the server.

The client writes its log to the data directory as `blackbird.log`, which is replaced each time it starts. A build with the `profiling` feature (`cargo run --release --features profiling`) also writes the timing of each track load and server request there, as `blackbird-profile.log`.

### Sidebar and similar songs

The current-track sidebar is split into ordered components configured under `[layout.sidebar]`:

- `enabled` — whether the sidebar is visible at runtime; toggle with `t` in the TUI. Which side the sidebar sits on is `position` below.
- `position` — which side the sidebar sits on (`"left"` or `"right"`, default `"right"`).
- `components` — the ordered component list, e.g. `["lyrics", "similar_songs"]` (default).
- `similar_songs_count` — how many similar songs to request (default 20).

Similar songs come from the server's OpenSubsonic surface. blackbird discovers the server's extensions via `getOpenSubsonicExtensions` at load/reload: when the server advertises `sonicSimilarity` (e.g. Navidrome with the AudioMuse-AI plugin), the sonic-similarity endpoint is used; otherwise it falls back to the standard Subsonic `getSimilarSongs`.

---

The contributing guidelines in [CONTRIBUTING.md](./CONTRIBUTING.md) are adapted from [philpax/contributing-templates](https://github.com/philpax/contributing-templates), which in turn derives from [nextest's AGENTS.md](https://github.com/nextest-rs/nextest/blob/main/AGENTS.md).
