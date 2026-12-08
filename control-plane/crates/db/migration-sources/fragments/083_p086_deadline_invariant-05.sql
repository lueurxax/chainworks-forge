  resurrection_last_heartbeat_at  TEXT
                                    CHECK (
                                      resurrection_last_heartbeat_at IS NULL
                                      OR mode = 'provider_session_resurrection'
                                    ),
  resurrection_timeout_class      TEXT
                                    CHECK (
                                      resurrection_timeout_class IS NULL
                                      OR (
                                        mode = 'provider_session_resurrection'
                                        AND resurrection_timeout_class IN (
                                          'dequeue_timeout',
                                          'launch_timeout',
                                          'attach_timeout',
                                          'unprompted_timeout',
                                          'prompt_timeout',
                                          'settle_timeout',
                                          'cancel_timeout'
                                        )
                                      )
                                    ),
