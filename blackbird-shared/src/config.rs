//! The config file shared by blackbird's clients and tools, and the settings
//! they all read from it.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Filename of the config file inside the platform config dir.
pub const CONFIG_FILENAME: &str = "config.toml";

/// Returns the full path to the config file inside the user's config dir.
pub fn path() -> PathBuf {
    crate::paths::config_dir().join(CONFIG_FILENAME)
}

/// Loads the config file at [`path()`] as `T`, returning `T::default()` if the
/// file doesn't exist.
///
/// Each consumer can load its own view of the file, exposing only the fields
/// it cares about; unknown sections are ignored.
///
/// # Errors
///
/// Returns an error if the file exists but can't be read or parsed, so that
/// misconfiguration is surfaced rather than replaced by a default config.
pub fn load<T: Default + DeserializeOwned>() -> Result<T, ConfigError> {
    load_from(&path())
}

/// Loads the config file at `path` as `T`. See [`load`].
///
/// # Errors
///
/// Returns an error if the file exists but can't be read or parsed.
pub fn load_from<T: Default + DeserializeOwned>(path: &Path) -> Result<T, ConfigError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(
                "no config file found at {}, using default config",
                path.display()
            );
            return Ok(T::default());
        }
        Err(e) => return Err(ConfigError::new(path, ConfigErrorKind::Read(e))),
    };
    toml::from_str(&contents).map_err(|e| ConfigError::new(path, ConfigErrorKind::Parse(e)))
}

/// Serializes `config` to TOML and writes it to [`path()`], creating the
/// parent directory if needed.
///
/// # Errors
///
/// Returns an error if the config can't be serialized or written.
pub fn save<T: Serialize>(config: &T) -> Result<(), ConfigError> {
    save_to(&path(), config)
}

/// Serializes `config` to TOML and writes it to `path`. See [`save`].
///
/// # Errors
///
/// Returns an error if the config can't be serialized or written.
pub fn save_to<T: Serialize>(path: &Path, config: &T) -> Result<(), ConfigError> {
    let contents = toml::to_string(config)
        .map_err(|e| ConfigError::new(path, ConfigErrorKind::Serialize(e)))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ConfigError::new(path, ConfigErrorKind::CreateDir(e)))?;
    }
    std::fs::write(path, contents)
        .map_err(|e| ConfigError::new(path, ConfigErrorKind::Write(e)))?;
    tracing::info!("saved config to {}", path.display());
    Ok(())
}

/// An error that occurred while loading or saving the config file.
///
/// The [`Display`](std::fmt::Display) output reads correctly after "failed
/// to", e.g. "failed to parse the config file at ...".
#[derive(Debug)]
pub struct ConfigError {
    path: PathBuf,
    kind: ConfigErrorKind,
}
impl ConfigError {
    fn new(path: &Path, kind: ConfigErrorKind) -> Self {
        Self {
            path: path.to_owned(),
            kind,
        }
    }

    /// The path of the config file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What went wrong.
    pub fn kind(&self) -> &ConfigErrorKind {
        &self.kind
    }
}
impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.path.display();
        match &self.kind {
            ConfigErrorKind::Read(e) => write!(f, "read the config file at {path}: {e}"),
            ConfigErrorKind::Parse(e) => write!(f, "parse the config file at {path}: {e}"),
            ConfigErrorKind::Serialize(e) => {
                write!(f, "serialize the config for {path}: {e}")
            }
            ConfigErrorKind::CreateDir(e) => {
                write!(f, "create the directory for the config file at {path}: {e}")
            }
            ConfigErrorKind::Write(e) => write!(f, "write the config file at {path}: {e}"),
        }
    }
}
impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ConfigErrorKind::Read(e)
            | ConfigErrorKind::CreateDir(e)
            | ConfigErrorKind::Write(e) => Some(e),
            ConfigErrorKind::Parse(e) => Some(e),
            ConfigErrorKind::Serialize(e) => Some(e),
        }
    }
}

/// The ways in which loading or saving the config file can fail.
#[derive(Debug)]
pub enum ConfigErrorKind {
    /// The file exists, but couldn't be read.
    Read(std::io::Error),
    /// The file isn't valid TOML, or doesn't match the expected structure.
    Parse(toml::de::Error),
    /// The config couldn't be serialized to TOML.
    Serialize(toml::ser::Error),
    /// The directory containing the file couldn't be created.
    CreateDir(std::io::Error),
    /// The file couldn't be written.
    Write(std::io::Error),
}

/// Server connection settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Server {
    pub base_url: String,
    pub username: String,
    pub password: String,
    pub transcode: bool,
}
impl Default for Server {
    fn default() -> Self {
        Self {
            base_url: "http://localhost:4533".to_string(),
            username: "YOUR_USERNAME".to_string(),
            password: "YOUR_PASSWORD".to_string(),
            transcode: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde::{Deserialize, Serialize};

    use super::{ConfigErrorKind, Server, load_from, save_to};

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct TestConfig {
        server: Server,
    }

    /// A directory under the system temp dir that is removed on drop.
    struct TestDir(PathBuf);
    impl TestDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "blackbird-shared-config-test-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_missing_file_loads_the_default() {
        let dir = TestDir::new("missing");
        let config: TestConfig = load_from(&dir.0.join("config.toml")).unwrap();
        assert_eq!(config, TestConfig::default());
    }

    #[test]
    fn a_saved_config_loads_back_and_creates_its_directory() {
        let dir = TestDir::new("roundtrip");
        let path = dir.0.join("nested").join("config.toml");
        let config = TestConfig {
            server: Server {
                username: "someone".to_string(),
                ..Server::default()
            },
        };
        save_to(&path, &config).unwrap();
        assert_eq!(load_from::<TestConfig>(&path).unwrap(), config);
    }

    #[test]
    fn a_malformed_file_is_a_parse_error() {
        let dir = TestDir::new("malformed");
        let path = dir.0.join("config.toml");
        std::fs::create_dir_all(&dir.0).unwrap();
        std::fs::write(&path, "[server\nusername = ").unwrap();

        let error = load_from::<TestConfig>(&path).unwrap_err();
        assert!(matches!(error.kind(), ConfigErrorKind::Parse(_)));
        assert_eq!(error.path(), path);
        assert!(error.to_string().starts_with("parse the config file at "));
    }
}
