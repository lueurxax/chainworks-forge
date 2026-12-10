-- Version and approval readback use the exact URI, including on long runs.
-- Historical file artifacts do not need a second path index.
CREATE UNIQUE INDEX workflow_output_artifact_uri ON artifacts(run_id, file_path)
WHERE file_path GLOB 'chainworks://*/workflow-outputs/*';
