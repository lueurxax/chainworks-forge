  kind                 TEXT    NOT NULL
                         CHECK(kind IN (
                           'transcript',
                           'tool_trace',
                           'stdout',
                           'stderr',
                           'receipt',
                           'runtime_event',
                           'model_delta',
                           'delivery_readback'
                         )),
  relative_path        TEXT    NOT NULL
