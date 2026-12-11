//! Writing files so that readers never see them half-written.
use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Replaces the file at `path` with `contents`, atomically: a reader (or the
/// next start, after a crash mid-write) sees either the old contents or the
/// new ones, never a truncated file. The parent directory must exist.
///
/// The contents are written to a temporary file in the same directory, which
/// is then renamed over `path`. The temporary file is unique to this write,
/// so that concurrent writers (e.g. two instances of the app) can't
/// interleave their writes; the last rename wins.
///
/// # Errors
///
/// Returns an error if the temporary file can't be written, or renamed over
/// `path`. The temporary file is removed on failure.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);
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
    let result = (|| {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&temp_path, path)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

/// Makes a rename within `dir` durable. On Unix, a rename is only durable
/// once the directory itself is synced.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Makes a rename within `dir` durable. Windows offers no way to sync a
/// directory; `MoveFileEx`-based renames are journaled by NTFS.
#[cfg(windows)]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use blackbird_test_support::TestDir;

    use super::*;

    #[test]
    fn replaces_the_file_and_leaves_no_temporary_file() {
        let dir = TestDir::new();
        let path = dir.join("file.txt");
        std::fs::write(&path, "a much longer old version").unwrap();

        write_atomic(&path, b"new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let entries: Vec<_> = std::fs::read_dir(&*dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn a_failed_write_leaves_the_old_file_alone() {
        let dir = TestDir::new();
        let path = dir.join("missing").join("file.txt");

        assert!(write_atomic(&path, b"new").is_err());

        assert!(!path.exists());
    }
}
