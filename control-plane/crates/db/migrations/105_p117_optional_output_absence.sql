-- Omission of an optional companion in a new accepted bundle ends that
-- companion's visibility without affecting older pinned readers.
CREATE TABLE workflow_output_absences (
    run_id TEXT NOT NULL,
    name TEXT NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY (run_id, name, generation),
    FOREIGN KEY (run_id, generation) REFERENCES workflow_output_generations(run_id, generation)
) WITHOUT ROWID;
