-- A retry may reuse a settled first effect after the input generation changed.
-- Keep the original dispatch roots and the identity of the first step private.
CREATE TABLE native_release_effect_basis (
    effect_id TEXT PRIMARY KEY NOT NULL REFERENCES side_effects(id),
    original_inputs_json TEXT NOT NULL CHECK(json_valid(original_inputs_json) AND json_type(original_inputs_json)='array'),
    first_effect_id TEXT REFERENCES side_effects(id)
) WITHOUT ROWID;

CREATE INDEX native_release_partners_by_first ON native_release_effect_basis(first_effect_id)
WHERE first_effect_id IS NOT NULL;
-- Older Connect intents identify the archive by its terminal checksum.
CREATE INDEX native_release_legacy_archive_target ON side_effects(run_id,substr(target_key,-64))
WHERE effect_kind='connect_upload';
CREATE INDEX native_release_legacy_git_target ON side_effects(run_id,target_key)
WHERE effect_kind='git_push';

CREATE TRIGGER native_release_effect_basis_immutable BEFORE UPDATE ON native_release_effect_basis
BEGIN SELECT RAISE(ABORT,'immutable native release dispatch'); END;
CREATE TRIGGER native_release_effect_basis_retain BEFORE DELETE ON native_release_effect_basis
BEGIN SELECT RAISE(ABORT,'immutable native release dispatch'); END;
