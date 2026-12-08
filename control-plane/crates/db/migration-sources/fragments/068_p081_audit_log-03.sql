  id                                    TEXT    NOT NULL PRIMARY KEY
                                                  CHECK(length(id) > 0 AND length(id) <= 256),
  request_id                            TEXT    NOT NULL
                                                  CHECK(length(request_id) > 0 AND length(request_id) <= 256),
  timestamp_ms                          INTEGER NOT NULL,
  event_type                            TEXT    NOT NULL
                                                  CHECK(length(event_type) > 0 AND length(event_type) <= 128),
  principal_id                          TEXT    NULL
                                                  CHECK(principal_id IS NULL OR length(principal_id) <= 256),
  principal_class                       TEXT    NULL
                                                  CHECK(principal_class IS NULL OR length(principal_class) <= 64),
  caller_class                          TEXT    NULL
                                                  CHECK(caller_class IS NULL OR caller_class IN (
                                                    'ui_operator',
                                                    'agent_operator',
                                                    'automation',
                                                    'observer',
                                                    'developer_break_glass'
                                                  )),
  token_id                              TEXT    NULL
                                                  CHECK(token_id IS NULL OR length(token_id) <= 256),
  transport                             TEXT    NOT NULL
                                                  CHECK(transport IN (
                                                    'graphql_query',
                                                    'graphql_subscription',
                                                    'graphql_mutation',
                                                    'mcp_initialize',
                                                    'mcp_tools_list',
                                                    'mcp_tools_call',
                                                    'debug_endpoint'
                                                  )),
  action_attempted                      TEXT    NOT NULL
                                                  CHECK(length(action_attempted) > 0 AND length(action_attempted) <= 512),
  decision                              TEXT    NOT NULL
                                                  CHECK(decision IN ('allow', 'deny', 'redact', 'drop_resource')),
  denial_reason_code                    TEXT    NULL
                                                  CHECK(denial_reason_code IS NULL OR denial_reason_code IN (
                                                    'UNAUTHENTICATED',
                                                    'AMBIGUOUS_CALLER',
                                                    'CAPABILITY_OUT_OF_SCOPE',
                                                    'NON_APPROVAL_MUTATION',
                                                    'APPROVAL_NOT_ACTIONABLE',
                                                    'OBSERVER_SCOPE',
                                                    'BREAK_GLASS_DISABLED',
                                                    'MATRIX_NO_ROW',
                                                    'E_AUDIT_UNAVAILABLE',
                                                    'E_FIXTURE_DIGEST_MISMATCH',
                                                    'SQLITE_CONTENTION_RETRY_EXHAUSTED',
                                                    'IDEMPOTENCY_CONFLICT'
                                                  )),
  row_id                                TEXT    NULL
                                                  CHECK(row_id IS NULL OR length(row_id) <= 256),
  env_gate_state                        TEXT    NULL
                                                  CHECK(env_gate_state IS NULL OR length(env_gate_state) <= 64),
  source_ip_hash_or_local_process_id    TEXT    NULL
