-- An epoch retry can replace a private reservation before the first GC tick.
-- Retain the old physical identity and its scope-qualified deletion inputs.
ALTER TABLE review_storage_cleanup ADD COLUMN displaced_manifest_json TEXT;
ALTER TABLE review_storage_cleanup ADD COLUMN local_successor_id TEXT;
