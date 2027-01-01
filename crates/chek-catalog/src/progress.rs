//! Reading progress: where each user is in each publication.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use rusqlite::{OptionalExtension, params};

use crate::{Catalog, PublicationSummary, Result, Role, SUMMARY_COLUMNS, User, summary_from_row};

/// What a cleared position's locator is stored as, so that its revision keeps
/// counting: a device that missed the clearing then can't save over what
/// came after it.
const CLEARED: &str = "null";

/// Which publications a mark covers.
#[derive(Debug, Clone, Copy)]
pub enum MarkScope {
    Publication(i64),
    Series(i64),
}

/// A user's saved position in one publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// A Readium Locator as JSON. `None` when nothing has been saved, or
    /// what was saved has been cleared.
    pub locator: Option<String>,
    /// How many times this position was saved or cleared; 0 when nothing has
    /// been saved.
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

/// Where the account behind a source library is in one of its items.
#[derive(Debug, Clone)]
pub struct SourcePlace {
    /// The item's id in its source.
    pub remote_id: String,
    /// A Readium Locator as JSON.
    pub locator: String,
    /// When it was read there, as `2026-12-31T18:30:00Z`.
    pub read_at: String,
}

/// Where a page of [`Catalog::continue_reading`] ended: when the last
/// publication on it was read, and its id. Written as `<time>_<id>`.
///
/// The time is the one the page showed, so reading that publication before
/// the next page is asked for doesn't move where the next page starts.
/// Servers up to 0.6 gave only the id, which is still read. Its place is then
/// wherever the publication is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingCursor {
    read_at: Option<String>,
    publication_id: i64,
}

impl ReadingCursor {
    /// The cursor for the page after the one that ends with `publication`.
    pub fn after((publication, progress): &(PublicationSummary, Progress)) -> Self {
        Self {
            read_at: progress.updated_at.clone(),
            publication_id: publication.id,
        }
    }
}

impl fmt::Display for ReadingCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(read_at) = &self.read_at {
            write!(f, "{read_at}_")?;
        }
        write!(f, "{}", self.publication_id)
    }
}

/// The text isn't a [`ReadingCursor`].
#[derive(Debug)]
pub struct InvalidReadingCursor;

