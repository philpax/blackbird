use std::{ops::Deref, path::Path};

use tempfile::TempDir;

/// A fresh, empty directory for one test, so that tests neither touch the
/// user's real files nor observe each other's writes. It is removed, with
/// everything in it, when dropped.
pub struct TestDir(TempDir);

impl TestDir {
    pub fn new() -> Self {
        Self(
            tempfile::Builder::new()
                .prefix("blackbird-test-")
                .tempdir()
                .expect("failed to create a test directory"),
        )
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Default for TestDir {
    fn default() -> Self {
        Self::new()
    }
}

impl Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.path()
    }
}
