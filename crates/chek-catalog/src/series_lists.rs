//! A library's series in an order other than their titles', and the letters
//! their titles start with.

use std::fmt;
use std::str::FromStr;

use rusqlite::params;

use crate::{Catalog, Result, SERIES_SELECT, SeriesSummary, series_from_row};

/// What puts a series first in [`Catalog::recent_series`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecentBy {
    /// Its newest available publication, by id, as in
    /// [`Catalog::recently_added`].
    Added,
    /// When the user last read any of its publications.
    Read,
}

/// Where a page of [`Catalog::recent_series`] ended: what placed the last
/// series there, and its id. Written as `<place>_<id>`.
///
/// The place is the one the page was made with, so a book added to that
/// series or read in it before the next page is asked for doesn't move where
/// the next page starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentSeriesCursor {
    /// A publication id or a time. Empty for a series with neither.
    place: String,
    series_id: i64,
}

impl fmt::Display for RecentSeriesCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}_{}", self.place, self.series_id)
    }
}

/// The text isn't a [`RecentSeriesCursor`].
#[derive(Debug)]
pub struct InvalidRecentSeriesCursor;

impl FromStr for RecentSeriesCursor {
    type Err = InvalidRecentSeriesCursor;

    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        let (place, id) = text.split_once('_').ok_or(InvalidRecentSeriesCursor)?;
        Ok(Self {
            place: place.to_owned(),
            series_id: id.parse().map_err(|_| InvalidRecentSeriesCursor)?,
        })
    }
}

impl Catalog {
    /// Lists a library's series newest first, by what `by` names, with the
    /// cursor for what follows each. Series with nothing to go by, such as
    /// ones `user_id` never opened, come last by title, so every series is
    /// listed whatever the order.
    pub fn recent_series(
        &self,
        library_id: i64,
        user_id: i64,
        by: RecentBy,
        after: Option<&RecentSeriesCursor>,
        limit: u32,
    ) -> Result<Vec<(SeriesSummary, RecentSeriesCursor)>> {
        let (placed, unplaced) = match by {
            // Walks publications from the newest and stops once the page is
            // full. CROSS JOIN keeps SQLite from starting at the series,
            // which would read the whole library.
            RecentBy::Added => (
                "SELECT s.id, p.id AS place
                 FROM publication p CROSS JOIN series s ON s.id = p.series_id
                 WHERE s.library_id = ?1 AND p.available
                   AND (?3 IS NULL OR p.id < CAST(?3 AS INTEGER))
                   AND NOT EXISTS (SELECT 1 FROM publication n
                                   WHERE n.series_id = s.id AND n.id > p.id AND n.available)
                 ORDER BY p.id DESC LIMIT ?5",
                "NOT EXISTS (SELECT 1 FROM publication p WHERE p.series_id = s.id AND p.available)",
            ),
            // In the second part CROSS JOIN looks up each of a series'
            // publications, not everything the user has read.
            RecentBy::Read => (
                "SELECT s.id, max(g.updated_at) AS place
                 FROM progress g
                 JOIN publication p ON p.id = g.publication_id
                 JOIN series s ON s.id = p.series_id
                 WHERE g.user_id = ?2 AND g.locator <> 'null' AND s.library_id = ?1
                 GROUP BY s.id
                 HAVING ?3 IS NULL OR (place, s.id) < (?3, ?4)
                 ORDER BY place DESC, s.id DESC LIMIT ?5",
                "NOT EXISTS (SELECT 1 FROM publication p
                             CROSS JOIN progress g ON g.publication_id = p.id
                             WHERE p.series_id = s.id AND g.user_id = ?2 AND g.locator <> 'null')",
            ),
        };
        let page = |rows: &str, order: &str, after: Option<&RecentSeriesCursor>, limit: u32| {
            // The page is picked before its rows are read, so counting books
            // and finding covers is done for the series on it and no others.
            let select =
                SERIES_SELECT.replace("FROM series s", ", CAST(page.place AS TEXT) FROM series s");
            self.rows::<_, Vec<_>>(
                &format!(
                    "WITH page AS MATERIALIZED ({rows})
                     {select} JOIN page ON page.id = s.id ORDER BY {order}"
                ),
                params![
                    library_id,
                    user_id,
                    after.map(|cursor| &cursor.place),
                    after.map(|cursor| cursor.series_id),
                    limit,
                ],
                |row| {
                    let series = series_from_row(row)?;
                    let cursor = RecentSeriesCursor {
                        place: row.get(6)?,
                        series_id: series.id,
                    };
                    Ok((series, cursor))
                },
            )
        };

        let after_unplaced = after.filter(|cursor| cursor.place.is_empty());
        let mut items = if after_unplaced.is_some() {
            Vec::new()
        } else {
            page(placed, "page.place DESC, s.id DESC", after, limit)?
        };
        let left = limit - items.len() as u32;
        if left > 0 {
            // As in `series_list`, left out rather than switched off, so that
            // SQLite can seek the index with it.
            let cursor = if after_unplaced.is_some() {
                "AND (s.sort_title, s.id) > (
                     SELECT sort_title, id FROM series WHERE id = ?4 AND library_id = ?1)"
            } else {
                ""
            };
            let rows = format!(
                "SELECT s.id, '' AS place FROM series s
                 WHERE s.library_id = ?1 AND {unplaced} {cursor}
                 ORDER BY s.sort_title, s.id LIMIT ?5"
            );
            items.extend(page(&rows, "s.sort_title, s.id", after_unplaced, left)?);
        }
        Ok(items)
    }

    /// The letters a library's series titles start with, in the order
    /// [`Catalog::series_list`] has them. `#` stands for everything that
    /// sorts before A, such as numbers.
    pub fn series_letters(&self, library_id: i64) -> Result<Vec<String>> {
        let firsts: Vec<String> = self.rows(
            "SELECT DISTINCT substr(sort_title, 1, 1) FROM series
             WHERE library_id = ?1 ORDER BY 1",
            [library_id],
            |row| row.get(0),
        )?;
        let mut letters: Vec<String> = Vec::new();
        for first in firsts {
            let letter = match first.chars().next() {
                Some(first) if first >= 'a' => {
                    if !first.is_alphabetic() {
                        continue;
                    }
                    // Only when it comes back to the same letter: ß, for one, doesn't.
                    let upper = first.to_uppercase().to_string();
                    if upper.to_lowercase() == first.to_string() {
                        upper
                    } else {
                        first.to_string()
                    }
                }
                _ => "#".to_owned(),
            };
            if letters.last() != Some(&letter) {
                letters.push(letter);
            }
        }
        Ok(letters)
    }
}
