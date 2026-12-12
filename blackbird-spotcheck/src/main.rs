use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context as _;
use serde::Deserialize;

use crate::common::Albums;

mod common;
mod spotify;

/// The score above which [`fuzzy_match`] takes two names to be the same.
const MATCH_THRESHOLD: f64 = 0.8;

/// Partial view of the shared blackbird config: only the fields this tool
/// needs. Unknown sections written by the clients are ignored on load.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Config {
    server: blackbird_shared::config::Server,
}

/// The server's albums, arranged for matching Spotify albums against them.
#[derive(Default)]
struct ServerAlbums {
    /// `"{artist} - {album}"`, lowercased and normalized, for exact matches.
    exact: HashSet<String>,
    /// The normalized album names of each normalized artist name, for fuzzy
    /// matches.
    by_artist: HashMap<String, Vec<String>>,
}

impl ServerAlbums {
    fn new<'a>(albums: impl IntoIterator<Item = &'a blackbird_state::Album>) -> Self {
        let mut server_albums = Self::default();
        for album in albums {
            let normalized_album = normalize_album_name(&album.name);
            server_albums.exact.insert(format!(
                "{} - {normalized_album}",
                album.artist.to_lowercase()
            ));
            server_albums
                .by_artist
                .entry(normalize_artist_name(&album.artist))
                .or_default()
                .push(normalized_album);
        }
        server_albums
    }

    /// How the Spotify album `album` by `artist` matches one of the server's
    /// albums, if it does.
    fn find(&self, artist: &str, album: &str) -> Option<&'static str> {
        let normalized_album = normalize_album_name(album);
        if self
            .exact
            .contains(&format!("{} - {normalized_album}", artist.to_lowercase()))
        {
            return Some("exact");
        }

        let normalized_artist = normalize_artist_name(artist);
        self.by_artist
            .iter()
            .filter(|(server_artist, _)| {
                fuzzy_match(&normalized_artist, server_artist) > MATCH_THRESHOLD
            })
            .flat_map(|(_, albums)| albums)
            .any(|server_album| fuzzy_match(&normalized_album, server_album) > MATCH_THRESHOLD)
            .then_some("fuzzy")
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let subscriber = tracing_subscriber::FmtSubscriber::new();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    tracing::info!(
        "Loading configuration from {}...",
        blackbird_shared::config::path().display()
    );
    let config: Config =
        blackbird_shared::config::load().map_err(|e| anyhow::anyhow!("failed to {e}"))?;

    let spotify_data_path = std::env::args().nth(1).map(PathBuf::from);
    let output_dir = Path::new("spotcheck-output");
    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create {}", output_dir.display()))?;
    let albums_path = output_dir.join("albums.ndjson");

    let albums = if let Some(spotify_data_path) = spotify_data_path {
        tracing::info!("Parsing Spotify data from: {:?}", spotify_data_path);
        let albums =
            tokio::task::block_in_place(|| spotify::parse_and_collate_data(&spotify_data_path))?;
        tracing::info!("Saving parsed data to output directory...");
        albums.save(&albums_path)?;
        albums
    } else {
        tracing::info!("Loading existing parsed data from output directory...");
        Albums::load(&albums_path).with_context(|| {
            format!(
                "failed to load {}; pass the directory of a Spotify data export to parse it",
                albums_path.display()
            )
        })?
    };

    tracing::info!("Sorting albums by play count...");
    let mut albums_vec = albums.0.into_values().collect::<Vec<_>>();
    albums_vec.sort_by_key(|album| Reverse(album.play_count));

    tracing::info!("Generating top albums report...");
    let mut output = std::fs::File::create(output_dir.join("top-albums.md"))?;
    writeln!(output, "# Top albums")?;
    for (i, album) in albums_vec.iter().enumerate() {
        writeln!(
            output,
            "{}: {} - {} ({} plays)",
            i + 1,
            album.album_id.artist,
            album.album_id.album,
            album.play_count
        )?;
    }

    tracing::info!("Connecting to Subsonic server...");
    let client = blackbird_state::bs::Client::new(
        config.server.base_url,
        config.server.username,
        config.server.password,
        "blackbird-spotcheck",
    );

    tracing::info!("Fetching all albums from Subsonic...");
    let server_albums = blackbird_state::Album::fetch_all(&client).await?;
    tracing::info!("Found {} albums in Subsonic", server_albums.len());
    let server_albums = Arc::new(ServerAlbums::new(&server_albums));

    tracing::info!("Generating missing albums report...");
    let mut output = std::fs::File::create(output_dir.join("top-missing-albums.md"))?;
    writeln!(output, "# Top missing albums")?;

    let mut found_output = std::fs::File::create(output_dir.join("top-found-albums.md"))?;
    writeln!(found_output, "# Top found albums")?;

    // Fuzzy matching is CPU-bound, so match a chunk of albums at a time on
    // the blocking threads.
    let chunk_size = 100;
    let mut all_results = Vec::new();

    for (chunk_idx, chunk) in albums_vec.chunks(chunk_size).enumerate() {
        tracing::info!(
            "Processing chunk {} of {}",
            chunk_idx + 1,
            albums_vec.len().div_ceil(chunk_size)
        );

        let tasks: Vec<_> = chunk
            .iter()
            .map(|album| {
                let server_albums = server_albums.clone();
                let album = album.clone();
                tokio::task::spawn_blocking(move || {
                    let match_kind =
                        server_albums.find(&album.album_id.artist, &album.album_id.album);
                    (album, match_kind)
                })
            })
            .collect();

        // `join_all` keeps the order of the tasks, so the results stay in
        // play count order.
        for result in futures::future::join_all(tasks).await {
            all_results.push(result?);
        }
    }

    let mut found_counter = 0;
    let mut missing_counter = 0;

    for (album, match_type) in all_results {
        match match_type {
            Some(match_kind) => {
                writeln!(
                    found_output,
                    "{}: {} - {} ({} plays) [{}]",
                    found_counter + 1,
                    album.album_id.artist,
                    album.album_id.album,
                    album.play_count,
                    match_kind
                )?;
                found_counter += 1;
            }
            None => {
                writeln!(
                    output,
                    "{}: {} - {} ({} plays)",
                    missing_counter + 1,
                    album.album_id.artist,
                    album.album_id.album,
                    album.play_count
                )?;
                missing_counter += 1;
            }
        }
    }

    tracing::info!(
        "Found {} albums in Subsonic, {} missing",
        found_counter,
        missing_counter
    );

    tracing::info!("blackbird-spotcheck completed successfully!");
    Ok(())
}

