# `blackbird-spotcheck`

Connects to a Subsonic server and compares the albums present with your Spotify collection, as represented by the GDPR data export you get.

Pass the export's directory as the only argument. It should include:

- the `Spotify Extended Streaming History` folder with JSON files
- the `YourLibrary.json` file

The parsed albums are saved to `spotcheck-output/albums.ndjson` in the current directory, along with the reports (`top-albums.md`, `top-found-albums.md`, and `top-missing-albums.md`). Run it again without an argument to reuse the parsed albums instead of parsing the export again.

The server's address and credentials are read from the `[server]` section of blackbird's `config.toml`.
