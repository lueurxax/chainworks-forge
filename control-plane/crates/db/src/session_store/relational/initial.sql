-- Executed once inside the transaction that creates the owner and frontier.
-- Never run these defaults on an existing, interrupted or restored namespace.
INSERT INTO forge.runtime_health_summary(id,runtime_families_json,updated_at_ms)
VALUES (1,'[]',floor(extract(epoch FROM transaction_timestamp()) * 1000)::bigint);

INSERT INTO forge.review_context_admission(singleton,revision,enabled,reason)
VALUES (1,0,0,'shadow_validation_required');

INSERT INTO forge.review_storage_list_normalization_cursor(singleton,key_json,complete)
VALUES (1,'["","","","",0]',0);
INSERT INTO forge.review_assignment_normalization_state(singleton,last_rowid) VALUES (1,0);

INSERT INTO forge.p114_rollout_policies(revision,enabled,actor,changed_at)
VALUES (0,0,'migration',to_char(transaction_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS'));
