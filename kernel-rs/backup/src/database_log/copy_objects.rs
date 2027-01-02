use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Encrypted history objects kept from the previous copy. Only a copy reads
/// them. Live recovery always reads S3.
///
/// History objects never change under their key, and the repository
/// authenticates each envelope against that key on every read. A damaged file
/// costs one download.
#[derive(Debug)]
pub struct CopyObjects {
    root: PathBuf,
    endpoint: String,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    objects: HashMap<String, Kept>,
    budget: u64,
}

#[derive(Debug)]
struct Kept {
    etag: String,
    used: bool,
}

fn file_name(name: &str, etag: &str) -> String {
    format!("{name}-{}", hex::encode(etag))
}

impl CopyObjects {
    /// Uses at most half of the `available` bytes for new objects. Discards the
    /// kept objects if they take more than that, or if `refresh` asks to read
    /// the history from S3 again.
    pub fn open(root: &Path, endpoint: &str, available: u64, refresh: bool) -> Result<Self> {
        let budget = available / 2;
        let mut objects = HashMap::new();
        if root.is_dir() {
            let mut retained = 0u64;
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                retained = retained.saturating_add(entry.metadata()?.len());
                let file = entry.file_name();
                if let Some((name, etag)) = file.to_str().and_then(|file| file.split_once('-'))
                    && let Some(etag) = hex::decode(etag).ok().and_then(|etag| String::from_utf8(etag).ok())
                {
                    objects.insert(name.to_owned(), Kept { etag, used: false });
                }
            }
            if refresh || budget < retained {
                fs::remove_dir_all(root)?;
                objects.clear();
            }
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(root).with_context(|| format!("Could not create {}", root.display()))?;
        Ok(Self { root: root.to_owned(), endpoint: endpoint.to_owned(), state: Mutex::new(State { objects, budget }) })
    }

    pub(super) fn name(&self, bucket: &str, scope: &str, key: &str) -> String {
        hex::encode(Sha256::digest(format!("{}/{bucket}/{scope}/{key}", self.endpoint)))
    }

    pub(super) fn read(&self, name: &str) -> Option<(String, Vec<u8>)> {
        let etag = self.state().objects.get(name)?.etag.clone();
        let bytes = fs::read(self.root.join(file_name(name, &etag))).ok()?;
        self.state().objects.get_mut(name)?.used = true;
        Some((etag, bytes))
    }

    pub(super) fn keep(&self, name: &str, etag: &str, ciphertext: &[u8]) -> Result<()> {
        {
            let mut state = self.state();
            state.budget =
                state.budget.checked_sub(ciphertext.len() as u64).context("The volume has too little free space.")?;
        }
        let partial = self.root.join(format!(".{}", Uuid::new_v4()));
        let path = self.root.join(file_name(name, etag));
        if let Err(error) = fs::write(&partial, ciphertext).and_then(|()| fs::rename(&partial, path)) {
            let _ = fs::remove_file(&partial);
            return Err(error.into());
        }
        self.state().objects.insert(name.to_owned(), Kept { etag: etag.to_owned(), used: true });
        Ok(())
    }

    /// Shares a kept object with the staged copy, so its bytes are on disk once.
    pub(super) fn link(&self, name: &str, target: &Path) -> io::Result<()> {
        let etag = self.state().objects.get(name).map(|kept| kept.etag.clone()).ok_or(io::ErrorKind::NotFound)?;
        fs::hard_link(self.root.join(file_name(name, &etag)), target)
    }

    /// Deletes every object that the finished copy did not read.
    pub fn retain_used(&self) -> Result<()> {
        let used: HashSet<_> = self
            .state()
            .objects
            .iter()
            .filter(|(_, kept)| kept.used)
            .map(|(name, kept)| file_name(name, &kept.etag))
            .collect();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_name().to_str().is_some_and(|file| used.contains(file)) {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_the_last_copy_read_and_yields_to_a_full_disk() {
        let root = std::env::temp_dir().join(format!("copy-objects-{}", Uuid::new_v4()));
        let open = |available, refresh| CopyObjects::open(&root, "http://s3", available, refresh).unwrap();
        let first = open(u64::MAX, false);
        first.keep("a", "\"one\"", b"first").unwrap();
        first.keep("b", "\"two\"", b"second").unwrap();

        let second = open(u64::MAX, false);
        assert_eq!(second.read("a"), Some(("\"one\"".to_owned(), b"first".to_vec())));
        assert_eq!(second.read("missing"), None);
        second.retain_used().unwrap();
        assert_eq!(open(u64::MAX, false).read("b"), None);

        let staged = root.with_extension("staged");
        second.link("a", &staged).unwrap();
        second.keep("a", "\"one\"", b"again").unwrap();
        assert_eq!(fs::read(&staged).unwrap(), b"first", "replacing an object changed a staged copy");

        assert_eq!(open(9, false).read("a"), None, "kept objects crowded out the copy");
        let small = open(9, false);
        small.keep("a", "\"one\"", b"four").unwrap();
        assert!(small.keep("b", "\"two\"", b"x").is_err(), "new objects took more than half of the free space");
        assert_eq!(open(u64::MAX, true).read("a"), None);
        assert_ne!(
            small.name("b", "s", "k"),
            CopyObjects::open(&root, "http://other", 0, false).unwrap().name("b", "s", "k")
        );
        fs::remove_dir_all(root).unwrap();
        fs::remove_file(staged).unwrap();
    }
}
