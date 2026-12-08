INSERT INTO evidence_spool_refs (
    id, metadata_version, run_id,
    stage_execution_id, stage_id, agent_execution_id, agent_id,
    kind, relative_path, size_bytes,
    checksum_algorithm, checksum, producer_operation,
    content_type, summary_json, created_at, status
) VALUES (
    ?1, ?2, ?3,
    ?4, ?5, ?6, ?7,
    ?8, ?9, ?10,
    ?11, ?12, ?13,
    ?14, ?15, ?16, ?17
)
