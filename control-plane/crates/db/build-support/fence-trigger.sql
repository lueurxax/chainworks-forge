CREATE TRIGGER {name}
BEFORE {event} ON {table}
WHEN EXISTS (SELECT 1 FROM run_execution_fences)
BEGIN
    SELECT CASE (SELECT f.disposition FROM run_execution_fences f
{predicate}
        ORDER BY f.disposition LIMIT 1)
      WHEN 'historical' THEN RAISE(ABORT,'source_continued')
      WHEN 'reserved' THEN RAISE(ABORT,'continuation_in_progress') END;
END;
