SELECT version_id, title, published_at, approval_id, mime_type, sha256, byte_length, sources_json
FROM human_file_publications
WHERE run_id = $1 AND (audience_principal IS NULL OR audience_principal = $2)
ORDER BY published_at DESC, version_id
