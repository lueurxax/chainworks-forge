"""The prototype's three-output publication check, run inside each authority."""

import hashlib
import json


OUTPUTS = ('proposal_current','proposal_revision_summary.json','proposal_feedback_coverage.json')
DISPOSITIONS = ('backlog_items_addressed','backlog_items_unresolved','backlog_items_deferred','backlog_items_disputed')


class InvalidBundle(ValueError):
    pass


def validate(inputs, draft, source_receipt, base_version, parts):
    try:
        return validate_fields(inputs, draft, source_receipt, base_version, parts)
    except (KeyError, TypeError, json.JSONDecodeError, UnicodeDecodeError) as err:
        raise InvalidBundle('malformed_bundle:' + str(err)) from err


def validate_fields(inputs, draft, source_receipt, base_version, parts):
    if set(parts) != set(OUTPUTS):
        raise InvalidBundle('incomplete_output_bundle')
    binding = json.loads(inputs['binding.json'])
    recovery = json.loads(draft['recovery.json'])
    if recovery['source_id'] != source_receipt['id'] or recovery['base_version'] != base_version:
        raise InvalidBundle('wrong_draft_base')
    if hashlib.sha256(draft['rejected-submit.json']).hexdigest() != recovery['rejected_sha256']:
        raise InvalidBundle('wrong_retained_payload')
    proposal, summary, coverage = (json.loads(parts[name]) for name in OUTPUTS)
    revision = proposal['proposal_revision_id']
    if not revision or any(doc['proposal_revision_id'] != revision or doc['source_review_pass_id'] != binding['review_pass']
                           for doc in (proposal,summary,coverage)):
        raise InvalidBundle('wrong_revision_or_review_pass')
    backlog = json.loads(inputs['score_lift_backlog'])
    rows = backlog['items']
    if backlog['review_pass_id'] != binding['review_pass'] or rows != json.loads(inputs['stage-open-items.json']):
        raise InvalidBundle('backlog_version_or_current_items_mismatch')
    by_id = {}
    for bucket in DISPOSITIONS:
        if not isinstance(coverage[bucket],list):
            raise InvalidBundle('wrong_disposition_type:' + bucket)
        for item in coverage[bucket]:
            key = item if isinstance(item,str) else item['id']
            if key in by_id:
                raise InvalidBundle('duplicate_coverage:' + key)
            by_id[key] = bucket
    current = {row['id'] for row in rows}
    if current != set(by_id):
        raise InvalidBundle('coverage_mismatch:' + ','.join(sorted(current.symmetric_difference(by_id))))
    holds = {row['id']:by_id[row['id']] for row in rows if row.get('status') == 'external_hold'}
    if any(v not in ('backlog_items_deferred','backlog_items_unresolved') for v in holds.values()):
        raise InvalidBundle('external_hold_claimed_complete')
    evidence = json.loads(inputs['stage-open-evidence.json'])
    required = binding['mandatory']
    if any(key not in by_id or not evidence.get(key) for key in required):
        raise InvalidBundle('mandatory_id_or_evidence_missing')
    return {'revision':revision, 'review_pass':binding['review_pass'], 'dispositions':by_id,
            'mandatory':required, 'holds':holds}
