-- Lists read their rows in order from these indexes instead of sorting the
-- whole library, series or reading history for every page.

-- A library's series by title.
CREATE INDEX series_order ON series (library_id, sort_title, id);

-- A series' publications in reading order. The expressions are the ones in
-- the catalog's ORDER_KEY; SQLite only uses the index when they match.
CREATE INDEX publication_order
    ON publication (series_id, (sort_number IS NULL), coalesce(sort_number, 0), sort_title, id);

-- What a user read most recently, for Continue Reading.
CREATE INDEX progress_recent ON progress (user_id, updated_at DESC, publication_id DESC);
