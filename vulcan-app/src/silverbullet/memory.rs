//! An in-memory space with the server's revision and precondition
//! semantics, for route tests and dry experiments.

use super::{
    check_server_version, content_revision, SpaceApi, SpaceError, SpaceFile, SpaceFileMeta,
    WriteCondition,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

/// A space held in memory. Writes and deletes check preconditions exactly
/// as `/.fs` does, and every change advances a logical clock that stands in
/// for `lastModified`.
#[derive(Debug)]
pub struct MemorySpace {
    version: String,
    files: Mutex<BTreeMap<String, MemoryFile>>,
    clock: AtomicI64,
}

#[derive(Debug, Clone)]
struct MemoryFile {
    bytes: Vec<u8>,
    content_type: String,
    created: i64,
    last_modified: i64,
}

impl Default for MemorySpace {
    fn default() -> Self {
        Self::with_version(super::PINNED_VERSION)
    }
}

impl MemorySpace {
    /// An empty space reporting `version` from `/.ping`.
    #[must_use]
    pub fn with_version(version: &str) -> Self {
        Self {
            version: version.to_string(),
            files: Mutex::new(BTreeMap::new()),
            clock: AtomicI64::new(1_000),
        }
    }

    /// Writes a file without preconditions, as another SilverBullet user
    /// would.
    pub fn put(&self, path: &str, bytes: impl Into<Vec<u8>>) {
        let now = self.tick();
        let mut files = self.files.lock().expect("memory space lock");
        let created = files.get(path).map_or(now, |file| file.created);
        files.insert(
            path.to_string(),
            MemoryFile {
                bytes: bytes.into(),
                content_type: content_type_for(path),
                created,
                last_modified: now,
            },
        );
    }

    /// Removes a file without preconditions.
    pub fn remove(&self, path: &str) {
        self.files.lock().expect("memory space lock").remove(path);
    }

    /// A file's bytes, if it exists.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.files
            .lock()
            .expect("memory space lock")
            .get(path)
            .map(|file| file.bytes.clone())
    }

    /// Every path in the space, sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        self.files
            .lock()
            .expect("memory space lock")
            .keys()
            .cloned()
            .collect()
    }

    fn tick(&self) -> i64 {
        self.clock.fetch_add(1, Ordering::SeqCst) + 1
    }
}

fn content_type_for(path: &str) -> String {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("md") => "text/markdown",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
    .to_string()
}

impl SpaceApi for MemorySpace {
    fn server_version(&self) -> Result<String, SpaceError> {
        check_server_version(&self.version)?;
        Ok(self.version.clone())
    }

    fn list(&self) -> Result<Vec<SpaceFileMeta>, SpaceError> {
        Ok(self
            .files
            .lock()
            .expect("memory space lock")
            .iter()
            .map(|(name, file)| SpaceFileMeta {
                name: name.clone(),
                created: file.created,
                last_modified: file.last_modified,
                content_type: file.content_type.clone(),
                size: file.bytes.len() as u64,
                perm: "rw".to_string(),
            })
            .collect())
    }

    fn read(&self, path: &str) -> Result<SpaceFile, SpaceError> {
        let files = self.files.lock().expect("memory space lock");
        let file = files.get(path).ok_or(SpaceError::NotFound)?;
        Ok(SpaceFile {
            bytes: file.bytes.clone(),
            revision: content_revision(&file.bytes),
            content_type: file.content_type.clone(),
            last_modified: file.last_modified,
        })
    }

    fn write(
        &self,
        path: &str,
        bytes: &[u8],
        condition: &WriteCondition,
    ) -> Result<String, SpaceError> {
        {
            let files = self.files.lock().expect("memory space lock");
            let current = files.get(path).map(|file| content_revision(&file.bytes));
            let holds = match (condition, &current) {
                (WriteCondition::Create, current) => current.is_none(),
                (WriteCondition::Matches(expected), Some(revision)) => expected == revision,
                (WriteCondition::Matches(_), None) => false,
            };
            if !holds {
                return Err(SpaceError::PreconditionFailed { current });
            }
        }
        self.put(path, bytes.to_vec());
        Ok(content_revision(bytes))
    }

    fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError> {
        let mut files = self.files.lock().expect("memory space lock");
        let current = files.get(path).map(|file| content_revision(&file.bytes));
        if current.as_deref() != Some(revision) {
            return Err(SpaceError::PreconditionFailed { current });
        }
        files.remove(path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preconditions_behave_like_the_server() {
        let space = MemorySpace::default();
        let first = space
            .write("a.md", b"one", &WriteCondition::Create)
            .expect("create");
        assert!(matches!(
            space.write("a.md", b"again", &WriteCondition::Create),
            Err(SpaceError::PreconditionFailed { current: Some(ref current) }) if *current == first
        ));
        let second = space
            .write("a.md", b"two", &WriteCondition::Matches(first.clone()))
            .expect("update");
        assert!(matches!(
            space.write("a.md", b"three", &WriteCondition::Matches(first.clone())),
            Err(SpaceError::PreconditionFailed { .. })
        ));
        assert!(matches!(
            space.delete("a.md", &first),
            Err(SpaceError::PreconditionFailed { .. })
        ));
        space.delete("a.md", &second).expect("delete");
        assert!(matches!(space.read("a.md"), Err(SpaceError::NotFound)));
        assert!(matches!(
            space.write("b.md", b"x", &WriteCondition::Matches(second)),
            Err(SpaceError::PreconditionFailed { current: None })
        ));
    }

    #[test]
    fn listings_advance_last_modified_and_versions_are_gated() {
        let space = MemorySpace::default();
        space.put("a.md", "one");
        let before = space.list().unwrap()[0].last_modified;
        space.put("a.md", "two");
        let after = space.list().unwrap()[0].clone();
        assert!(after.last_modified > before);
        assert_eq!(after.size, 3);
        assert_eq!(after.content_type, "text/markdown");
        assert!(matches!(
            MemorySpace::with_version("4.0.0").server_version(),
            Err(SpaceError::Incompatible { .. })
        ));
    }
}
