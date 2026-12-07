  resurrection_phase              TEXT
                                    CHECK (
                                      resurrection_phase IS NULL
                                      OR (
                                        mode = 'provider_session_resurrection'
                                        AND resurrection_phase IN (
                                          'admitted',
                                          'launching',
                                          'launched',
                                          'attaching',
                                          'attached_unprompted',
                                          'prompting',
                                          'settling',
                                          'cancelling',
                                          'completed',
                                          'failed_closed'
                                        )
                                      )
                                    ),
