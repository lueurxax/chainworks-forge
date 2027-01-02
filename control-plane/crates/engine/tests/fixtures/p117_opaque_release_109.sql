-- Retained native release from the 2026-12-09 controlled Git-recovery trial.
-- The fixture contains release-stage effects, attempts and accepted records.
-- The test supplies run/stage owners. Bodies retain their original SHA-256.

INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, status, started_at, completed_at) VALUES
('a1b75043-abf0-48ec-8129-debed04a19a6', '14a937ef-6e87-41df-9d6a-9a719cf81cb4', 'commit_and_push_to_github', 'gemini', 'completed', '2026-12-08T23:00:59.110333+00:00', '2026-12-08T23:01:29.820229+00:00');
INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, status, started_at, completed_at) VALUES
('5c639d38-8ac6-4095-93f0-7d0c732879ff', '14a937ef-6e87-41df-9d6a-9a719cf81cb4', 'build_archive_and_push_connect', 'gemini', 'completed', '2026-12-08T23:01:31.880383+00:00', '2026-12-08T23:01:32.468299+00:00');
INSERT INTO artifacts (id, run_id, stage_id, agent_id, name, contract_id, format, file_path, checksum_sha256, size_bytes, provider, model, created_at, is_pinned, agent_execution_id) VALUES
('faa29a87-2682-460d-8dc5-87a64fc9fe5a', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'state_11_manual_release', 'build_archive_and_push_connect', 'connect_upload_receipt', 'connect_upload_receipt', 'json', 'chainworks://runs/5402ddf2-3464-4d6e-a53e-2128d5107fc1/workflow-outputs/5/connect_upload_receipt', '18993d0623c4f807ac1ee8b86bf582371343c26b351e159a9bfef6dd58ded173', 273, 'gemini', 'gemini-3.5-flash-lite', '2026-12-08T23:01:32.467663+00:00', 0, '5c639d38-8ac6-4095-93f0-7d0c732879ff');
INSERT INTO artifacts (id, run_id, stage_id, agent_id, name, contract_id, format, file_path, checksum_sha256, size_bytes, provider, model, created_at, is_pinned, agent_execution_id) VALUES
('2b0e0e50-1480-45bb-8173-610340fb0de1', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'state_11_manual_release', 'build_archive_and_push_connect', 'delivery_receipt', 'delivery_receipt', 'json', 'chainworks://runs/5402ddf2-3464-4d6e-a53e-2128d5107fc1/workflow-outputs/5/delivery_receipt', '760eaed7a1fc4726a0d3de700bb1d1df4c3250cdbdbf93b715493f57c642b4e4', 7211, 'gemini', 'gemini-3.5-flash-lite', '2026-12-08T23:01:32.467663+00:00', 0, '5c639d38-8ac6-4095-93f0-7d0c732879ff');
INSERT INTO artifacts (id, run_id, stage_id, agent_id, name, contract_id, format, file_path, checksum_sha256, size_bytes, provider, model, created_at, is_pinned, agent_execution_id) VALUES
('b606ce5b-b019-4c57-89f7-78593aa21c29', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'state_11_manual_release', 'commit_and_push_to_github', 'git_push_receipt', 'git_push_receipt', 'json', 'chainworks://runs/5402ddf2-3464-4d6e-a53e-2128d5107fc1/workflow-outputs/4/git_push_receipt', '97e87aff4a2a14708212d2649cc1a5f398a31a43bfbeaea810688e2cb3b8e169', 225, 'gemini', 'gemini-3.5-flash-lite', '2026-12-08T23:01:29.820934+00:00', 0, 'a1b75043-abf0-48ec-8129-debed04a19a6');
INSERT INTO artifacts (id, run_id, stage_id, agent_id, name, contract_id, format, file_path, checksum_sha256, size_bytes, provider, model, created_at, is_pinned, agent_execution_id) VALUES
('a488825e-4cb3-4a49-8910-9dd3782ffb37', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'state_11_manual_release', 'build_archive_and_push_connect', 'release_bundle_manifest', 'release_bundle_manifest', 'json', 'chainworks://runs/5402ddf2-3464-4d6e-a53e-2128d5107fc1/workflow-outputs/5/release_bundle_manifest', 'c818d99231238f994c2487bf99340d9a7ccab2f491701dc14179abc26430b1b9', 413, 'gemini', 'gemini-3.5-flash-lite', '2026-12-08T23:01:32.467663+00:00', 0, '5c639d38-8ac6-4095-93f0-7d0c732879ff');
INSERT INTO artifacts (id, run_id, stage_id, agent_id, name, contract_id, format, file_path, checksum_sha256, size_bytes, provider, model, created_at, is_pinned, agent_execution_id) VALUES
('ea3c60ea-918e-4b95-8a5d-d7a7baeb1eec', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'state_11_manual_release', 'commit_and_push_to_github', 'release_manifest', 'release_manifest', 'json', 'chainworks://runs/5402ddf2-3464-4d6e-a53e-2128d5107fc1/workflow-outputs/4/release_manifest', 'c225798f44e9758e652c275309cdf1788ec4de9f4302b68108983da4a41fef09', 343, 'gemini', 'gemini-3.5-flash-lite', '2026-12-08T23:01:29.820934+00:00', 0, 'a1b75043-abf0-48ec-8129-debed04a19a6');
INSERT INTO side_effects (id, run_id, stage_execution_id, agent_execution_id, effect_kind, target_key, idempotency_key, idempotency_key_version, request_fingerprint, request_fingerprint_version, status, owner_instance_id, lease_acquired_at, lease_renewed_at, lease_expires_at, deadline_at, external_write_started_at, external_write_attempted, attempt_budget_remaining, expected_evidence_json, observed_evidence_summary_json, settlement_txn_id, created_at, updated_at) VALUES
('32636879-a741-4ae5-9342-3eeb9768eda4', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', '14a937ef-6e87-41df-9d6a-9a719cf81cb4', 'a1b75043-abf0-48ec-8129-debed04a19a6', 'git_commit', 'git_commit://5402ddf2-3464-4d6e-a53e-2128d5107fc1/cw/controlled-release/5402ddf2', 'forge-release-v1:6978a160e4c44cd0181a9c3bc2fe9bc0c4408b1fade1aada224bf5326af141ae', 1, '1a3bf0981d1f6607ccf39651e2d683e6f2fb2800101e6d948e03395ab0649983', 1, 'settled', 'e87d191b-7624-4be6-9985-76284ec4809c', '2026-12-08T23:00:59.191894+00:00', '2026-12-08T23:00:59.191894+00:00', '2026-12-08T23:01:29.191894+00:00', '2026-12-08T23:01:59.191894+00:00', '2026-12-08T23:00:59.193074+00:00', 1, 3, '{"output_name":"release_manifest","request":["/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release/.chainworks/worktrees/cw-controlled-release-5402ddf2","cw/controlled-release/5402ddf2","[5402ddf2-3464-4d6e-a53e-2128d5107fc1] controlled-release :: state_11_manual_release","f3b0e67b500963c13cc6a743d3b2c9b1dafbfcfc"],"schema_version":"forge_release_effect_v1"}', '{"schema_version":"forge_release_effect_v1","run_id":"5402ddf2-3464-4d6e-a53e-2128d5107fc1","stage_execution_id":"14a937ef-6e87-41df-9d6a-9a719cf81cb4","agent_execution_id":"a1b75043-abf0-48ec-8129-debed04a19a6","effect_id":"32636879-a741-4ae5-9342-3eeb9768eda4","effect_kind":"git_commit","fingerprint":"1a3bf0981d1f6607ccf39651e2d683e6f2fb2800101e6d948e03395ab0649983","output_name":"release_manifest","content":"{\n  \"commit_sha\": \"6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93\",\n  \"branch\": \"cw/controlled-release/5402ddf2\",\n  \"remote\": \"origin\",\n  \"commit_message\": \"[5402ddf2-3464-4d6e-a53e-2128d5107fc1] controlled-release :: state_11_manual_release\",\n  \"files_changed\": 1,\n  \"insertions\": 1,\n  \"deletions\": 0,\n  \"timestamp\": \"2026-12-08T23:00:59.294720Z\"\n}","sha256":"c225798f44e9758e652c275309cdf1788ec4de9f4302b68108983da4a41fef09","accepted_generation":null}', 'f8d2005b-c354-41a6-8ba6-64814cece806', '2026-12-08T23:00:59.191320+00:00', '2026-12-08T23:00:59.295228+00:00');
INSERT INTO side_effects (id, run_id, stage_execution_id, agent_execution_id, effect_kind, target_key, idempotency_key, idempotency_key_version, request_fingerprint, request_fingerprint_version, status, owner_instance_id, lease_acquired_at, lease_renewed_at, lease_expires_at, deadline_at, external_write_started_at, external_write_attempted, attempt_budget_remaining, expected_evidence_json, observed_evidence_summary_json, settlement_txn_id, created_at, updated_at) VALUES
('eb7d7367-07b8-42f8-9bb5-84b71a1ee8a0', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', '14a937ef-6e87-41df-9d6a-9a719cf81cb4', 'a1b75043-abf0-48ec-8129-debed04a19a6', 'git_push', 'refs/heads/cw/controlled-release/5402ddf2', 'forge-release-v1:00b15e22120c07c6b948b2e1d29e49758b2354e2fa6d82b80a15d7e75d601be2', 1, 'b52fe99def099da0ceaa103fcc29478531ab015ecbdb27c433e00e83dd7321ce', 1, 'reconciled', 'e87d191b-7624-4be6-9985-76284ec4809c', '2026-12-08T23:00:59.309508+00:00', '2026-12-08T23:00:59.309508+00:00', '2026-12-08T23:01:29.309508+00:00', '2026-12-08T23:02:59.309508+00:00', '2026-12-08T23:00:59.311169+00:00', 1, 3, '{"output_name":"git_push_receipt","request":{"approval_id":"080ff6af-7caf-4acd-9244-ccdf37539cb2","branch":"cw/controlled-release/5402ddf2","commit_sha":"6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93","generation":3,"manifest_effect_id":"32636879-a741-4ae5-9342-3eeb9768eda4","receiver_sha256":"130b186cc2d60dc59fd6c55fc61cc38abb23464f2d5edb5ead32b19b3013932f","root":"/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release/.chainworks/worktrees/cw-controlled-release-5402ddf2"},"schema_version":"forge_release_effect_v1"}', '{"schema_version":"forge_release_effect_v1","run_id":"5402ddf2-3464-4d6e-a53e-2128d5107fc1","stage_execution_id":"14a937ef-6e87-41df-9d6a-9a719cf81cb4","agent_execution_id":"a1b75043-abf0-48ec-8129-debed04a19a6","effect_id":"eb7d7367-07b8-42f8-9bb5-84b71a1ee8a0","effect_kind":"git_push","fingerprint":"b52fe99def099da0ceaa103fcc29478531ab015ecbdb27c433e00e83dd7321ce","output_name":"git_push_receipt","content":"{\n  \"commit_sha\": \"6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93\",\n  \"remote\": \"origin\",\n  \"branch\": \"cw/controlled-release/5402ddf2\",\n  \"status\": \"success\",\n  \"failure_reason\": null,\n  \"timestamp\": \"2026-12-08T23:01:29.820229Z\"\n}","sha256":"97e87aff4a2a14708212d2649cc1a5f398a31a43bfbeaea810688e2cb3b8e169","accepted_generation":4}', '2d03a794-a36b-4e58-910d-db4034ad0248', '2026-12-08T23:00:59.308843+00:00', '2026-12-08T23:01:29.820229+00:00');
INSERT INTO side_effects (id, run_id, stage_execution_id, agent_execution_id, effect_kind, target_key, idempotency_key, idempotency_key_version, request_fingerprint, request_fingerprint_version, status, owner_instance_id, lease_acquired_at, lease_renewed_at, lease_expires_at, deadline_at, external_write_started_at, external_write_attempted, attempt_budget_remaining, expected_evidence_json, observed_evidence_summary_json, settlement_txn_id, created_at, updated_at) VALUES
('6992e0f1-320d-4d9c-b343-017cf22adbc3', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', '14a937ef-6e87-41df-9d6a-9a719cf81cb4', '5c639d38-8ac6-4095-93f0-7d0c732879ff', 'build_archive', 'archive://5402ddf2-3464-4d6e-a53e-2128d5107fc1/6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93', 'forge-release-v1:9be0c26154046842c7c146022dd64670ace34afd9fef19a9ab67a4de171732d4', 1, '7c2874e388c1dbdd8e1ad32ebd5e1f85ff19dc052deaaafdecaa425f3d568122', 1, 'settled', '3ca7648f-cb01-4862-a356-cd4c96b2e8ff', '2026-12-08T23:01:31.964776+00:00', '2026-12-08T23:01:31.964776+00:00', '2026-12-08T23:02:31.964776+00:00', '2026-12-09T01:01:31.964776+00:00', '2026-12-08T23:01:31.966168+00:00', 1, 3, '{"output_name":"release_bundle_manifest","request":["/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release/.chainworks/worktrees/cw-controlled-release-5402ddf2","6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93","sandbox"],"schema_version":"forge_release_effect_v1"}', '{"schema_version":"forge_release_effect_v1","run_id":"5402ddf2-3464-4d6e-a53e-2128d5107fc1","stage_execution_id":"14a937ef-6e87-41df-9d6a-9a719cf81cb4","agent_execution_id":"5c639d38-8ac6-4095-93f0-7d0c732879ff","effect_id":"6992e0f1-320d-4d9c-b343-017cf22adbc3","effect_kind":"build_archive","fingerprint":"7c2874e388c1dbdd8e1ad32ebd5e1f85ff19dc052deaaafdecaa425f3d568122","output_name":"release_bundle_manifest","content":"{\n  \"bundle_identifier\": \"com.chainworks.forge.sandbox\",\n  \"bundle_version\": \"1.0.0\",\n  \"build_number\": \"6c6dc5ba\",\n  \"archive_path\": \"/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release/.chainworks/worktrees/cw-controlled-release-5402ddf2/.build\",\n  \"checksum_sha256\": \"c67f443495342d28afdd0ecf8cc2418e7025ca19e7de7613c3edca2d2ebdaa68\",\n  \"size_bytes\": 143,\n  \"timestamp\": \"2026-12-08T23:01:32.448587Z\"\n}","sha256":"c818d99231238f994c2487bf99340d9a7ccab2f491701dc14179abc26430b1b9","accepted_generation":null}', 'bc60bcec-3261-4149-aa46-ab030a8bd96c', '2026-12-08T23:01:31.964120+00:00', '2026-12-08T23:01:32.449048+00:00');
INSERT INTO side_effects (id, run_id, stage_execution_id, agent_execution_id, effect_kind, target_key, idempotency_key, idempotency_key_version, request_fingerprint, request_fingerprint_version, status, owner_instance_id, lease_acquired_at, lease_renewed_at, lease_expires_at, deadline_at, external_write_started_at, external_write_attempted, attempt_budget_remaining, expected_evidence_json, observed_evidence_summary_json, settlement_txn_id, created_at, updated_at) VALUES
('2fd48287-b3c6-4c8f-8c1d-71e75b8f04c1', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', '14a937ef-6e87-41df-9d6a-9a719cf81cb4', '5c639d38-8ac6-4095-93f0-7d0c732879ff', 'connect_upload', 'connect://sandbox:private-receiver:c67f443495342d28afdd0ecf8cc2418e7025ca19e7de7613c3edca2d2ebdaa68', 'forge-release-v1:641cd7cc583b0bbfd40249140adc7a219d7ed74297d0bf3c24b44d71ea590c4c', 1, '5d2b25bb85fd58b9d812b8053220b05611cc6a8c3d6dd176951714dcf43dcbea', 1, 'settled', '3ca7648f-cb01-4862-a356-cd4c96b2e8ff', '2026-12-08T23:01:32.450619+00:00', '2026-12-08T23:01:32.450619+00:00', '2026-12-08T23:02:32.450619+00:00', '2026-12-09T00:01:32.450619+00:00', '2026-12-08T23:01:32.451793+00:00', 1, 3, '{"output_name":"connect_upload_receipt","request":["6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93","c67f443495342d28afdd0ecf8cc2418e7025ca19e7de7613c3edca2d2ebdaa68","private-receiver","sandbox"],"schema_version":"forge_release_effect_v1"}', '{"schema_version":"forge_release_effect_v1","run_id":"5402ddf2-3464-4d6e-a53e-2128d5107fc1","stage_execution_id":"14a937ef-6e87-41df-9d6a-9a719cf81cb4","agent_execution_id":"5c639d38-8ac6-4095-93f0-7d0c732879ff","effect_id":"2fd48287-b3c6-4c8f-8c1d-71e75b8f04c1","effect_kind":"connect_upload","fingerprint":"5d2b25bb85fd58b9d812b8053220b05611cc6a8c3d6dd176951714dcf43dcbea","output_name":"connect_upload_receipt","content":"{\n  \"artifact_id\": \"c4c65f2c-ba0b-46dd-8e3f-0e6813705093\",\n  \"destination\": \"sandbox://private-receiver\",\n  \"release_target_id\": \"private-receiver\",\n  \"release_mode\": \"sandbox\",\n  \"status\": \"success\",\n  \"failure_reason\": null,\n  \"timestamp\": \"2026-12-08T23:01:32.452100Z\"\n}","sha256":"18993d0623c4f807ac1ee8b86bf582371343c26b351e159a9bfef6dd58ded173","accepted_generation":5}', '34e66411-7168-49b6-8e30-bd443e3010c8', '2026-12-08T23:01:32.450034+00:00', '2026-12-08T23:01:32.468159+00:00');
INSERT INTO side_effect_attempts (id, side_effect_id, attempt_number, attempt_kind, owner_instance_id, started_at, completed_at, exit_status) VALUES
('a3d581bd-2dd8-4f31-8b89-9f693033d0ef', '32636879-a741-4ae5-9342-3eeb9768eda4', 1, 'initial', 'e87d191b-7624-4be6-9985-76284ec4809c', '2026-12-08T23:00:59.191894+00:00', '2026-12-08T23:00:59.295228+00:00', 'succeeded');
INSERT INTO side_effect_attempts (id, side_effect_id, attempt_number, attempt_kind, owner_instance_id, started_at, completed_at, exit_status) VALUES
('3db940dc-8375-4ae8-8061-548b278d5c7e', 'eb7d7367-07b8-42f8-9bb5-84b71a1ee8a0', 1, 'initial', 'e87d191b-7624-4be6-9985-76284ec4809c', '2026-12-08T23:00:59.309508+00:00', '2026-12-08T23:01:29.820229+00:00', 'unknown');
INSERT INTO side_effect_attempts (id, side_effect_id, attempt_number, attempt_kind, owner_instance_id, started_at, completed_at, exit_status) VALUES
('16efac8b-3cec-44b4-a4af-5737bee7d2e5', '6992e0f1-320d-4d9c-b343-017cf22adbc3', 1, 'initial', '3ca7648f-cb01-4862-a356-cd4c96b2e8ff', '2026-12-08T23:01:31.964776+00:00', '2026-12-08T23:01:32.449048+00:00', 'succeeded');
INSERT INTO side_effect_attempts (id, side_effect_id, attempt_number, attempt_kind, owner_instance_id, started_at, completed_at, exit_status) VALUES
('d212661f-9d31-44dc-b570-cb706bb2dbc8', '2fd48287-b3c6-4c8f-8c1d-71e75b8f04c1', 1, 'initial', '3ca7648f-cb01-4862-a356-cd4c96b2e8ff', '2026-12-08T23:01:32.450619+00:00', '2026-12-08T23:01:32.468159+00:00', 'succeeded');
INSERT INTO side_effect_settlements (id, side_effect_id, settlement_status, settlement_source, applied_at, settlement_attempt_id) VALUES
('7ca61350-a41a-44dd-8c3c-6ec761b54fa1', '32636879-a741-4ae5-9342-3eeb9768eda4', 'settled', 'executor', '2026-12-08T23:00:59.295228+00:00', 'a3d581bd-2dd8-4f31-8b89-9f693033d0ef');
INSERT INTO side_effect_settlements (id, side_effect_id, settlement_status, settlement_source, receipt_artifact_id, applied_at, disposition_id, settlement_attempt_id) VALUES
('5289ad0e-8ca5-4877-9bd6-955a744697fd', 'eb7d7367-07b8-42f8-9bb5-84b71a1ee8a0', 'reconciled', 'mcp_operator', 'b606ce5b-b019-4c57-89f7-78593aa21c29', '2026-12-08T23:01:29.820229+00:00', '6d7c0973-53c0-4c9d-8c2a-5e6def4b8d4a', '3db940dc-8375-4ae8-8061-548b278d5c7e');
INSERT INTO side_effect_settlements (id, side_effect_id, settlement_status, settlement_source, applied_at, settlement_attempt_id) VALUES
('064c7d75-0145-4bef-b95a-72bb59aad088', '6992e0f1-320d-4d9c-b343-017cf22adbc3', 'settled', 'executor', '2026-12-08T23:01:32.449048+00:00', '16efac8b-3cec-44b4-a4af-5737bee7d2e5');
INSERT INTO side_effect_settlements (id, side_effect_id, settlement_status, settlement_source, receipt_artifact_id, applied_at, settlement_attempt_id) VALUES
('125949df-e081-429d-a429-68b9a14372e1', '2fd48287-b3c6-4c8f-8c1d-71e75b8f04c1', 'settled', 'executor', 'faa29a87-2682-460d-8dc5-87a64fc9fe5a', '2026-12-08T23:01:32.468159+00:00', 'd212661f-9d31-44dc-b570-cb706bb2dbc8');
INSERT INTO workflow_output_generations (run_id, generation, stage_execution_id, agent_execution_id, base_generation, inputs_json, idempotency_key, request_hash, created_at) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 4, '14a937ef-6e87-41df-9d6a-9a719cf81cb4', 'a1b75043-abf0-48ec-8129-debed04a19a6', 3, '["approved_proposal","docs_report","implementation_review_summary","prepush_review_report"]', 'release:eb7d7367-07b8-42f8-9bb5-84b71a1ee8a0', '37aaa80846a5de2b2243df433c420d68e9334e253fa042f37fc2c12635ab1fff', '2026-12-08T23:01:29.820934+00:00');
INSERT INTO workflow_output_generations (run_id, generation, stage_execution_id, agent_execution_id, base_generation, inputs_json, idempotency_key, request_hash, created_at) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 5, '14a937ef-6e87-41df-9d6a-9a719cf81cb4', '5c639d38-8ac6-4095-93f0-7d0c732879ff', 4, '["git_push_receipt","release_manifest"]', 'release:2fd48287-b3c6-4c8f-8c1d-71e75b8f04c1', 'bba56cf1ea088b5fc41f2ebaaec3cb556a6e1b756bd62bf2097eb55589ab016f', '2026-12-08T23:01:32.467663+00:00');
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES
('18993d0623c4f807ac1ee8b86bf582371343c26b351e159a9bfef6dd58ded173', 273, convert_to('{
  "artifact_id": "c4c65f2c-ba0b-46dd-8e3f-0e6813705093",
  "destination": "sandbox://private-receiver",
  "release_target_id": "private-receiver",
  "release_mode": "sandbox",
  "status": "success",
  "failure_reason": null,
  "timestamp": "2026-12-08T23:01:32.452100Z"
}', 'UTF8'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES
('760eaed7a1fc4726a0d3de700bb1d1df4c3250cdbdbf93b715493f57c642b4e4', 7211, convert_to('{
  "run_id": "5402ddf2-3464-4d6e-a53e-2128d5107fc1",
  "workflow_id": "full_mvp_live",
  "idea_title": "controlled-release",
  "delivery_config": {
    "repo_identifier": "p117-isolated",
    "repo_root": "/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release",
    "base_branch": "main",
    "worktree_base_path": "/private/tmp/p117-db-sjlh4ynz/worktrees",
    "target_branch": "cw/controlled-release/5402ddf2",
    "release_target_id": "private-receiver",
    "release_mode": "sandbox"
  },
  "worktree_root": "/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release/.chainworks/worktrees/cw-controlled-release-5402ddf2",
  "base_revision": "f3b0e67b500963c13cc6a743d3b2c9b1dafbfcfc",
  "release_result": {
    "commit_sha": "6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93",
    "branch": "cw/controlled-release/5402ddf2",
    "remote": "origin",
    "files_changed": 1,
    "succeeded": true,
    "failure_stage": null,
    "failure_reason": null
  },
  "rollout_contract_readback": {
    "action_id": "rollout_contract_check:15f82279-7516-4a2e-a9c4-7f7b134c6f2a",
    "adoption_metric": {
      "applicable_proposals": 1,
      "name": "new_applicable_proposals_with_passing_rollout_contract_percent",
      "passing_rollout_contracts": 0,
      "percent": 0.0,
      "status": "not_green"
    },
    "authoritative_record_id": "15f82279-7516-4a2e-a9c4-7f7b134c6f2a",
    "backend_decision": "not_applicable",
    "cutover_policy_revision": null,
    "diagnostic_redaction": "none",
    "disabled_reason_code": null,
    "enabled_state": "enabled",
    "enforcement_mode": "enforce",
    "enforcement_mode_reason": null,
    "failure_reasons": [],
    "hold_conditions": [],
    "next_steps": [
      "no_rollout_contract_action"
    ],
    "operator_message": "Rollout contract preflight is not applicable for this run.",
    "p083_cancel_late_output_overflow": [],
    "p083_last_preflight_hash": null,
    "p083_rollback_ttl_expires_at": null,
    "p087_flap_free_hours_min": 0.0,
    "p087_graphql_storage_health_compatibility_status": "active",
    "p087_hot_read_enforcement_status": "observe",
    "p087_liveness_mode_config_status": "active",
    "p087_liveness_mode_configured_value": null,
    "p087_liveness_mode_enforcement_status": "active",
    "p087_liveness_mode_production_required": false,
    "p087_maintenance_active_count": 0,
    "p087_maintenance_status_age_ms": null,
    "p087_mcp_liveness_status": "active",
    "p087_mcp_wire_compatibility_status": "active",
    "p087_per_projection_freshness": "unproven",
    "p087_per_surface_promotion_budget": [
      {
        "circuit_status": "closed",
        "flap_free_hours": 0.0,
        "governed_surface": "initialize",
        "promotion_ready": false,
        "total_requests": 0,
        "total_would_open": 0,
        "would_open_rate_pct": 0.0
      },
      {
        "circuit_status": "closed",
        "flap_free_hours": 0.0,
        "governed_surface": "runs.list",
        "promotion_ready": false,
        "total_requests": 0,
        "total_would_open": 0,
        "would_open_rate_pct": 0.0
      },
      {
        "circuit_status": "closed",
        "flap_free_hours": 0.0,
        "governed_surface": "tools.list",
        "promotion_ready": false,
        "total_requests": 0,
        "total_would_open": 0,
        "would_open_rate_pct": 0.0
      },
      {
        "circuit_status": "closed",
        "flap_free_hours": 0.0,
        "governed_surface": "runtime.health",
        "promotion_ready": false,
        "total_requests": 0,
        "total_would_open": 0,
        "would_open_rate_pct": 0.0
      },
      {
        "circuit_status": "closed",
        "flap_free_hours": 0.0,
        "governed_surface": "storage.health",
        "promotion_ready": false,
        "total_requests": 0,
        "total_would_open": 0,
        "would_open_rate_pct": 0.0
      },
      {
        "circuit_status": "closed",
        "flap_free_hours": 0.0,
        "governed_surface": "artifacts.metadata.get",
        "promotion_ready": false,
        "total_requests": 0,
        "total_would_open": 0,
        "would_open_rate_pct": 0.0
      }
    ],
    "p087_per_tool_circuit_state": "unproven",
    "p087_projection_invalidation_backlog_status": "active",
    "p087_projection_rebuild_status": "active",
    "p087_promotion_budget_met": false,
    "p087_restart_reaper_last_run": 1796770889907,
    "p087_runs_list_projection_only_status": "active",
    "p087_storage_exit_threshold_status": "active",
    "p087_storage_tiering_status": "active",
    "p087_total_requests_min": 0,
    "p087_would_open_rate": 0.0,
    "projection_integrity": "valid",
    "proposal_id": "unknown",
    "proposal_revision_id": "unknown",
    "rollback_disposition": {
      "data_loss_risk": "none",
      "mode": "not_applicable",
      "schema_version": "rollback_disposition_v1",
      "steps": []
    },
    "rollout_contract_action_id": "p087-enforce-cutover",
    "rollout_contract_command_lease_ttl_config_state": "not_configured",
    "rollout_contract_cutover_policy_revision": "p087-r6-2026-05-10-graphql-projection-compatibility",
    "rollout_contract_decision": "hold",
    "rollout_contract_diagnostic_redaction": "none",
    "rollout_contract_disabled_reason_code": null,
    "rollout_contract_enabled_state": "enabled",
    "rollout_contract_enforcement_mode": "observe",
    "rollout_contract_enforcement_mode_reason": "p087_hot_read_promotion_budget_pending",
    "rollout_contract_failure_reasons": [
      "p087_hot_read_promotion_budget_pending",
      "p087_projection_freshness_window_not_met"
    ],
    "rollout_contract_hold_conditions": [
      "p087_hot_read_promotion_budget_pending",
      "p087_projection_freshness_window_not_met"
    ],
    "rollout_contract_next_steps": [
      "inspect_p087_rollout_holds"
    ],
    "rollout_contract_operator_message": "P087 storage tiering read path has rollout holds.",
    "rollout_contract_projection_integrity": "hold",
    "rollout_contract_rollback_disposition": {
      "data_loss_risk": "none",
      "status": "not_required"
    },
    "rollout_contract_shutdown_deadline_config_state": "not_configured",
    "rollout_contract_source_lane": "storage_health",
    "rollout_contract_status": "hold",
    "rollout_contract_waiver_expires_at": null,
    "rollout_contract_waiver_state": "none",
    "run_id": "5402ddf2-3464-4d6e-a53e-2128d5107fc1",
    "schema_version": "operator_readback_v1",
    "source_lane": "release_receipt",
    "status": "not_applicable",
    "updated_at": "2026-12-08T23:00:48.652330+00:00",
    "waiver": null,
    "waiver_expires_at": null,
    "waiver_state": "none"
  },
  "p080_reconciliation": {
    "holds": [],
    "projection_generation": 0,
    "projection_integrity": "valid",
    "projection_updated_at": "2026-12-08T23:01:32.452139+00:00",
    "rollout_contract_decision": "not_applicable",
    "rollout_contract_status": "disabled",
    "schema_version": "p080_release_receipt_section_v1",
    "side_effect_status_summary": {
      "not_applicable": 0,
      "retry_safe": 0,
      "unknown": 0,
      "unsafe": 0
    }
  },
  "implementation_review_status": null,
  "timestamp": "2026-12-08T23:01:32.453252Z"
}', 'UTF8'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES
('97e87aff4a2a14708212d2649cc1a5f398a31a43bfbeaea810688e2cb3b8e169', 225, convert_to('{
  "commit_sha": "6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93",
  "remote": "origin",
  "branch": "cw/controlled-release/5402ddf2",
  "status": "success",
  "failure_reason": null,
  "timestamp": "2026-12-08T23:01:29.820229Z"
}', 'UTF8'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES
('c818d99231238f994c2487bf99340d9a7ccab2f491701dc14179abc26430b1b9', 413, convert_to('{
  "bundle_identifier": "com.chainworks.forge.sandbox",
  "bundle_version": "1.0.0",
  "build_number": "6c6dc5ba",
  "archive_path": "/private/tmp/p117-db-sjlh4ynz/workspaces/controlled-release/.chainworks/worktrees/cw-controlled-release-5402ddf2/.build",
  "checksum_sha256": "c67f443495342d28afdd0ecf8cc2418e7025ca19e7de7613c3edca2d2ebdaa68",
  "size_bytes": 143,
  "timestamp": "2026-12-08T23:01:32.448587Z"
}', 'UTF8'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES
('c225798f44e9758e652c275309cdf1788ec4de9f4302b68108983da4a41fef09', 343, convert_to('{
  "commit_sha": "6c6dc5bab69e46cd7cdfefa95cae888dd0bdce93",
  "branch": "cw/controlled-release/5402ddf2",
  "remote": "origin",
  "commit_message": "[5402ddf2-3464-4d6e-a53e-2128d5107fc1] controlled-release :: state_11_manual_release",
  "files_changed": 1,
  "insertions": 1,
  "deletions": 0,
  "timestamp": "2026-12-08T23:00:59.294720Z"
}', 'UTF8'));
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 4, 'git_push_receipt', '97e87aff4a2a14708212d2649cc1a5f398a31a43bfbeaea810688e2cb3b8e169');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 4, 'release_manifest', 'c225798f44e9758e652c275309cdf1788ec4de9f4302b68108983da4a41fef09');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 5, 'connect_upload_receipt', '18993d0623c4f807ac1ee8b86bf582371343c26b351e159a9bfef6dd58ded173');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 5, 'delivery_receipt', '760eaed7a1fc4726a0d3de700bb1d1df4c3250cdbdbf93b715493f57c642b4e4');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES
('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 5, 'release_bundle_manifest', 'c818d99231238f994c2487bf99340d9a7ccab2f491701dc14179abc26430b1b9');

-- Producing generations and exact grant retained by the same December run.
INSERT INTO stage_executions (id, run_id, stage_id, label, status, iteration, attempt_number, started_at, completed_at, stage_type) VALUES ('297d54f2-f1de-4617-a6f4-89677c6412c7', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'fixture_freeze_preconditions', 'Freeze approved fixture inputs', 'completed', 1, 1, '2026-12-08T23:00:48.647012+00:00', '2026-12-08T23:00:50.761614+00:00', NULL);
INSERT INTO stage_executions (id, run_id, stage_id, label, status, iteration, attempt_number, started_at, completed_at, stage_type) VALUES ('a654e57c-9c27-4c99-9472-d01eef74aedd', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'fixture_release_handoff', 'Controlled fixture preconditions', 'completed', 1, 1, '2026-12-08T23:00:39.076191+00:00', '2026-12-08T23:00:40.339873+00:00', NULL);
INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, status, started_at, completed_at) VALUES ('bb6f6e28-aa37-45a5-bdbe-4c3db65441dd', 'a654e57c-9c27-4c99-9472-d01eef74aedd', 'lead_orchestrator', 'codex', 'completed', '2026-12-08T23:00:40.108943+00:00', '2026-12-08T23:00:40.339873+00:00');
INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, status, started_at, completed_at) VALUES ('d1eca75b-231e-4f76-a1ec-9bdd623b16d9', '297d54f2-f1de-4617-a6f4-89677c6412c7', 'code_writer', 'claude', 'completed', '2026-12-08T23:00:50.606405+00:00', '2026-12-08T23:00:50.761614+00:00');
INSERT INTO workflow_output_generations (run_id, generation, stage_execution_id, agent_execution_id, base_generation, inputs_json, idempotency_key, request_hash, created_at) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 1, 'a654e57c-9c27-4c99-9472-d01eef74aedd', 'bb6f6e28-aa37-45a5-bdbe-4c3db65441dd', 0, '[]', 'acp:bb6f6e28-aa37-45a5-bdbe-4c3db65441dd', 'd501ff93a093f675dc0854f9f54dc9b0f8d377f6473ccece8342b7392cf91534', '2026-12-08T23:00:40.343038+00:00');
INSERT INTO workflow_output_generations (run_id, generation, stage_execution_id, agent_execution_id, base_generation, inputs_json, idempotency_key, request_hash, created_at) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 2, '297d54f2-f1de-4617-a6f4-89677c6412c7', NULL, 1, '[]', 'approval:d5689555-80da-4e63-81bd-c4a4884dcf3f:freeze', 'f46f51892916979ae24d0c95bb7030cae4bc2d6af06e1459f1f1c474537dd559', '2026-12-08T23:00:48.651119+00:00');
INSERT INTO workflow_output_generations (run_id, generation, stage_execution_id, agent_execution_id, base_generation, inputs_json, idempotency_key, request_hash, created_at) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 3, '297d54f2-f1de-4617-a6f4-89677c6412c7', 'd1eca75b-231e-4f76-a1ec-9bdd623b16d9', 2, '["approved_proposal"]', 'acp:d1eca75b-231e-4f76-a1ec-9bdd623b16d9', '2a430bb9c544f785e8344686c83ec64122b3cefe5a218d92faed0e6b97f65958', '2026-12-08T23:00:50.765773+00:00');
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES ('0e7554bf70b0ba461c4cebc12f1e3142781684cdfa52580b3bee0c14234cb9ce', 106, decode('7B22636C65616E75705F6974656D73223A5B5D2C226D616A6F725F636F6E6365726E73223A5B5D2C2272656C656173655F6E6F7465223A2266697874757265222C22737461747573223A2270617373222C22746573745F636F7665726167655F6E6F746573223A5B5D7D', 'hex'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES ('30ac62d05105d50b8bee0dd47a08e4f0d0297c92f3aa09056e6ad16668b7d48d', 307, decode('7B226465736372697074696F6E223A225075626C697368207468652069736F6C61746564206368616E676520696E2072656C656173652E7478742E222C22726F6C6C6F75745F636F6E74726163745F7631223A7B226170706C69636162696C697479223A226E6F745F6170706C696361626C65222C226E6F745F6170706C696361626C655F6A757374696669636174696F6E223A225468697320636F6E74726F6C6C65642066697874757265206368616E676573206F6E6520746578742066696C6520696E206120646973706F7361626C65206C6F63616C207265706F7369746F72792E222C22736368656D615F76657273696F6E223A22726F6C6C6F75745F636F6E74726163745F7631227D2C227469746C65223A22436F6E74726F6C6C65642072656C656173652066697874757265227D', 'hex'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES ('408f82935b435e07e2c1925c190ef6ec03b2d7009853b15d97335676f1778374', 67, decode('7B22737461747573223A226E6F745F72756E222C2273756D6D617279223A22436F6E74726F6C6C65642072656C656173652073756666697820666978747572652E227D', 'hex'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES ('50203157f1cc2a97f00653816b3fb9545eaeb72f836ed90dd91743d4276cf01c', 93, decode('7B226D7573745F666978223A5B5D2C226F70656E5F626C6F636B657273223A5B5D2C227265636F6D6D656E6465645F6E6578745F73746570223A2272656C65617365222C22737461747573223A22636F64655F636F6D706C657465227D', 'hex'));
INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body) VALUES ('d7589fca54746b0486e1f03ee717b4b431182bd9eae494a37eaa5807b1748441', 74, decode('7B226368616E6765645F646F6373223A5B5D2C22666F6C6C6F77757073223A5B5D2C226D697373696E675F646F6373223A5B5D2C22737461747573223A226E6F745F6E6565646564227D', 'hex'));
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 2, 'approved_proposal', '30ac62d05105d50b8bee0dd47a08e4f0d0297c92f3aa09056e6ad16668b7d48d');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 1, 'docs_report', 'd7589fca54746b0486e1f03ee717b4b431182bd9eae494a37eaa5807b1748441');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 1, 'implementation_review_summary', '50203157f1cc2a97f00653816b3fb9545eaeb72f836ed90dd91743d4276cf01c');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 1, 'prepush_review_report', '0e7554bf70b0ba461c4cebc12f1e3142781684cdfa52580b3bee0c14234cb9ce');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 1, 'proposal_current', '30ac62d05105d50b8bee0dd47a08e4f0d0297c92f3aa09056e6ad16668b7d48d');
INSERT INTO workflow_output_versions (run_id, generation, name, sha256) VALUES ('5402ddf2-3464-4d6e-a53e-2128d5107fc1', 3, 'tests_result', '408f82935b435e07e2c1925c190ef6ec03b2d7009853b15d97335676f1778374');
INSERT INTO approvals (id, run_id, stage_id, decision, requested_at, decided_at) VALUES ('080ff6af-7caf-4acd-9244-ccdf37539cb2', '5402ddf2-3464-4d6e-a53e-2128d5107fc1', 'state_11_manual_release', 'granted', '2026-12-08T23:00:54.145673+00:00', '2026-12-08T23:00:54.185045+00:00');
INSERT INTO workflow_gate_approval_attempts (approval_id, stage_execution_id) VALUES ('080ff6af-7caf-4acd-9244-ccdf37539cb2', '14a937ef-6e87-41df-9d6a-9a719cf81cb4');
