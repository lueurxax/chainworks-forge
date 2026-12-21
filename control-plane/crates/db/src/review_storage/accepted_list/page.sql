-- PostgreSQL's C collation matches the binary order used by existing cursors.
-- Select the bounded membership page before fetching any canonical bodies.
WITH page AS MATERIALIZED (
    SELECT identity, facts, (facts->>'source_review_pass_id') COLLATE "C" AS scope,
           (facts->>'review_pass_id') COLLATE "C" AS pass,
           (facts->>'item_id') COLLATE "C" AS item,
           (facts->>'item_revision')::bigint AS revision
    FROM public.publication_guards
    WHERE store_id=$1 AND relation='control_review_storage_accepted_items'
      AND facts->>'run_id'=$2
      AND ($3::text IS NULL OR facts->>'source_review_pass_id'=$3)
      AND ($4::text IS NULL OR facts->>'review_pass_id'=$4)
      AND ($5::bigint IS NULL OR (facts->>'proposal_generation')::bigint=$5)
      AND ($6::text IS NULL OR facts->>'status'=$6)
      AND ($7::text IS NULL OR (
          (facts->>'source_review_pass_id') COLLATE "C", (facts->>'review_pass_id') COLLATE "C",
          (facts->>'item_id') COLLATE "C", (facts->>'item_revision')::bigint
      ) > ($7,$8::text,$9::text,$10::bigint))
    ORDER BY scope,pass,item,revision LIMIT 128
)
SELECT a.scope,a.pass,a.item,a.revision,a.identity AS membership_key,
       a.facts->>'status' AS status,(a.facts->>'proposal_generation')::bigint AS generation,
       a.facts->>'sources_json' AS sources,a.facts->>'normalization_error' AS held,
       a.facts->>'revision_sha256' AS digest, a.facts->>'legacy_item_json' AS legacy,
       r.facts->>'payload_json' AS body, r.identity AS revision_key
FROM page a
LEFT JOIN public.publication_guards r
    ON r.store_id=$1 AND r.relation='control_review_item_revisions'
   AND r.facts->>'run_id'=$2 AND (r.facts->>'source_review_pass_id') COLLATE "C"=a.scope
   AND (r.facts->>'item_id') COLLATE "C"=a.item AND (r.facts->>'item_revision')::bigint=a.revision
ORDER BY a.scope,a.pass,a.item,a.revision
