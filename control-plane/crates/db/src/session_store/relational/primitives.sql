-- Installed only by the schema owner. Functions run with caller privileges.
REVOKE ALL ON SCHEMA forge FROM PUBLIC;
SET LOCAL search_path = pg_catalog, forge, public;

CREATE OR REPLACE FUNCTION forge.revision() RETURNS bigint
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$ SELECT 150::bigint $$;

CREATE OR REPLACE FUNCTION forge.valid_json(value text) RETURNS boolean
LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
BEGIN
    IF value IS NULL THEN RETURN false; END IF;
    PERFORM value::json;
    RETURN true;
EXCEPTION WHEN invalid_text_representation THEN RETURN false;
END $$;

-- Documents keep their original text. Extraction never reserializes the
-- stored payload, which can carry signed hashes or request fingerprints.
CREATE OR REPLACE FUNCTION forge.json_path(path text) RETURNS text[]
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT string_to_array(trim(leading '.' from replace(replace(substr(path,2),'[','.'),']','')),'.')
$$;

CREATE OR REPLACE FUNCTION forge.field(raw text, path text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT raw::json #>> forge.json_path(path)
$$;

CREATE OR REPLACE FUNCTION forge.field_type(raw text, path text DEFAULT '$') RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE json_typeof(v)
        WHEN 'number' THEN CASE WHEN v::text ~ '^-?[0-9]+$' THEN 'integer' ELSE 'real' END
        WHEN 'string' THEN 'text'
        WHEN 'boolean' THEN v::text
        ELSE json_typeof(v) END
    FROM (SELECT raw::json #> forge.json_path(path) v) AS element
$$;

CREATE OR REPLACE FUNCTION forge.entries(raw text, path text DEFAULT '$')
RETURNS TABLE(key text,value text)
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    WITH doc AS (SELECT raw::json #> forge.json_path(path) v)
    SELECT (a.ordinal-1)::text, a.item FROM doc
      CROSS JOIN LATERAL json_array_elements_text(
        CASE WHEN json_typeof(v)='array' THEN v END) WITH ORDINALITY AS a(item,ordinal)
    UNION ALL SELECT e.key,e.value FROM doc
      CROSS JOIN LATERAL json_each_text(CASE WHEN json_typeof(v)='object' THEN v END) e
$$;

-- Array identities have no inter-element whitespace. Key values are JSON
-- scalars, never parsed as documents or concatenated without escaping.
CREATE OR REPLACE FUNCTION forge.identity_of(doc jsonb, keys text[]) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE WHEN cardinality(keys)=1 THEN doc->>keys[1]
      ELSE array_to_json(ARRAY(SELECT doc->k FROM unnest(keys) k))::text END
$$;

CREATE OR REPLACE FUNCTION forge.control_lock() RETURNS text
LANGUAGE plpgsql VOLATILE SET search_path = pg_catalog AS $$
DECLARE
    owner_id text := current_setting('chainworks.store_id');
BEGIN
    IF current_setting('synchronous_commit') <> 'on' OR pg_is_in_recovery() THEN
        RAISE EXCEPTION 'durable_primary_required';
    END IF;
    IF current_setting('chainworks.control_dirty',true) IS DISTINCT FROM '1' THEN
        PERFORM pg_advisory_xact_lock_shared(hashtextextended(owner_id,0));
        PERFORM pg_advisory_xact_lock_shared(hashtextextended(owner_id,1));
        PERFORM pg_advisory_xact_lock(hashtextextended(owner_id,3));
        PERFORM 1 FROM public.execution_frontiers f
         WHERE f.store_id=owner_id AND NOT EXISTS (
            SELECT 1 FROM public.publication_guards q
             WHERE q.store_id=owner_id AND q.relation='review_source_quarantine')
         FOR UPDATE;
        IF NOT FOUND THEN RAISE EXCEPTION 'execution_owner_unavailable'; END IF;
        PERFORM set_config('chainworks.control_dirty','1',true);
    END IF;
    RETURN owner_id;
END $$;

-- The primary and security-critical compact images are checked independently.
-- Missing policy is distinct from an explicit unconfigured policy.
CREATE OR REPLACE FUNCTION forge.write_fact(
    owner_id text, kind text, k text, previous jsonb, replacement jsonb
) RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    actual jsonb;
BEGIN
    IF kind='control_review_source_release_admissions' AND replacement IS NOT NULL THEN
        IF previous IS NOT NULL OR replacement->>'recipient_shape_valid' IS DISTINCT FROM '1'
           OR NOT EXISTS (
               SELECT 1 FROM public.publication_guards p
                WHERE p.store_id=owner_id AND p.relation='review_source_access_policies'
                  AND p.identity=replacement->>'run_id' AND p.facts->>'run_id'=p.identity
                  AND p.facts->'version'=replacement->'policy_version'
                FOR SHARE
           ) OR EXISTS (
               SELECT 1 FROM public.publication_guards q
                WHERE q.store_id=owner_id AND q.relation='review_source_quarantine'
           ) THEN
            RAISE EXCEPTION 'control_release_denied';
        END IF;
    END IF;
    IF previous IS NOT DISTINCT FROM replacement THEN RETURN; END IF;
    IF k IS NULL OR length(k)=0 THEN RAISE EXCEPTION 'missing_execution_identity'; END IF;
    IF previous IS NULL THEN
        INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES(owner_id,kind,k,replacement) RETURNING facts INTO actual;
        IF NOT FOUND OR actual IS DISTINCT FROM replacement THEN
            RAISE EXCEPTION 'execution_record_changed %',kind USING ERRCODE='P0001';
        END IF;
        RETURN;
    END IF;
    SELECT facts INTO actual FROM public.publication_guards
     WHERE store_id=owner_id AND relation=kind AND identity=k FOR UPDATE;
    -- Native producers may omit SQL NULL fields. Compare every present
    -- value exactly, including nested array ordering and object membership.
    IF NOT FOUND OR EXISTS (SELECT 1 FROM jsonb_each(previous) f
           WHERE coalesce(actual->f.key,'null'::jsonb) IS DISTINCT FROM f.value) THEN
        RAISE EXCEPTION 'execution_record_changed %',kind USING ERRCODE='P0001';
    END IF;
    -- The FOR UPDATE above waits for a publisher holding its source pin.
    -- Read progress in a fresh statement, after the wait. Never replace
    -- an unmaterialized terminal or waiting checkpoint with another state.
    IF kind='control_runs' AND EXISTS (
        SELECT 1 FROM public.run_progress p
        WHERE p.store_id=owner_id AND p.run_id=k AND p.applied_revision<p.revision
          AND p.run_status IN ('completed','cancelled','failed','waiting_approval','blocked')
          AND (replacement IS NULL OR (p.run_status,p.current_state,p.completed_at)
            IS DISTINCT FROM (replacement->>'status',replacement->>'current_state',replacement->>'completed_at'))
    ) THEN
        RAISE EXCEPTION 'progress_checkpoint_source_changed';
    END IF;
    IF kind='control_runs' AND
       (replacement IS NULL OR (previous->'status',previous->'current_state',previous->'completed_at')
         IS DISTINCT FROM (replacement->'status',replacement->'current_state',replacement->'completed_at')) THEN
        -- Transaction-local and savepoint-aware. The committing statement
        -- re-reads only these run keys after the original row lock wait.
        PERFORM set_config('chainworks.checkpoint_runs',
            (coalesce(nullif(current_setting('chainworks.checkpoint_runs',true),'')::jsonb,
                      '[]'::jsonb) || jsonb_build_array(k))::text,true);
    END IF;
    IF replacement IS NULL THEN
        DELETE FROM public.publication_guards
         WHERE store_id=owner_id AND relation=kind AND identity=k;
    ELSE
        replacement := (actual - ARRAY(SELECT jsonb_object_keys(previous)))||replacement;
        UPDATE public.publication_guards SET facts=replacement
         WHERE store_id=owner_id AND relation=kind AND identity=k RETURNING facts INTO actual;
    END IF;
    IF NOT FOUND OR (replacement IS NOT NULL AND actual IS DISTINCT FROM replacement) THEN
        RAISE EXCEPTION 'execution_record_changed %',kind USING ERRCODE='P0001';
    END IF;
END $$;

CREATE OR REPLACE FUNCTION forge.unconfigured_policy(run_id text) RETURNS jsonb
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT jsonb_build_object('run_id',run_id,'version',0,'rules_json',NULL)
$$;

CREATE OR REPLACE FUNCTION forge.fact(kind text, doc jsonb, columns_ text[]) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE SET search_path=pg_catalog AS $$
DECLARE
    image jsonb;
    raw text;
BEGIN
    IF doc IS NULL THEN RETURN NULL; END IF;
    IF columns_ IS NULL THEN
        image := doc - 'rowid';
    ELSE
        SELECT coalesce(jsonb_object_agg(k,doc->k),'{}'::jsonb) INTO image
          FROM unnest(columns_) AS names(k);
    END IF;
    CASE kind
        WHEN 'runs' THEN
            raw := doc->>'workflow_snapshot_json';
            image := image || jsonb_build_object(
                'context_valid',(raw IS NULL OR forge.valid_json(raw))::int,
                'context_version',CASE WHEN forge.valid_json(raw) THEN
                    raw::jsonb#>'{workflow,review_context_contract_version}' END);
        WHEN 'control_run_snapshots' THEN
            raw := doc->>'workflow_snapshot_json';
            image := image || jsonb_build_object('versioned_api',
                CASE WHEN forge.valid_json(raw) THEN
                    coalesce(raw::jsonb#>>'{workflow,execution,artifact_transport}','')='versioned_api'
                    ELSE false END::int);
        WHEN 'control_agent_executions' THEN
            image := image || jsonb_build_object('lifecycle_status',doc->'status',
                'status',CASE WHEN doc->>'status' IN ('failed','cancelled','interrupted','abandoned','superseded')
                         THEN doc->'status' END);
        WHEN 'control_artifact_source_generation_claims' THEN
            image := image || jsonb_build_object(
                'superseded',CASE WHEN doc->>'claim_state'='superseded' THEN 1 ELSE 0 END,
                'pending_retry',CASE WHEN doc->>'claim_state'='superseded_pending_retry'
                     THEN doc->'superseding_work_item_id' END);
        WHEN 'control_audit_log' THEN
            image := image || jsonb_build_object('audit_order',doc->'rowid');
        WHEN 'control_workflow_conflicts' THEN
            image := image || jsonb_build_object('rowid',doc->'rowid');
        WHEN 'control_review_source_release_admissions' THEN
            image := image || jsonb_build_object('admission_order',doc->'rowid');
        WHEN 'projection_invalidation_log' THEN
            image := (image-'primary_key') || jsonb_build_object('run_id',doc->'primary_key');
        ELSE NULL;
    END CASE;
    RETURN image;
END $$;
