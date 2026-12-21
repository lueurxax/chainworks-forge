-- The command writer has already locked this queue row and checked OLD.
-- Persist one receipt in the same transaction. The canonical completion
-- timestamp lives only in that receipt, just as on native settlement.
IF TG_OP = 'INSERT' AND NEW.status IN ('completed','completion_pending') THEN
    RAISE EXCEPTION 'completion_requires_claim';
ELSIF TG_OP = 'DELETE' THEN
    IF EXISTS (SELECT 1 FROM public.work_item_completions
                WHERE store_id=v_store AND work_item_id=OLD.id) THEN
        RAISE EXCEPTION 'completion_history_required';
    END IF;
ELSIF TG_OP = 'UPDATE' THEN
    IF NEW.status='completion_pending' OR OLD.status='completion_pending' THEN
        RAISE EXCEPTION 'invalid_completion_state';
    END IF;
    IF OLD.status='completed' AND (
        NEW.status<>'completed' OR NEW.completed_at IS NOT NULL OR
        (NEW.run_id, NEW.stage_id, NEW.attempt_count, NEW.payload_json)
           IS DISTINCT FROM (OLD.run_id, OLD.stage_id, OLD.attempt_count, OLD.payload_json)
    ) THEN
        RAISE EXCEPTION 'immutable_completion';
    END IF;
    IF NEW.status='completed' AND OLD.status<>'completed' THEN
        IF OLD.status NOT IN ('running','pending') OR NEW.completed_at IS NULL
            OR (NEW.run_id, NEW.stage_id, NEW.attempt_count, NEW.payload_json)
               IS DISTINCT FROM (OLD.run_id, OLD.stage_id, OLD.attempt_count, OLD.payload_json)
        THEN
            RAISE EXCEPTION 'completion_claim_changed';
        END IF;
        INSERT INTO public.work_item_completions
            (store_id,work_item_id,attempt_count,kind,run_id,stage_id,
             agent_execution_id,completed_at,receipt_id)
        SELECT v_store,NEW.id,NEW.attempt_count,NEW.kind,NEW.run_id,NEW.stage_id,
               agent,NEW.completed_at,left(encode(sha256(convert_to(
                   CASE WHEN NEW.kind='advance_run' THEN
                     array_to_json(ARRAY[to_jsonb(NEW.kind),to_jsonb(NEW.id),
                         to_jsonb(NEW.attempt_count),to_jsonb(NEW.completed_at)])::text
                   ELSE
                     array_to_json(ARRAY[to_jsonb(NEW.kind),to_jsonb(NEW.id),
                         to_jsonb(NEW.attempt_count),to_jsonb(NEW.run_id),
                         to_jsonb(NEW.stage_id),to_jsonb(agent),to_jsonb(NEW.completed_at)])::text
                   END,'UTF8')),'hex'),32)
          FROM (SELECT CASE WHEN NEW.kind='invoke_agent' AND forge.valid_json(NEW.payload_json)
                     THEN forge.field(NEW.payload_json,'$.p058_claimed.agent_execution_id')
                     END AS agent) AS claimed;
        NEW.completed_at:=NULL;
    END IF;
END IF;