fn fuzzy_match(a: &str, b: &str) -> f64 {
    let a_lower = a.to_lowercase();
    let b_lower = b.to_lowercase();

    if a_lower == b_lower {
        return 1.0;
    }

    let jaro = jaro_similarity(&a_lower, &b_lower);
    let winkler = winkler_similarity(&a_lower, &b_lower, jaro);

    let word_similarity = word_based_similarity(&a_lower, &b_lower);

    winkler.max(word_similarity)
}

fn jaro_similarity(s1: &str, s2: &str) -> f64 {
    if s1 == s2 {
        return 1.0;
    }

    let s1: Vec<char> = s1.chars().collect();
    let s2: Vec<char> = s2.chars().collect();
    let (len1, len2) = (s1.len(), s2.len());

    if len1 == 0 || len2 == 0 || (len1 + len2 <= 2) {
        return 0.0;
    }

    let match_distance = (len1.max(len2) / 2) - 1;
    let mut s1_matches = vec![false; len1];
    let mut s2_matches = vec![false; len2];

    let mut matches = 0;

    for (i, c1) in s1.iter().enumerate() {
        let start = i.saturating_sub(match_distance);
        let end = (i + match_distance + 1).min(len2);

        for (j, c2) in s2.iter().enumerate().take(end).skip(start) {
            if !s2_matches[j] && c1 == c2 {
                s1_matches[i] = true;
                s2_matches[j] = true;
                matches += 1;
                break;
            }
        }
    }

    if matches == 0 {
        return 0.0;
    }

    let mut transpositions = 0;
    let mut k = 0;

    for (i, matched) in s1_matches.iter().enumerate() {
        if *matched {
            while !s2_matches[k] {
                k += 1;
            }
            if s1[i] != s2[k] {
                transpositions += 1;
            }
            k += 1;
        }
    }

    let m = matches as f64;
    let t = (transpositions / 2) as f64;

    (m / len1 as f64 + m / len2 as f64 + (m - t) / m) / 3.0
}

