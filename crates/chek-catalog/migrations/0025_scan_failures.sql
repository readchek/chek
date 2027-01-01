-- Files and source items the last scan of a library couldn't read, with the
-- reason, so an admin can see what was left out without reading the log.
-- A scan replaces its library's rows when it finishes.
CREATE TABLE scan_failure (
    library_id INTEGER NOT NULL REFERENCES library(id) ON DELETE CASCADE,
    -- A file's path relative to the library folder, or a source item's name.
    path TEXT NOT NULL,
    reason TEXT NOT NULL,
    PRIMARY KEY (library_id, path)
) WITHOUT ROWID;
