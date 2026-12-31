-- The official repository's sources moved to their own catalog at
-- extensions.chek.page, and the one at chek.page has listed nothing since.
-- A server that still lists the old address, with nothing in its place,
-- lists the public catalog instead, so a new server offers sites to add
-- from its first start. The index is cleared so the server reads the new
-- address when it next starts. A server whose admin removed the old
-- repository, or already added the new one, is left as it is.
UPDATE extension_repository
SET url = 'https://extensions.chek.page/index.json',
    name = 'Chek Extensions',
    "index" = NULL,
    fetched_at = NULL,
    fetch_error = NULL
WHERE url = 'https://chek.page/extensions/index.json'
  AND owner_id IS NULL
  AND NOT EXISTS (
      SELECT 1 FROM extension_repository
      WHERE url = 'https://extensions.chek.page/index.json' AND owner_id IS NULL
  );
