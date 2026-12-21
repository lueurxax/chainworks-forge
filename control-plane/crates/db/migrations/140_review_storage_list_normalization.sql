-- A NULL hash identifies an untouched historical row, including a malformed
-- empty body. Only a verified normalized row has both a hash and an empty slot.
ALTER TABLE review_storage_accepted_items RENAME COLUMN item_json TO legacy_item_json;
ALTER TABLE review_storage_accepted_items ADD COLUMN revision_sha256 TEXT;
ALTER TABLE review_storage_accepted_items ADD COLUMN normalization_error TEXT;
CREATE TABLE review_storage_list_normalization_cursor (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    key_json TEXT NOT NULL,
    complete INTEGER NOT NULL CHECK (complete IN (0,1))
);
INSERT INTO review_storage_list_normalization_cursor VALUES (1,'["","","","",0]',0);
