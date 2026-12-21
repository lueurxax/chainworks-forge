-- Derived, disposable index; accepted scope/decision tables remain authority.
CREATE TABLE review_storage_accepted_items (
 run_id TEXT NOT NULL REFERENCES runs(id),
 source_review_pass_id TEXT NOT NULL,
 review_pass_id TEXT NOT NULL,
 proposal_generation INTEGER NOT NULL,
 item_id TEXT NOT NULL,
 item_revision INTEGER NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('verified','open','unverified')),
 item_json TEXT NOT NULL,
 sources_json TEXT NOT NULL,
 PRIMARY KEY(run_id,source_review_pass_id,review_pass_id,item_id,item_revision)
) WITHOUT ROWID;
CREATE INDEX review_storage_accepted_scope ON review_storage_accepted_items(run_id,source_review_pass_id,review_pass_id,proposal_generation,status,item_id,item_revision);
CREATE INDEX review_storage_accepted_pass ON review_storage_accepted_items(run_id,review_pass_id,proposal_generation,status,source_review_pass_id,item_id,item_revision);
CREATE INDEX review_storage_accepted_generation ON review_storage_accepted_items(run_id,proposal_generation,status,source_review_pass_id,review_pass_id,item_id,item_revision);
CREATE INDEX review_storage_accepted_status ON review_storage_accepted_items(run_id,status,source_review_pass_id,review_pass_id,item_id,item_revision);
-- Backfill only accepted plans. Source references in each item and its accepted
-- decisions are validated by the owning repositories before being persisted.
INSERT INTO review_storage_accepted_items
SELECT p.run_id,p.source_review_pass_id,p.review_pass_id,p.proposal_generation,
 json_extract(i.value,'$.item_id'),json_extract(i.value,'$.item_revision'),
 COALESCE((SELECT e.status FROM review_item_events e WHERE e.run_id=p.run_id AND e.source_review_pass_id=p.source_review_pass_id AND e.review_pass_id=p.review_pass_id AND e.item_id=json_extract(i.value,'$.item_id') AND e.item_revision=json_extract(i.value,'$.item_revision') ORDER BY e.event_id DESC LIMIT 1),'unverified'),
 i.value,
 (SELECT json_group_array(json(source_json)) FROM (
   SELECT json_extract(p.payload_json,'$.reviewed_proposal') AS source_json
   UNION SELECT t.value FROM json_tree(i.value) t WHERE t.type='object' AND json_type(t.value,'$.source_sha256')='text' AND json_type(t.value,'$.producing_generation')='integer' AND json_type(t.value,'$.name')='text' AND json_type(t.value,'$.run_id')='text'
   UNION SELECT d.publication_json FROM review_decision_heads h JOIN review_item_decisions d USING(run_id,issuer_key,decision_id) WHERE h.run_id=p.run_id AND h.source_review_pass_id=p.source_review_pass_id AND h.review_pass_id=p.review_pass_id AND h.item_id=json_extract(i.value,'$.item_id') AND h.item_revision=json_extract(i.value,'$.item_revision')
   UNION SELECT t.value FROM review_decision_heads h JOIN review_item_decisions d USING(run_id,issuer_key,decision_id),json_tree(d.payload_json) t WHERE h.run_id=p.run_id AND h.source_review_pass_id=p.source_review_pass_id AND h.review_pass_id=p.review_pass_id AND h.item_id=json_extract(i.value,'$.item_id') AND h.item_revision=json_extract(i.value,'$.item_revision') AND t.type='object' AND json_type(t.value,'$.source_sha256')='text' AND json_type(t.value,'$.producing_generation')='integer' AND json_type(t.value,'$.name')='text' AND json_type(t.value,'$.run_id')='text'
 ))
FROM review_scope_plans p,json_each(p.payload_json,'$.items') i;
-- Aggregate heads inherit only exact current-at-acceptance reviewer authority.
-- A later historical decision may replace its old CAS head but cannot change
-- this frozen accepted aggregate's status or source dependencies.
UPDATE review_storage_accepted_items AS a SET
 status=COALESCE((SELECT e.status FROM review_item_events e JOIN review_item_decisions d USING(run_id,issuer_key,decision_id)
   WHERE e.run_id=a.run_id AND e.source_review_pass_id=a.source_review_pass_id AND e.review_pass_id=substr(a.review_pass_id,10)
     AND e.item_id=a.item_id AND e.item_revision=a.item_revision AND json_extract(d.receipt_json,'$.is_current_revision')=1 ORDER BY e.event_id DESC LIMIT 1),'unverified'),
 sources_json=(WITH ranked AS (
   SELECT d.payload_json,d.publication_json,ROW_NUMBER() OVER(PARTITION BY d.issuer_key ORDER BY e.event_id DESC) AS position
   FROM review_item_decisions d JOIN review_item_events e USING(run_id,issuer_key,decision_id)
   WHERE d.run_id=a.run_id AND d.source_review_pass_id=a.source_review_pass_id AND d.review_pass_id=substr(a.review_pass_id,10)
     AND d.item_id=a.item_id AND d.item_revision=a.item_revision AND json_extract(d.receipt_json,'$.is_current_revision')=1
 ) SELECT json_group_array(json(source_json)) FROM (
   SELECT value AS source_json FROM json_each(a.sources_json)
   UNION SELECT publication_json FROM ranked WHERE position=1
   UNION SELECT t.value FROM ranked,json_tree(ranked.payload_json) t WHERE position=1 AND t.type='object' AND json_type(t.value,'$.source_sha256')='text' AND json_type(t.value,'$.producing_generation')='integer' AND json_type(t.value,'$.name')='text' AND json_type(t.value,'$.run_id')='text'
 ))
 WHERE a.review_pass_id LIKE 'accepted:%' AND substr(a.review_pass_id,10)<>a.source_review_pass_id AND EXISTS (
   SELECT 1 FROM review_scope_plans p JOIN review_scope_plans aggregate
   ON aggregate.run_id=p.run_id AND aggregate.source_review_pass_id=p.source_review_pass_id
   WHERE p.run_id=a.run_id AND p.source_review_pass_id=a.source_review_pass_id AND p.review_pass_id=substr(a.review_pass_id,10)
     AND aggregate.review_pass_id=a.review_pass_id AND p.proposal_generation=a.proposal_generation
     AND json_extract(p.payload_json,'$.reviewed_proposal')=json_extract(aggregate.payload_json,'$.reviewed_proposal')
     AND EXISTS(SELECT 1 FROM json_each(p.payload_json,'$.items') i WHERE json_extract(i.value,'$.item_id')=a.item_id AND json_extract(i.value,'$.item_revision')=a.item_revision)
 );
