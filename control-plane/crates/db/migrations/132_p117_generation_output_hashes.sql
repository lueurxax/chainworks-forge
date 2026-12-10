-- Reconstruct a P117 generation's committed output map without scanning the run.
CREATE INDEX workflow_output_generation_hashes
ON workflow_output_versions(run_id,generation,name,sha256);
CREATE INDEX workflow_output_generation_absences
ON workflow_output_absences(run_id,generation,name);
