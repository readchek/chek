-- Which session saved each position, as its token's hash, so a device that
-- never got the answer to its own save isn't told that another device
-- saved. Positions saved before this have none, and conflict as they always
-- did.

ALTER TABLE progress ADD COLUMN session TEXT;
