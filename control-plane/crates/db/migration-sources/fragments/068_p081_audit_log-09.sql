  payload_sha256                        TEXT    NOT NULL
                                                  CHECK(length(payload_sha256) = 64),
  diagnostic_truncated                  INTEGER NOT NULL DEFAULT 0
                                                  CHECK(diagnostic_truncated IN (0, 1)),
  prev_hash                             TEXT    NULL
                                                  CHECK(prev_hash IS NULL OR length(prev_hash) = 64),
  row_hash                              TEXT    NOT NULL
                                                  CHECK(length(row_hash) = 64),
  checkpoint_id                         TEXT    NULL
                                                  CHECK(checkpoint_id IS NULL OR length(checkpoint_id) <= 256),
  created_at_ms                         INTEGER NOT NULL
);
