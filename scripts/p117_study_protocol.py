"""Protocol v2 for the P117 editor. Reuse the archived editor, budgets and scoring."""
import collections
import copy
from functools import partial
import hashlib
import json
from unittest.mock import patch

CATEGORIES = ('backlog_items_addressed', 'backlog_items_unresolved',
              'backlog_items_deferred', 'backlog_items_disputed')
WAIT = CATEGORIES[1:3]
VERSION = 'p117_bounded_editor_v2'
PIN = 'muse-glimmer-1.5:30b-nvfp4@sha256:4cf00de1d52460d18f0db1f3af41f2be666c46e95aa6b8f0120d923f9a6b63ab'


def object_schema(fields):
    return {'type': 'object', 'properties': fields, 'required': list(fields),
            'additionalProperties': False}


def grade_schema(rubric):
    if not isinstance(rubric, dict) or not rubric:
        raise ValueError('empty rubric')
    return object_schema({key: object_schema({
        'grade': {'type': 'string', 'enum': ['F', 'P', 'U']},
        'reason': {'type': 'string', 'minLength': 1},
    }) for key in sorted(rubric)})


class Draft:
    """Retain a complete proposal and summary. Never invent or change a disposition."""

    def __init__(self, submit, items):
        self._submit = copy.deepcopy(submit)
        encoded = json.dumps(submit, sort_keys=True, separators=(',', ':')).encode()
        self.identity = hashlib.sha256(encoded).hexdigest()
        coverage = submit['proposal_feedback_coverage']
        actual = collections.Counter(entry if isinstance(entry, str) else entry['id']
                                     for field in CATEGORIES for entry in coverage[field])
        known = {item['id'] for item in items}
        if len(known) != len(items) or set(actual) - known or any(n != 1 for n in actual.values()):
            raise ValueError('ambiguous draft requires a new submission')
        self.required = {item['id']: list(WAIT if item.get('status') == 'external_hold' else CATEGORIES)
                         for item in items if item['id'] not in actual}

    def schema(self):
        return object_schema({
            'action': {'type': 'string', 'enum': ['correct_coverage']},
            'draft': {'type': 'string', 'enum': [self.identity]},
            'dispositions': object_schema({k: {'type': 'string', 'enum': options}
                                           for k, options in self.required.items()}),
        })

    def correct(self, action):
        choices = action.get('dispositions')
        if (not self.required or action.keys() != self.schema()['properties'].keys()
                or action.get('action') != 'correct_coverage' or action.get('draft') != self.identity
                or not isinstance(choices, dict) or choices.keys() != self.required.keys()
                or any(choice not in self.required[key] for key, choice in choices.items())):
            raise ValueError('expected an explicit disposition for every missing ID of this draft')
        updated = copy.deepcopy(self._submit)
        for key, field in choices.items():
            updated['proposal_feedback_coverage'][field].append(key)
        return updated


def formatted(study, schema, function, *args):
    """Constrain wire shape only. The caller still validates the complete decoded response."""
    local = study.local

    def send(path, body=None):
        if path == '/api/chat':
            body = {**body, 'format': schema(body['messages'])}
        return local(path, body)

    with patch.object(study, 'local', send):
        return function(*args)


def grade(study, original, *args):
    def schema(messages):
        return grade_schema(json.loads(messages[-1]['content'])['rubric'])
    return formatted(study, schema, original, *args)


