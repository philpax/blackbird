//! The playing track's cover as a file, for programs outside blackbird to
//! read. The media controls give its path to the system.

use std::{
    cmp::Reverse,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
};

use blackbird_core::blackbird_state::CoverArtId;
use blackbird_shared::{fs::write_atomic, hash::stable_hash};
use image::guess_format;

use crate::thread_pool::ThreadPool;

/// How many covers are kept. Only the playing track's is needed, but other
/// instances of blackbird write to the same directory, and a program may
/// still be reading the last track's.
const MAX_FILES: usize = 16;

/// The playing track's cover, as the server sent it.
#[derive(Debug, Clone, Copy)]
pub struct Cover<'a> {
    /// The URL of the server, whose ids name its own art.
    pub server: &'a str,
    pub id: &'a CoverArtId,
    pub bytes: &'a Arc<[u8]>,
}

/// Writes covers to a directory, in the background, as they are asked for.
pub struct CoverFile {
    dir: PathBuf,
    pool: ThreadPool,
    current: Option<Current>,
    written_tx: Sender<(PathBuf, io::Result<()>)>,
    written_rx: Receiver<(PathBuf, io::Result<()>)>,
}

/// The cover that was last asked for.
struct Current {
    server: String,
    id: CoverArtId,
    bytes: Arc<[u8]>,
    path: PathBuf,
    /// Whether the file is there to be read.
    ready: bool,
}

impl CoverFile {
    /// Keeps covers in `dir`, which is created when it is first needed.
    pub fn new(dir: PathBuf) -> Self {
        Self::with_pool(dir, ThreadPool::new(1))
    }

    fn with_pool(dir: PathBuf, pool: ThreadPool) -> Self {
        let (written_tx, written_rx) = mpsc::channel();
        Self {
            dir,
            pool,
            current: None,
            written_tx,
            written_rx,
        }
    }

    /// The path of the file holding `cover`, or `None` while it is being
    /// written, or if it couldn't be.
    pub fn path(&mut self, cover: Cover<'_>) -> Option<PathBuf> {
        let is_current = self.current.as_ref().is_some_and(|current| {
            current.server == cover.server
                && current.id == *cover.id
                && Arc::ptr_eq(&current.bytes, cover.bytes)
        });
        if !is_current {
            self.write(cover);
        }
        for (path, result) in self.written_rx.try_iter() {
            match result {
                Ok(()) => {
                    if let Some(current) = self.current.as_mut().filter(|c| c.path == path) {
                        current.ready = true;
                    }
                }
                Err(e) => tracing::warn!("failed to write the cover {}: {e}", path.display()),
            }
        }
        self.current
            .as_ref()
            .filter(|current| current.ready)
            .map(|current| current.path.clone())
    }

    fn write(&mut self, cover: Cover<'_>) {
        let path = self.dir.join(file_name(cover));
        if let Some(current) = self.current.as_mut().filter(|c| c.path == path) {
            // The same image, loaded again.
            current.bytes = cover.bytes.clone();
            return;
        }
        self.current = Some(Current {
            server: cover.server.to_owned(),
            id: cover.id.clone(),
            bytes: cover.bytes.clone(),
            path: path.clone(),
            ready: false,
        });
        let dir = self.dir.clone();
        let bytes = cover.bytes.clone();
        let written_tx = self.written_tx.clone();
        self.pool.spawn(move || {
            // A file that exists is written again, which makes it the newest
            // and so the last to be removed.
            let result = fs::create_dir_all(&dir).and_then(|()| write_atomic(&path, &bytes));
            if let Err(e) = remove_oldest(&dir) {
                tracing::debug!("failed to remove old covers: {e}");
            }
            // The controls may be gone.
            let _ = written_tx.send((path, result));
        });
    }
}

/// A name that only this image has: programs keep the image they read from a
/// path, and another server's same id may name different art.
fn file_name(cover: Cover<'_>) -> String {
    let hash = stable_hash(
        cover
            .server
            .bytes()
            .chain([0])
            .chain(cover.id.0.bytes())
            .chain([0])
            .chain(cover.bytes.iter().copied()),
    );
    let extension = guess_format(cover.bytes)
        .ok()
        .and_then(|format| format.extensions_str().first().copied())
        .unwrap_or("img");
    format!("{hash:016x}.{extension}")
}

/// Removes all but the newest [`MAX_FILES`] files in `dir`. What another
/// instance has just written, or is writing, is among the newest.
fn remove_oldest(dir: &Path) -> io::Result<()> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // Another instance may have removed it in the meantime.
        if let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) {
            files.push((modified, entry.path()));
        }
    }
    files.sort_by_key(|(modified, _)| Reverse(*modified));
    for (_, path) in files.into_iter().skip(MAX_FILES) {
        match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use blackbird_test_support::TestDir;

    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn cover_file(dir: &TestDir) -> CoverFile {
        CoverFile::with_pool(dir.join("covers"), ThreadPool::inline())
    }

    fn cover<'a>(server: &'a str, id: &'a CoverArtId, bytes: &'a Arc<[u8]>) -> Cover<'a> {
        Cover { server, id, bytes }
    }

    #[test]
    fn the_file_holds_the_cover() {
        let dir = TestDir::new();
        let mut file = cover_file(&dir);
        let (id, bytes) = (CoverArtId("a".into()), Arc::from(PNG));
        let path = file.path(cover("server", &id, &bytes)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), PNG);
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(file.path(cover("server", &id, &bytes)), Some(path));
    }

    #[test]
    fn different_images_have_different_paths() {
        let dir = TestDir::new();
        let mut file = cover_file(&dir);
        let (a, b) = (CoverArtId("a".into()), CoverArtId("b".into()));
        let (bytes, replaced) = (Arc::from(PNG), Arc::from(&b"other"[..]));
        let paths = [
            file.path(cover("server", &a, &bytes)),
            file.path(cover("server", &b, &bytes)),
            file.path(cover("another", &a, &bytes)),
            file.path(cover("server", &a, &replaced)),
        ];
        for (i, path) in paths.iter().enumerate() {
            assert!(path.is_some());
            assert!(!paths[..i].contains(path));
        }
    }

    #[test]
    fn only_the_newest_files_are_kept() {
        let dir = TestDir::new();
        let mut file = cover_file(&dir);
        let bytes = Arc::from(PNG);
        let paths: Vec<_> = (0..MAX_FILES + 3)
            .map(|i| {
                let id = CoverArtId(i.to_string().into());
                file.path(cover("server", &id, &bytes)).unwrap()
            })
            .collect();
        assert!(paths.last().unwrap().exists());
        assert_eq!(fs::read_dir(dir.join("covers")).unwrap().count(), MAX_FILES);
    }

    #[test]
    fn a_cover_that_cant_be_written_has_no_path() {
        let dir = TestDir::new();
        fs::write(dir.join("covers"), "a file in the way").unwrap();
        let (id, bytes) = (CoverArtId("a".into()), Arc::from(PNG));
        assert_eq!(cover_file(&dir).path(cover("server", &id, &bytes)), None);
    }
}
