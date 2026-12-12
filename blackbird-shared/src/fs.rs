//! Writing files so that readers never see them half-written.
use std::{
    fs::{File, Metadata},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// How many symbolic links [`write_atomic`] follows before giving up, as
/// Linux does.
const MAX_SYMLINK_HOPS: usize = 40;

/// Replaces the file at `path` with `contents`, atomically: a reader (or the
/// next start, after a crash mid-write) sees either the old contents or the
/// new ones, never a truncated file. The parent directory must exist.
///
/// The contents are written to a temporary file beside the file, which is
/// then renamed over it. The temporary file is unique to this write, so that
/// concurrent writers (e.g. two instances of the app) can't interleave their
/// writes; the last rename wins.
///
/// If `path` is a symbolic link, the file it points to is replaced and the
/// link is kept, so that e.g. a config file kept in a dotfiles repository
/// stays in use. On Unix, the replacement keeps the old file's permissions,
/// and a new file is readable by its owner only, as the files written may
/// hold secrets (the config holds the server password). On Windows, the
/// replacement takes the permissions its directory gives new files.
///
/// # Errors
///
/// Returns an error if the symbolic links can't be followed, or the
/// temporary file can't be written or renamed over the file. The temporary
/// file is removed on failure.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);
    let path = resolve_symlinks(path)?;
    let existing = match std::fs::metadata(&path) {
        Ok(metadata) => Some(metadata),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut temp_path = path.as_os_str().to_owned();
    temp_path.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        WRITE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let temp_path = PathBuf::from(temp_path);
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut created = false;
    let result = (|| {
        let mut file = create_temp(&temp_path, existing.as_ref())?;
        created = true;
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&temp_path, &path)?;
        sync_dir(dir)
    })();
    if result.is_err() && created {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

/// Follows `path` through any symbolic links to the file they point to,
/// which need not exist.
fn resolve_symlinks(path: &Path) -> std::io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = std::fs::read_link(&path)?;
                // A relative target is relative to the link's directory;
                // joining an absolute one replaces the base.
                path = match path.parent() {
                    Some(parent) => parent.join(target),
                    None => target,
                };
            }
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!(
        "too many levels of symbolic links at {}",
        path.display()
    )))
}

/// Creates the temporary file at `path`, readable by its owner only, then
/// gives it the permissions of the `existing` file it will replace.
#[cfg(unix)]
fn create_temp(path: &Path, existing: Option<&Metadata>) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Some(existing) = existing {
        file.set_permissions(existing.permissions())?;
    }
    Ok(file)
}

/// Creates the temporary file at `path`, with the permissions its directory
/// gives new files.
#[cfg(windows)]
fn create_temp(path: &Path, _existing: Option<&Metadata>) -> std::io::Result<File> {
    File::create_new(path)
}

/// Makes a rename within `dir` durable. On Unix, a rename is only durable
/// once the directory itself is synced.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Makes a rename within `dir` durable. Windows offers no way to sync a
/// directory; `MoveFileEx`-based renames are journaled by NTFS.
#[cfg(windows)]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use blackbird_test_support::TestDir;

    use super::*;

    fn entries(dir: &Path) -> Vec<String> {
        let mut entries: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        entries
    }

    #[test]
    fn replaces_the_file_and_leaves_no_temporary_file() {
        let dir = TestDir::new();
        let path = dir.join("file.txt");
        std::fs::write(&path, "a much longer old version").unwrap();

        write_atomic(&path, b"new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(entries(&dir), ["file.txt"]);
    }

    /// The rename fails, as a non-empty directory is in the way; what is
    /// there survives, and the temporary file is cleaned up.
    #[test]
    fn a_failed_write_leaves_what_was_there_alone() {
        let dir = TestDir::new();
        let path = dir.join("target");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("old.txt"), "old").unwrap();

        assert!(write_atomic(&path, b"new").is_err());

        assert_eq!(
            std::fs::read_to_string(path.join("old.txt")).unwrap(),
            "old"
        );
        assert_eq!(entries(&dir), ["target"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_replacement_keeps_the_old_file_permissions() {
        let dir = TestDir::new();
        let path = dir.join("config.toml");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

        write_atomic(&path, b"new").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_is_readable_by_its_owner_only() {
        let dir = TestDir::new();
        let path = dir.join("config.toml");

        write_atomic(&path, b"new").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_file_is_replaced_through_the_link() {
        let dir = TestDir::new();
        std::fs::create_dir(dir.join("dotfiles")).unwrap();
        let target = dir.join("dotfiles").join("config.toml");
        std::fs::write(&target, "old").unwrap();
        let link = dir.join("config.toml");
        symlink("dotfiles/config.toml", &link).unwrap();

        write_atomic(&link, b"new").unwrap();

        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(entries(&dir.join("dotfiles")), ["config.toml"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_creates_the_file_it_points_to() {
        let dir = TestDir::new();
        let target = dir.join("config.toml.real");
        let link = dir.join("config.toml");
        symlink(&target, &link).unwrap();

        write_atomic(&link, b"new").unwrap();

        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }
}
