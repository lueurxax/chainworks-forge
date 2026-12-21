-- Commands use their original PostgreSQL transaction. The policy writer
-- also pins the precise frontier token and replaces the decision and its
-- compact release grant together. It cannot consume a journal or dispatch.
CREATE OR REPLACE FUNCTION public.commit_execution(
    p_store TEXT, p_binding TEXT, p_from BIGINT, p_token TEXT, p_rows JSONB
) RETURNS BIGINT LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog AS $$
DECLARE
    seq bigint;
    stamp text;
    edit jsonb;
    old_record jsonb;
    new_record jsonb;
    control jsonb := p_rows -> -1 -> 4;
    id text := control ->> 'identity';
    kind text := control ->> 'relation';
    expected text;
    n int := jsonb_array_length(p_rows);
    i int := 0;
BEGIN
    IF current_setting('synchronous_commit') <> 'on' OR pg_is_in_recovery()
       OR current_setting('chainworks.store_id') IS DISTINCT FROM p_store
       OR id IS NULL OR id='' OR n IS NULL OR n NOT IN (1,2)
       OR kind IS NULL OR kind NOT IN ('control_review_source_access_policies',
                                        'control_review_storage_admission') THEN
        RAISE EXCEPTION 'invalid_policy_commit';
    END IF;
    PERFORM pg_advisory_xact_lock_shared(hashtextextended(p_store,0));
    SELECT f.applied_seq,f.token INTO STRICT seq,stamp
      FROM public.execution_frontiers f JOIN public.session_stores s USING(store_id)
     WHERE f.store_id=p_store AND s.import_sha256=p_binding FOR UPDATE OF f;
    IF seq IS DISTINCT FROM p_from OR stamp IS DISTINCT FROM p_token THEN
        RAISE EXCEPTION 'control_frontier_diverged';
    END IF;

    FOR edit IN SELECT value FROM jsonb_array_elements(p_rows) LOOP
        i := i+1;
        old_record := nullif(edit->3,'null'::jsonb);
        new_record := nullif(edit->4,'null'::jsonb);
        expected := CASE WHEN i=n THEN kind ELSE substr(kind,9) END;
        IF jsonb_array_length(edit)<>5 OR edit->>2 IS DISTINCT FROM 'publication_guards'
           OR (edit->>0)::bigint IS DISTINCT FROM seq+1
           OR length(edit->>1) IS DISTINCT FROM 32
           OR (old_record IS NULL AND new_record IS NULL)
           OR (old_record IS NOT NULL AND (old_record->>'relation' IS DISTINCT FROM expected
                OR old_record->>'identity' IS DISTINCT FROM id))
           OR (new_record IS NOT NULL AND (new_record->>'relation' IS DISTINCT FROM expected
                OR new_record->>'identity' IS DISTINCT FROM id
                OR jsonb_typeof(new_record->'facts') IS DISTINCT FROM 'object')) THEN
            RAISE EXCEPTION 'invalid_policy_change';
        END IF;
        IF new_record IS NOT NULL AND
           new_record <> jsonb_build_object('relation',expected,'identity',id,'facts',new_record->'facts')
        THEN RAISE EXCEPTION 'execution_after_image_invalid'; END IF;
        IF old_record IS NOT NULL THEN
            DELETE FROM public.publication_guards g
            WHERE g.store_id=p_store AND g.identity=id AND g.relation=expected
              AND to_jsonb(g)-'store_id'=old_record;
            IF NOT FOUND THEN RAISE EXCEPTION 'execution_precondition_failed'; END IF;
        END IF;
        IF new_record IS NOT NULL THEN
            INSERT INTO public.publication_guards(store_id,relation,identity,facts)
            VALUES (p_store,expected,id,new_record->'facts');
        END IF;
        seq := seq+1;
        stamp := edit->>1;
    END LOOP;

    IF kind='control_review_source_access_policies' THEN
        IF n<>2 OR control->'facts'->>'run_id' IS DISTINCT FROM id
           OR (control->'facts'->>'version')::bigint IS DISTINCT FROM
                ((p_rows->0->3->'facts'->>'version')::bigint+1)
           OR ((control->'facts') - 'updated_at') IS DISTINCT FROM (p_rows->0->4->'facts') THEN
            RAISE EXCEPTION 'policy_version_changed';
        END IF;
    ELSE
        IF id<>'1' OR control->'facts'->>'singleton' IS DISTINCT FROM '1'
           OR (control->'facts'->>'revision')::bigint IS DISTINCT FROM
                ((old_record->'facts'->>'revision')::bigint+1)
           OR control->'facts'->>'search_enabled' IS NULL
           OR control->'facts'->>'search_enabled' NOT IN ('0','1')
           OR (SELECT g.facts FROM public.publication_guards g
                WHERE g.store_id=p_store AND g.identity=id AND g.relation='review_storage_admission')
                IS DISTINCT FROM (CASE WHEN control->'facts'->>'search_enabled'='1'
                    THEN jsonb_build_object('singleton',1,'revision',control->'facts'->'revision','search_enabled',1)
                END) THEN
            RAISE EXCEPTION 'admission_grant_mismatch';
        END IF;
    END IF;
    UPDATE public.execution_frontiers SET applied_seq=seq,token=stamp WHERE store_id=p_store;
    RETURN seq;
END;
$$;
REVOKE ALL ON FUNCTION public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB) FROM PUBLIC;
