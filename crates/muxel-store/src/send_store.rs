//! The send journal lives beside the workspace, under the same lock. A
//! pending write keeps that lock through a workspace switch. The caller
//! numbers whole snapshots in the order it took them, before dispatching
//! the writes to background workers.
use super::{FileLock, workspace_doc_path, write_atomic};
use muxel_core::Uuid;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const LIMIT: usize = 32 << 20;

pub struct SendStore {
    path: PathBuf,
    _lease: Arc<FileLock>,
    /// None after workspace deletion, so a late save cannot recreate it.
    committed: Mutex<Option<u64>>,
}

impl SendStore {
    pub fn new(workspace: Uuid, lease: Arc<FileLock>) -> Option<Self> {
        let path = workspace_doc_path(workspace)?.with_file_name("sends.json");
        Some(Self::at(path, lease))
    }

    fn at(path: PathBuf, lease: Arc<FileLock>) -> Self {
        Self {
            path,
            _lease: lease,
            committed: Mutex::new(Some(0)),
        }
    }

    /// A damaged or oversized journal must never look like no keys were used.
    pub fn load(&self) -> io::Result<Option<Vec<u8>>> {
        let _guard = self.committed.lock().map_err(|_| unavailable())?;
        read_bounded(&self.path)
    }

    /// Superseded writes count as saved. Only a newer complete snapshot can
    /// supersede one, and only after the new file has reached disk.
    pub fn save(&self, revision: u64, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.committed.lock().map_err(|_| unavailable())?;
        let committed = state.as_mut().ok_or_else(unavailable)?;
        if revision == 0 || bytes.len() > LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid send snapshot",
            ));
        }
        if revision > *committed {
            write_atomic(&self.path, bytes)?;
            sync_parent(&self.path)?;
            *committed = revision;
        }
        Ok(())
    }

    /// Retire this writer before removing the workspace's journal.
    pub fn remove(&self) -> io::Result<()> {
        let mut state = self.committed.lock().map_err(|_| unavailable())?;
        *state = None;
        match std::fs::remove_file(&self.path) {
            Ok(()) => sync_parent(&self.path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn unavailable() -> io::Error {
    io::Error::other("send journal unavailable")
}

fn read_bounded(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "send journal too large",
        ));
    }
    Ok(Some(bytes))
}

fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path.parent().ok_or_else(unavailable)?)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_wait_cannot_replace_a_typing_record_or_recreate_a_deleted_journal() {
        let dir = std::env::temp_dir().join(format!("muxel-sends-{}", Uuid::new_v4()));
        let lease = Arc::new(crate::try_lock_dir(&dir).unwrap());
        let store = SendStore::at(dir.join("sends.json"), lease);
        assert_eq!(store.load().unwrap(), None);
        store.save(2, b"typing").unwrap();
        store.save(1, b"queued").unwrap();
        assert_eq!(store.load().unwrap().unwrap(), b"typing");
        store.remove().unwrap();
        assert!(store.save(3, b"queued").is_err());
        assert!(!store.path.exists());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
