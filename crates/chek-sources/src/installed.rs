//! Installed extensions: component files in the data folder, named by their
//! digest so users who install the same version share one file, and the
//! compiled sources kept in memory once loaded.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::repository::{IndexEntry, sha256_hex};
use crate::{Capability, Error, Host, Options, Source, format_name, order_name};

pub struct Extensions {
    host: Host,
    dir: PathBuf,
    loaded: Mutex<HashMap<String, Arc<Slot>>>,
    /// Digests whose file was found damaged and not stored again yet.
    damaged: Mutex<HashSet<String>>,
}

/// One user's source, filled by whichever request asks for it first.
type Slot = Mutex<Option<Arc<Source>>>;

impl Extensions {
    /// Keeps component files in `dir`, along with `state.db`, which holds
    /// extensions' caches and cookies, and fetched images in `images`.
    pub fn new(dir: PathBuf, options: &Options) -> Result<Self, Error> {
        Ok(Self {
            host: Host::new(&dir, options)?,
            dir,
            loaded: Mutex::default(),
            damaged: Mutex::default(),
        })
    }

    /// Checks a downloaded component against the index entry it was listed
    /// under and stores it. The manifest inside must name the same id,
    /// version and sites, so a repository can't show users one set of sites
    /// and ship another.
    pub fn install(&self, bytes: &[u8], entry: &IndexEntry) -> Result<Arc<Source>, Error> {
        let digest = sha256_hex(bytes);
        let source = self.host.load(bytes)?;
        let manifest = source.manifest();
        let mut declared = manifest.sites.clone();
        let mut listed = entry.sites.clone();
        declared.sort();
        listed.sort();
        // Users see the index's capabilities before installing, so the
        // component can't need more than it lists.
        let mut capabilities: Vec<&str> = manifest
            .capabilities
            .iter()
            .map(|c| match c {
                Capability::Browser => "browser",
                Capability::BrowserSession => "browser-session",
                Capability::ImageTransform => "image-transform",
            })
            .collect();
        let mut listed_capabilities: Vec<&str> =
            entry.capabilities.iter().map(String::as_str).collect();
        for list in [&mut capabilities, &mut listed_capabilities] {
            list.sort();
            list.dedup();
        }
        if capabilities != listed_capabilities {
            return Err(Error::Mismatch(format!(
                "the index lists the capabilities {:?}, but the component needs {capabilities:?}",
                entry.capabilities
            )));
        }
        // Users pick sources by what they read, so the index's formats must
        // be the component's too. An index that lists none means images,
        // as every source read before formats existed.
        let formats: Vec<&str> = source.formats().iter().map(|f| format_name(*f)).collect();
        let mut listed_formats: Vec<&str> = entry.formats.iter().map(String::as_str).collect();
        if listed_formats.is_empty() {
            listed_formats.push("images");
        }
        listed_formats.sort();
        listed_formats.dedup();
        if formats != listed_formats {
            return Err(Error::Mismatch(format!(
                "the index lists the formats {listed_formats:?}, but the component reads {formats:?}"
            )));
        }
        // Comments are shown only where the index says, so it must say
        // what the component answers, in the same order.
        let comments: Option<Vec<&str>> = source
            .comment_orders()
            .map(|orders| orders.iter().map(|o| order_name(*o)).collect());
        let listed_comments: Option<Vec<&str>> = entry
            .comments
            .as_ref()
            .map(|orders| orders.iter().map(String::as_str).collect());
        if comments != listed_comments {
            return Err(Error::Mismatch(format!(
                "the index lists the comment orders {listed_comments:?}, but the component gives {comments:?}"
            )));
        }
        if manifest.id != entry.id || manifest.version != entry.version || declared != listed {
            return Err(Error::Mismatch(format!(
                "the index lists {} {} for {:?}, but the component is {} {} for {:?}",
                entry.id, entry.version, entry.sites, manifest.id, manifest.version, manifest.sites
            )));
        }
        std::fs::create_dir_all(&self.dir).map_err(storage)?;
        if !self.is_whole(&digest) {
            self.store(&digest, bytes)?;
        }
        let source = Arc::new(source);
        Ok(source)
    }

    /// The installed component with this digest, compiled the first time
    /// it's asked for. Fails with [`Error::Missing`] when its file is gone
    /// or damaged; installing the same component again puts it back.
    pub fn source(&self, digest: &str, user_id: i64) -> Result<Arc<Source>, Error> {
        if !is_digest(digest) {
            return Err(Error::Storage(format!("`{digest}` isn't a digest")));
        }
        let key = format!("{digest}:{user_id}");
        // Two simultaneous requests must not create separate browser
        // sessions for the same owner, so they share a slot. Loading holds
        // only that slot, leaving other users and extensions unblocked.
        let slot = Arc::clone(self.cache().entry(key).or_default());
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(source) = slot.as_ref() {
            return Ok(Arc::clone(source));
        }
        let path = self.path(digest);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(Error::Missing),
            Err(e) => return Err(storage(e)),
        };
        if sha256_hex(&bytes) != digest {
            return Err(Error::Missing);
        }
        // Someone may have put a damaged file back by hand.
        self.damaged().remove(digest);
        let source = Arc::new(self.host.load_for_user(&bytes, Some(user_id))?);
        *slot = Some(Arc::clone(&source));
        Ok(source)
    }

    /// Whether the data folder has a file for this component that isn't known
    /// to be damaged. Cheap enough for every listing; see [`Self::is_whole`].
    pub fn is_stored(&self, digest: &str) -> bool {
        is_digest(digest) && !self.damaged().contains(digest) && self.path(digest).is_file()
    }

    /// Whether the data folder has this component's file with every byte as
    /// it was installed. Reads the whole file.
    pub fn is_whole(&self, digest: &str) -> bool {
        if !is_digest(digest) {
            return false;
        }
        // Held while reading, so a good copy stored meanwhile isn't marked.
        let mut damaged = self.damaged();
        let Ok(bytes) = std::fs::read(self.path(digest)) else {
            return false;
        };
        let whole = sha256_hex(&bytes) == digest;
        if whole {
            damaged.remove(digest);
        } else {
            damaged.insert(digest.to_owned());
        }
        whole
    }

    fn store(&self, digest: &str, bytes: &[u8]) -> Result<(), Error> {
        // Written aside and renamed, so a crash never leaves half a file
        // under the name later loads read. Two installs of the same
        // component write apart, so neither renames the other's half.
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let write = WRITES.fetch_add(1, Ordering::Relaxed);
        let partial = self.dir.join(format!("{digest}.{write}.partial"));
        let stored = std::fs::write(&partial, bytes).and_then(|()| {
            let mut damaged = self.damaged();
            std::fs::rename(&partial, self.path(digest))?;
            damaged.remove(digest);
            Ok(())
        });
        stored.map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            storage(e)
        })
    }

    /// Deletes a component no install uses any more.
    pub fn remove(&self, digest: &str) -> Result<(), Error> {
        self.cache()
            .retain(|key, _| !key.starts_with(&format!("{digest}:")));
        self.host.forget(digest);
        if !is_digest(digest) {
            return Ok(());
        }
        match std::fs::remove_file(self.path(digest)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(storage(e)),
        }
    }

    fn path(&self, digest: &str) -> PathBuf {
        self.dir.join(format!("{digest}.wasm"))
    }

    fn damaged(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.damaged.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Slot>>> {
        // The map is only ever inserted into or removed from whole, so a
        // panic elsewhere can't leave it inconsistent.
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn is_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn storage(error: std::io::Error) -> Error {
    Error::Storage(error.to_string())
}
