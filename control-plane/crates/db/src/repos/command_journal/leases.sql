SELECT
           (SELECT facts::text FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_command_idempotency'
               AND facts->>'principal_id'=$4 AND facts->>'request_id'=$5
               AND facts->>'lease_state' IN ('pending','committed','failed')),
           (SELECT facts::text FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_command_idempotency'
               AND facts->>'principal_id'=$4 AND facts->>'command'=$6
               AND facts->>'intent_hash'=$7 AND facts->>'lease_state'='committed'),
           (SELECT facts::text FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_command_idempotency'
               AND facts->>'principal_id'=$4 AND facts->>'command'=$6
               AND facts->>'intent_hash'=$7 AND facts->>'lease_state'='failed'
             ORDER BY (facts->>'lease_generation')::bigint DESC, identity DESC LIMIT 1),
           (SELECT facts::text FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_command_request_aliases'
               AND facts->>'principal_id'=$4 AND facts->>'request_id'=$5 AND $6 IS NOT NULL)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND CURRENT_SETTING('synchronous_commit')='on'
