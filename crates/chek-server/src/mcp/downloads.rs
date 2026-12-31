//! Files a tool made, such as a chapter's PDF, kept for an hour under a
//! random link. MCP clients can't take large files in a tool result, and
//! the assistant or the person fetches the link instead.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Bytes;

const TTL: Duration = Duration::from_secs(60 * 60);
/// Kept in memory, so the oldest go first past this total.
const MAX_TOTAL_BYTES: usize = 1 << 30;

#[derive(Clone)]
pub struct File {
    pub name: String,
    pub media_type: String,
    pub bytes: Bytes,
}

#[derive(Default)]
pub struct Downloads {
    files: Mutex<HashMap<String, (Instant, File)>>,
}

impl Downloads {
    /// Keeps `file` and returns its key.
    pub fn insert(&self, file: File) -> String {
        let now = Instant::now();
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.retain(|_, (created, _)| now.duration_since(*created) < TTL);
        let mut total: usize =
            files.values().map(|(_, f)| f.bytes.len()).sum::<usize>() + file.bytes.len();
        while total > MAX_TOTAL_BYTES {
            let Some(oldest) = files
                .iter()
                .min_by_key(|(_, (created, _))| *created)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some((_, removed)) = files.remove(&oldest) {
                total -= removed.bytes.len();
            }
        }
        let key = crate::auth::random_token();
        files.insert(key.clone(), (now, file));
        key
    }

    pub fn get(&self, key: &str) -> Option<File> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files
            .get(key)
            .filter(|(created, _)| created.elapsed() < TTL)
            .map(|(_, file)| file.clone())
    }
}
