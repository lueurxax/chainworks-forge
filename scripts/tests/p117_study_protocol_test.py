"""The registered editor may retain a rejected draft. Only its author chooses a disposition."""
import json
from pathlib import Path
import subprocess
import sys
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import p117_study_protocol as protocol


class DraftTests(unittest.TestCase):
    def setUp(self):
        self.items = [{'id': 'first'}, {'id': 'pending', 'status': 'external_hold'}]
        self.submit = dict(action='submit', proposal_edits=[dict(op='replace', value='kept')],
                           proposal_revision_summary={'summary': 'fixed'},
                           proposal_feedback_coverage={key: [] for key in protocol.CATEGORIES})
        self.coverage = self.submit['proposal_feedback_coverage']
        self.coverage['notes'] = 'pending external hold'
        self.coverage['backlog_items_addressed'] = ['first']
        self.draft = protocol.Draft(self.submit, self.items)
        self.action = dict(action='correct_coverage', draft=self.draft.identity,
                           dispositions={'pending': 'backlog_items_deferred'})

    def test_notes_are_not_a_disposition(self):
        self.assertEqual(self.draft.required, {'pending': list(protocol.WAIT)})
        fixed = self.draft.correct(self.action)
        self.assertEqual(fixed['proposal_feedback_coverage']['backlog_items_deferred'], ['pending'])
        self.assertEqual(self.coverage['backlog_items_deferred'], [])
        self.assertEqual(fixed['proposal_edits'], self.submit['proposal_edits'])
        self.assertEqual(fixed['proposal_revision_summary'], self.submit['proposal_revision_summary'])
        self.assertFalse(protocol.Draft(fixed, self.items).required)

    def test_no_default_choice_or_stale_repair(self):
        for changes in (dict(dispositions={}), dict(draft='old'),
                        dict(dispositions={'pending':'backlog_items_addressed'}),
                        dict(dispositions={'first':'backlog_items_deferred'}),
                        dict(proposal_edits=[])):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.draft.correct({**self.action, **changes})

    def test_no_silent_removal_of_duplicate_or_rich_entries(self):
        self.coverage['backlog_items_disputed'] = ['first']
        with self.assertRaises(ValueError):
            protocol.Draft(self.submit, self.items)

    def test_wait_may_be_unresolved(self):
        fixed = self.draft.correct({**self.action, 'dispositions': {'pending': 'backlog_items_unresolved'}})
        self.assertEqual(fixed['proposal_feedback_coverage']['backlog_items_unresolved'], ['pending'])

    def test_assessment_schema_is_bound_to_the_actual_rubric(self):
        spec = protocol.grade_schema({'x':{},'y':{}})
        self.assertEqual(set(spec['required']), {'x','y'})
        self.assertFalse(spec['additionalProperties'])
        for item in spec['properties'].values():
            self.assertEqual(item['type'], 'object')
            self.assertEqual(set(item['required']), {'grade','reason'})
            self.assertEqual(item['properties']['grade']['enum'], ['F','P','U'])
            self.assertEqual(item['properties']['reason']['minLength'], 1)
        with self.assertRaises(ValueError):
            protocol.grade_schema({})


class StudyTests(unittest.TestCase):
    def test_the_study_finds_its_drivers(self):
        # A fresh interpreter, because the study puts its drivers first on sys.path.
        load = f'import sys; sys.path.insert(0, {str(SCRIPTS)!r}); import p117_study; p117_study.load()'
        done = subprocess.run([sys.executable, '-E', '-B', '-c', load], cwd=SCRIPTS.parent,
                              capture_output=True, text=True, timeout=60)
        self.assertEqual(done.returncode, 0, done.stderr)


if __name__ == '__main__':
    unittest.main()
