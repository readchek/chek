//! Reading progress: where each user is in each publication.

use rusqlite::{OptionalExtension, params};

use crate::{Catalog, PublicationSummary, Result, Role, User, summary_from_row};

/// A user's saved position in one publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// A Readium Locator as JSON. `None` when nothing has been saved.
    pub locator: Option<String>,
    /// How many times this position was saved; 0 when nothing has been saved.
    pub revision: i64,
    /// The device name of the session that saved it.
    pub device: Option<String>,
    pub updated_at: Option<String>,
}

impl Progress {
    const NONE: Progress = Progress {
        locator: None,
        revision: 0,
        device: None,
        updated_at: None,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressSave {
    Saved(Progress),
    /// Another save landed since the revision the caller expected; this is
    /// the position it saved.
    Conflict(Progress),
}

impl Catalog {
    pub fn progress(&self, user_id: i64, publication_id: i64) -> Result<Progress> {
        progress(&self.conn(), user_id, publication_id)
    }

    /// Saves a position if the stored revision is still `expected_revision`,
    /// so a device that missed another device's save can't overwrite it.
    ///
    /// A save that names the place already stored keeps the revision and
    /// the device that saved it, and is answered with it whatever revision
    /// it expected. So a device whose answer was lost can send the save
    /// again, and opening a book without reading on disturbs no one.
    pub fn save_progress(
        &self,
        user_id: i64,
        publication_id: i64,
        expected_revision: i64,
        locator: &str,
        device: Option<&str>,
    ) -> Result<ProgressSave> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let current = progress(&tx, user_id, publication_id)?;
        // Callers store the locator as the server writes it out, so the same
        // place is the same text.
        if current.locator.as_deref() == Some(locator) {
            // Nothing moved, so the revision stays and no other device is
            // made to catch up. Opening a book and saving where it already
            // was still counts as reading it, for Continue reading's order.
            if current.revision == expected_revision {
                tx.execute(
                    "UPDATE progress SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                     WHERE user_id = ?1 AND publication_id = ?2",
                    params![user_id, publication_id],
                )?;
                let touched = progress(&tx, user_id, publication_id)?;
                tx.commit()?;
                return Ok(ProgressSave::Saved(touched));
            }
            return Ok(ProgressSave::Saved(current));
        }
        if current.revision != expected_revision {
            return Ok(ProgressSave::Conflict(current));
        }
        tx.execute(
            "INSERT INTO progress (user_id, publication_id, locator, revision, device, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
             ON CONFLICT (user_id, publication_id) DO UPDATE SET
                 locator = excluded.locator,
                 revision = excluded.revision,
                 device = excluded.device,
                 updated_at = excluded.updated_at",
            params![
                user_id,
                publication_id,
                locator,
                expected_revision + 1,
                device
            ],
        )?;
        let saved = progress(&tx, user_id, publication_id)?;
        tx.commit()?;
        Ok(ProgressSave::Saved(saved))
    }

    /// Publications `user` has started and not finished, most recently read
    /// first, starting after the publication id `after`. A position at the
    /// very end of a publication counts as finished; one without a total
    /// progression counts as started. Publications that are unavailable or
    /// in libraries the user can no longer read are left out.
    pub fn continue_reading(
        &self,
        user: &User,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Vec<(PublicationSummary, Progress)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT p.id, s.id, s.title, p.title, p.number_label, p.format, p.page_count, p.available, p.cover IS NOT NULL,
                    g.locator, g.revision, g.device, g.updated_at
             FROM progress g
             JOIN publication p ON p.id = g.publication_id
             JOIN series s ON s.id = p.series_id
             WHERE g.user_id = ?1
               AND p.available
               AND coalesce(json_extract(g.locator, '$.locations.totalProgression'), 0) < 1
               AND (?2 OR s.library_id IN (SELECT library_id FROM library_grant WHERE user_id = ?1))
               AND (?3 IS NULL OR (g.updated_at, g.publication_id) < (
                   SELECT updated_at, publication_id FROM progress WHERE user_id = ?1 AND publication_id = ?3))
             ORDER BY g.updated_at DESC, g.publication_id DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![user.id, user.role == Role::Admin, after, limit],
            |row| {
                Ok((
                    summary_from_row(row)?,
                    Progress {
                        locator: row.get(9)?,
                        revision: row.get(10)?,
                        device: row.get(11)?,
                        updated_at: row.get(12)?,
                    },
                ))
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn progress(conn: &rusqlite::Connection, user_id: i64, publication_id: i64) -> Result<Progress> {
    let found = conn
        .query_row(
            "SELECT locator, revision, device, updated_at FROM progress
             WHERE user_id = ?1 AND publication_id = ?2",
            params![user_id, publication_id],
            |row| {
                Ok(Progress {
                    locator: row.get(0)?,
                    revision: row.get(1)?,
                    device: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(found.unwrap_or(Progress::NONE))
}