impl FromStr for ReadingCursor {
    type Err = InvalidReadingCursor;

    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        let (read_at, id) = match text.split_once('_') {
            Some((read_at, id)) => (Some(read_at), id),
            None => (None, text),
        };
        // As SQLite writes them, such as 2026-12-31T18:30:00Z.
        let is_time = |time: &str| {
            time.len() == 20
                && time
                    .bytes()
                    .zip(b"0000-00-00T00:00:00Z")
                    .all(|(byte, shape)| {
                        if *shape == b'0' {
                            byte.is_ascii_digit()
                        } else {
                            byte == *shape
                        }
                    })
        };
        if !read_at.is_none_or(is_time) {
            return Err(InvalidReadingCursor);
        }
        Ok(Self {
            read_at: read_at.map(str::to_owned),
            publication_id: id.parse().map_err(|_| InvalidReadingCursor)?,
        })
    }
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

    /// Marks publications as finished for a user, and returns the ones that
    /// weren't already. A saved position stays where it is, so only a
    /// publication never opened gets one made for it, at its end.
    pub fn mark_finished(
        &self,
        user_id: i64,
        scope: MarkScope,
        device: Option<&str>,
    ) -> Result<Vec<i64>> {
        let (column, id) = match scope {
            MarkScope::Publication(id) => ("id", id),
            MarkScope::Series(id) => ("series_id", id),
        };
        self.rows(&format!(
            r#"INSERT INTO progress (user_id, publication_id, locator, revision, device, updated_at)
             SELECT ?1, p.id,
                    json_object('href', 'end', 'type', 'text/plain', 'locations',
                        CASE WHEN p.page_count >= 1
                             THEN json_object('position', p.page_count, 'totalProgression', 1)
                             ELSE json_object('totalProgression', 1) END),
                    1, ?3, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             FROM publication p WHERE p.{column} = ?2
             ON CONFLICT (user_id, publication_id) DO UPDATE SET
                 locator = CASE progress.locator WHEN '{CLEARED}' THEN excluded.locator
                     ELSE json_patch(progress.locator, '{{"locations":{{"totalProgression":1}}}}') END,
                 revision = progress.revision + 1,
                 device = excluded.device,
                 updated_at = excluded.updated_at
             WHERE coalesce(json_extract(progress.locator, '$.locations.totalProgression'), 0) < 1
             RETURNING publication_id"#
        ), params![user_id, id, device], |row| row.get(0))
    }

    /// Clears a user's position in publications, as if they were never
    /// opened, and returns the ones that had one.
    pub fn clear_progress(
        &self,
        user_id: i64,
        scope: MarkScope,
        device: Option<&str>,
    ) -> Result<Vec<i64>> {
        let (covered, id) = match scope {
            MarkScope::Publication(id) => ("?2", id),
            MarkScope::Series(id) => ("SELECT id FROM publication WHERE series_id = ?2", id),
        };
        self.rows(
            &format!(
                "UPDATE progress SET
                 locator = '{CLEARED}',
                 revision = revision + 1,
                 device = ?3,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE user_id = ?1 AND publication_id IN ({covered}) AND locator <> '{CLEARED}'
             RETURNING publication_id"
            ),
            params![user_id, id, device],
            |row| row.get(0),
        )
    }

    /// The items of a source library whose place a user takes from the source,
    /// by remote id, with when the last place taken was read. Those are the
    /// ones the user has never opened or marked in Chek: a place saved from
    /// the source carries the source's name as its device, and anything
    /// done in Chek replaces it with another.
    pub fn following_source(
        &self,
        library_id: i64,
        user_id: i64,
        source: &str,
    ) -> Result<HashMap<String, Option<String>>> {
        self.rows(
            "SELECT c.remote_id, pr.updated_at FROM content c
             LEFT JOIN progress pr ON pr.publication_id = c.publication_id AND pr.user_id = ?2
             WHERE c.library_id = ?1 AND c.kind = 'remote' AND c.remote_id IS NOT NULL
               AND (pr.publication_id IS NULL OR pr.device = ?3)",
            params![library_id, user_id, source],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Saves the places a user's source account is at, for the items
    /// [`Self::following_source`] lists. Returns how many moved.
    pub fn take_source_places(
        &self,
        library_id: i64,
        user_id: i64,
        source: &str,
        places: &[SourcePlace],
    ) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut moved = 0;
        {
            // The conditions are checked again here, since the user may have
            // opened an item since it was listed. A source's clock that runs
            // ahead can't put a book at the front of Continue reading.
            let mut save = tx.prepare(
                "INSERT INTO progress
                     (user_id, publication_id, locator, revision, device, updated_at)
                 SELECT u.id, c.publication_id, ?4, 1, ?5,
                        min(?6, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
                 FROM content c JOIN user u ON u.id = ?2
                 WHERE c.library_id = ?1 AND c.kind = 'remote' AND c.remote_id = ?3
                 ON CONFLICT (user_id, publication_id) DO UPDATE SET
                     locator = excluded.locator,
                     revision = progress.revision + 1,
                     updated_at = excluded.updated_at
                 WHERE progress.device = excluded.device
                   AND progress.updated_at < excluded.updated_at
                   AND progress.locator <> excluded.locator",
            )?;
            for place in places {
                moved += save.execute(params![
                    library_id,
                    user_id,
                    place.remote_id,
                    place.locator,
                    source,
                    place.read_at
                ])?;
            }
        }
        tx.commit()?;
        Ok(moved)
    }

    /// The user's place in each of `publication_ids`, by publication id.
    /// Publications without a saved place are left out.
    pub fn progress_in(
        &self,
        user_id: i64,
        publication_ids: &[i64],
    ) -> Result<HashMap<i64, Progress>> {
        // A slice of numbers prints as the JSON array `json_each` reads.
        let ids = format!("{publication_ids:?}");
        self.rows(
            &format!(
                "SELECT publication_id, locator, revision, device, updated_at FROM progress
                 WHERE user_id = ?1 AND publication_id IN (SELECT value FROM json_each(?2))
                   AND locator <> '{CLEARED}'"
            ),
            params![user_id, ids],
            |row| Ok((row.get(0)?, progress_from_row(row, 1)?)),
        )
    }

    /// Publications `user` has started and not finished, most recently read
    /// first, starting after `after`. A position at the very end of a
    /// publication counts as finished; one without a total progression counts
    /// as started. Publications that are unavailable or in libraries the user
    /// can no longer read are left out.
    pub fn continue_reading(
        &self,
        user: &User,
        after: Option<&ReadingCursor>,
        limit: u32,
    ) -> Result<Vec<(PublicationSummary, Progress)>> {
        self.rows(
            &format!(
                "SELECT {SUMMARY_COLUMNS}, g.locator, g.revision, g.device, g.updated_at
                 FROM progress g
                 JOIN publication p ON p.id = g.publication_id
                 JOIN series s ON s.id = p.series_id
                 WHERE g.user_id = ?1
                   AND p.available
                   AND g.locator <> '{CLEARED}'
                   AND coalesce(json_extract(g.locator, '$.locations.totalProgression'), 0) < 1
                   AND (?2 OR s.library_id IN (SELECT library_id FROM library_grant WHERE user_id = ?1))
                   AND (?3 IS NULL OR (g.updated_at, g.publication_id) < (
                       coalesce(?5, (SELECT updated_at FROM progress WHERE user_id = ?1 AND publication_id = ?3)), ?3))
                 ORDER BY g.updated_at DESC, g.publication_id DESC
                 LIMIT ?4"
            ),
            params![
                user.id,
                user.role == Role::Admin,
                after.map(|cursor| cursor.publication_id),
                limit,
                after.and_then(|cursor| cursor.read_at.as_deref()),
            ],
            |row| Ok((summary_from_row(row)?, progress_from_row(row, 9)?)),
        )
    }
}

fn progress(conn: &rusqlite::Connection, user_id: i64, publication_id: i64) -> Result<Progress> {
    let found = conn
        .query_row(
            "SELECT locator, revision, device, updated_at FROM progress
             WHERE user_id = ?1 AND publication_id = ?2",
            params![user_id, publication_id],
            |row| progress_from_row(row, 0),
        )
        .optional()?;
    Ok(found.unwrap_or(Progress::NONE))
}

/// The progress in a row's four columns from `column`.
fn progress_from_row(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Progress> {
    Ok(Progress {
        locator: row
            .get::<_, Option<String>>(column)?
            .filter(|locator| locator != CLEARED),
        revision: row.get(column + 1)?,
        device: row.get(column + 2)?,
        updated_at: row.get(column + 3)?,
    })
}
