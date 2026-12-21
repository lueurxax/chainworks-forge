-- Broker admission records its expanded, engine-authored graph once per scope.
-- Other release channels retain only their existing direct source list.
ALTER TABLE review_source_release_admissions
    ADD COLUMN confined_graph_json TEXT
    CHECK (confined_graph_json IS NULL OR JSON_VALID(confined_graph_json));