def author(study, values, read, row, folder, editor, review):
    base = json.loads(values['base'])
    items = json.loads(values['backlog'])['items']
    evidence = json.loads(values['evidence'])
    by_ref = {}
    for records in evidence.values():
        for record in records:
            ref = record['ref']
            study.require(ref not in by_ref or record == by_ref[ref], 'conflicting evidence')
            by_ref[ref] = record
    study.require(tuple(editor.CATEGORIES) == CATEGORIES, 'coverage schema changed')
    compact = study.compact
    requested = [item['id'] for item in items]
    waits = [item['id'] for item in items if item.get('status') == 'external_hold']
    instructions = (
        'Submit only the patch and its summary and coverage. Keep patches concise and concrete. '
        'Use the supplied evidence directly or request additional evidence by exact ref. '
        'Address every must-cover constraint in the operative sections. Preserve unrelated text. '
        'Classify each current ID once in the four coverage arrays. For external holds choose '
        'backlog_items_deferred or backlog_items_unresolved, even when no proposal edit is needed. '
        'Mentioning a hold in notes alone is insufficient. Use one JSON action.')
    packet = dict(inputs={k: values[k] for k in study.KEYS[:-1]},
                  available_evidence=sorted(by_ref), selected_evidence=evidence,
                  current_ids=requested, external_holds=waits)
    initial = [dict(role='system', content=editor.RULES+'\n'+instructions),
               dict(role='user', content='source_review_pass_id = '+review+'\n'+compact(packet))]
    row['initial_prompt_sha256'] = study.digest(compact(initial))
    messages = list(initial)
    draft = None
    regenerating = False
    for _ in range(5):
        if draft:
            text = formatted(study, lambda _: draft.schema(), study.answer,
                             messages, row['calls'], folder)
        else:
            text = study.answer(messages, row['calls'], folder)
        call = row['calls'][-1]
        submitted = None
        try:
            study.require(0 < call['prompt_eval_count'] < study.BUDGET['num_ctx'] - 100
                          and call['done_reason'] == 'stop', 'response reached a context or output limit')
            action = json.loads(text, object_pairs_hook=study.unique)
            study.require(isinstance(action, dict), 'one JSON object required')
            call['action'] = action.get('action')
            if draft:
                submitted = draft.correct(action)
                call['retained_draft_sha256'] = draft.identity
            elif action.get('action') == 'read_evidence':
                refs = action['refs']
                study.require(isinstance(refs, list) and 1 <= len(refs) <= 12
                              and all(k in by_ref for k in refs), 'unknown evidence links')
            else:
                submitted = action
            if submitted is not None:
                result = study.validate(submitted, editor, base, review, items)
        except (KeyError, ValueError, TypeError, IndexError, AttributeError) as err:
            call['rejected'] = str(err)[:256]
            # A correction cannot touch edits or change any classified item. All other
            # errors require another full answer. No extra author calls are granted.
            if submitted is not None:
                draft = None
                if str(err).startswith('each current ID must occur exactly once, correct:'):
                    try:
                        draft = Draft(submitted, items)
                    except (KeyError, ValueError, TypeError):
                        pass
            observation = 'Editor rejected this action. '+str(err)[:500]
            if draft:
                observation += ('\nYour patch and summary are retained. Classify just the missing IDs. '
                                'Return correct_coverage with this draft and your dispositions. ' +
                                compact(dict(draft=draft.identity, choices=draft.required)))
            else:
                observation += '\nReturn a concise corrected submission against the same source.'
        else:
            if submitted is None:
                actual = json.loads(read(['evidence'])['evidence'])
                observation = 'Evidence: '+compact([r for records in actual.values()
                                                    for r in records if r['ref'] in refs])
            else:
                if not regenerating:
                    accepted = compact(submitted)
                    regenerate = row['arm'] == 'regenerate'
                    row['recovery'] = dict(cut='after editor validation before publication',
                                           ack_dropped=True, digest=study.digest(accepted),
                                           completed=False, method='regenerate' if regenerate else 'retained')
                    recovered = read(study.KEYS)
                    study.require(values == recovered, 'frozen inputs changed')
                    if regenerate:
                        regenerating = True
                        draft = None
                        messages = list(initial)
                        continue
                    restored = json.loads(accepted, object_pairs_hook=study.unique)
                    study.require(study.digest(compact(restored)) == row['recovery']['digest'],
                                  'retained draft changed')
                    study.require(result == study.validate(restored, editor, json.loads(recovered['base']),
                                                          review, items), 'unstable replay')
                row['recovery']['completed'] = True
                row['coverage_count'] = len(items)
                return result
        messages.extend([dict(role='assistant', content=text), dict(role='user', content=observation)])
    raise study.Exhausted('five-turn author budget exhausted')


def execute(study):
    # Override the historical driver's model in memory, including the masked grader.
    tag, digest = PIN.split('@')
    with patch.multiple(study, PIN=PIN, TARGET=tag, DIGEST=digest), \
            patch.object(study, 'author', partial(author, study)), \
            patch.object(study, 'blind', partial(grade, study, study.blind)):
        return study.main()