fn winkler_similarity(s1: &str, s2: &str, jaro: f64) -> f64 {
    if jaro < 0.7 {
        return jaro;
    }

    let prefix_length = s1
        .chars()
        .zip(s2.chars())
        .take_while(|(a, b)| a == b)
        .count()
        .min(4);

    jaro + 0.1 * prefix_length as f64 * (1.0 - jaro)
}

fn word_based_similarity(s1: &str, s2: &str) -> f64 {
    let words1: HashSet<_> = s1.split_whitespace().collect();
    let words2: HashSet<_> = s2.split_whitespace().collect();

    if words1.is_empty() && words2.is_empty() {
        return 1.0;
    }

    if words1.is_empty() || words2.is_empty() {
        return 0.0;
    }

    let intersection = words1.intersection(&words2).count();
    let union = words1.union(&words2).count();

    intersection as f64 / union as f64
}

fn normalize_artist_name(artist: &str) -> String {
    artist
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Strips parenthesized content from the end of album names.
/// For example: "Visions (2017 Remaster)" becomes "Visions".
fn strip_album_parentheses(album_name: &str) -> String {
    let trimmed = album_name.trim_end();
    if let Some(idx) = trimmed.rfind('(') {
        let before = &trimmed[..idx];
        let after = &trimmed[idx..];
        if after.ends_with(')') && before.chars().last().is_none_or(|c| c.is_whitespace()) {
            return before.trim_end().to_string();
        }
    }
    album_name.to_string()
}

/// Removes common superfluous words from a lowercased album name. Only whole
/// words are removed, so "album name deluxe edition" becomes "album name",
/// but "editionary" is left alone.
fn strip_superfluous_words(album_name: &str) -> String {
    const SUPERFLUOUS_WORDS: &[&str] = &[
        "edition",
        "deluxe",
        "remaster",
        "remastered",
        "ep",
        "lp",
        "single",
        "live",
        "acoustic",
        "unplugged",
        "studio",
        "original",
        "classic",
        "anniversary",
        "special",
        "limited",
        "expanded",
        "complete",
        "full",
        "extended",
        "bonus",
        "extra",
        "plus",
        "reissue",
        "import",
        "international",
        "uk",
        "us",
        "european",
        "american",
        "version",
        "remix",
        "explicit",
        "clean",
        "instrumental",
        "vocal",
        "demo",
        "rough",
        "alternate",
        "alternative",
        "take",
        "outtake",
        "part",
        "chapter",
        "volume",
        "vol",
        "disc",
        "cd",
        "vinyl",
        "digital",
        "streaming",
        "download",
        "online",
        "internet",
        "web",
        "physical",
        "hardcopy",
    ];

    album_name
        .split_whitespace()
        .filter(|word| !SUPERFLUOUS_WORDS.contains(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Lowercases an album name and removes its trailing parenthesized content
/// and superfluous words.
fn normalize_album_name(album_name: &str) -> String {
    let lowercased = album_name.to_lowercase();
    let stripped = strip_album_parentheses(&lowercased);
    strip_superfluous_words(&stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_album_parentheses() {
        assert_eq!(
            strip_album_parentheses("Visions (2017 Remaster)"),
            "Visions"
        );
        assert_eq!(
            strip_album_parentheses("Album Name (Deluxe Edition)"),
            "Album Name"
        );
        assert_eq!(strip_album_parentheses("Test (2023)"), "Test");

        assert_eq!(strip_album_parentheses("Album Name"), "Album Name");
        assert_eq!(strip_album_parentheses("Album (Name)"), "Album");
        assert_eq!(
            strip_album_parentheses("Album Name (Remaster) (2023)"),
            "Album Name (Remaster)"
        );
        assert_eq!(
            strip_album_parentheses("Album Name (Remaster) - Bonus"),
            "Album Name (Remaster) - Bonus"
        );

        assert_eq!(strip_album_parentheses(""), "");
        assert_eq!(strip_album_parentheses("(Remaster)"), "");
        assert_eq!(strip_album_parentheses("Album Name ()"), "Album Name");
        assert_eq!(strip_album_parentheses("Album Name ( )"), "Album Name");

        assert_eq!(
            strip_album_parentheses("Album Name   (Remaster)   "),
            "Album Name"
        );

        assert_eq!(
            strip_album_parentheses("Album Name (Remaster"),
            "Album Name (Remaster"
        );
        assert_eq!(
            strip_album_parentheses("Album Name Remaster)"),
            "Album Name Remaster)"
        );
    }

    #[test]
    fn test_strip_superfluous_words() {
        assert_eq!(strip_superfluous_words("album name edition"), "album name");
        assert_eq!(strip_superfluous_words("album name ep"), "album name");
        assert_eq!(strip_superfluous_words("album name deluxe"), "album name");
        assert_eq!(strip_superfluous_words("album name remaster"), "album name");

        // Only single words are removed, so multi-word phrases stay.
        assert_eq!(
            strip_superfluous_words("album name greatest hits"),
            "album name greatest hits"
        );
        assert_eq!(
            strip_superfluous_words("album name best of"),
            "album name best of"
        );
        assert_eq!(
            strip_superfluous_words("album name radio edit"),
            "album name radio edit"
        );

        assert_eq!(
            strip_superfluous_words("album name deluxe edition remaster"),
            "album name"
        );
        assert_eq!(
            strip_superfluous_words("album name greatest hits deluxe edition"),
            "album name greatest hits"
        );

        assert_eq!(strip_superfluous_words("album name"), "album name");
        assert_eq!(strip_superfluous_words("replace"), "replace"); // Not "rlace": only whole words are removed.
        assert_eq!(strip_superfluous_words("editionary"), "editionary"); // Not "ary".
        assert_eq!(strip_superfluous_words("my ep collection"), "my collection");

        assert_eq!(strip_superfluous_words(""), "");
        assert_eq!(strip_superfluous_words("edition"), "");
        assert_eq!(strip_superfluous_words("   edition   "), "");
        assert_eq!(strip_superfluous_words("edition album"), "album");
    }

    fn server_album(artist: &str, name: &str) -> blackbird_state::Album {
        blackbird_state::Album {
            name: name.into(),
            artist: artist.into(),
            ..blackbird_state::test_support::album(name)
        }
    }

    #[test]
    fn find_matches_an_artist_without_its_leading_article() {
        let server_albums = ServerAlbums::new(&[server_album("The Beatles", "Abbey Road")]);
        assert_eq!(server_albums.find("Beatles", "Abbey Road"), Some("fuzzy"));
        assert_eq!(server_albums.find("Beatles", "Revolver"), None);
    }

    #[test]
    fn normalize_album_name_ignores_case() {
        assert_eq!(
            normalize_album_name("Visions DELUXE Edition (2017 Remaster)"),
            "visions"
        );
        assert_eq!(normalize_album_name("Album NAME"), "album name");
    }
}
