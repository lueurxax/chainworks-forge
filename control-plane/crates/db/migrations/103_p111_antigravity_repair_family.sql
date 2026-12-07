-- Relax two CHECK constraints using SQLite's schema-only ALTER TABLE procedure:
-- https://sqlite.org/lang_altertable.html#making_other_kinds_of_table_schema_changes
-- The SQLx migration transaction keeps the rewrite and tracker entry atomic.
-- Editing only the table definition preserves repair rows, inbound foreign keys,
-- indexes, and P039 fence triggers, regardless of the connection's FK setting.
-- Creating and dropping the guard in main bumps the schema cookie for other
-- connections, without assigning a fixed PRAGMA schema_version.
CREATE TABLE main.p111_repair_events_schema_guard (
    matched_checks INTEGER NOT NULL
        CONSTRAINT expected_p079_family_checks CHECK (matched_checks = 2),
    updated_tables INTEGER NOT NULL DEFAULT 1
        CONSTRAINT expected_p079_repair_table_rewrite CHECK (updated_tables = 1),
    integrity TEXT NOT NULL DEFAULT 'ok'
        CONSTRAINT p079_repair_table_integrity CHECK (integrity = 'ok')
);

-- Fail before opening writable_schema if either original CHECK is missing
-- or ambiguous. The migration must never silently record a partial rewrite.
WITH original_checks(fragment) AS (
    VALUES
        ('CHECK(provider_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture''))'),
        ('CHECK(adapter_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture''))')
)
INSERT INTO main.p111_repair_events_schema_guard(matched_checks)
SELECT count(*)
FROM main.sqlite_schema
CROSS JOIN original_checks
WHERE type = 'table' AND name = 'output_contract_repair_events'
  AND length(sql) - length(replace(sql, fragment, '')) = length(fragment);

PRAGMA writable_schema = ON;
UPDATE main.sqlite_schema
SET sql = replace(
    replace(
        sql,
        'CHECK(provider_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture''))',
        'CHECK(provider_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture'',''antigravity''))'
    ),
    'CHECK(adapter_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture''))',
    'CHECK(adapter_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture'',''antigravity''))'
)
WHERE type = 'table' AND name = 'output_contract_repair_events';
PRAGMA writable_schema = RESET;

-- Reload and validate the edited definition and its indexes before committing.
UPDATE main.p111_repair_events_schema_guard
SET updated_tables = changes(),
    integrity = (SELECT integrity_check FROM pragma_integrity_check('output_contract_repair_events') LIMIT 1);
DROP TABLE main.p111_repair_events_schema_guard;
