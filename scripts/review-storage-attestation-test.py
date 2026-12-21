#!/usr/bin/env python3
"""Exercise external-resource ownership using an in-memory Docker command boundary."""
import json
from pathlib import Path
import runpy
import tempfile
import unittest

OWNER = runpy.run_path(str(Path(__file__).with_name('review-storage-attestation.py')))
LABEL, IMAGE = OWNER['LABEL'], OWNER['IMAGE']
JOB, NAME, CID = 'c' * 32, 'chainworks-review-storage-' + 'e' * 12, 'a' * 64


class Fixtures:
    def __init__(self):
        self.rows = {}
        self.removed = []

    def start(self, *args):
        assert args[1:3] == ('--label', f'{LABEL}={JOB}')
        self.rows[CID] = {'Id': CID, 'Name': '/' + NAME,
                          'Config': {'Image': IMAGE, 'Labels': {LABEL: JOB}}}
        return CID

    def cli(self, cmd, **opts):
        self.assert_quick(opts)
        if cmd[1] == 'ps':
            assert cmd[2:] == ['-aq', '--no-trunc', '--filter', f'label={LABEL}={JOB}']
            return '\n'.join(cid for cid, row in self.rows.items() if row['Config']['Labels'][LABEL] == JOB)
        if cmd[1] == 'inspect':
            assert cmd[2:4] == ['--type', 'container']
            return json.dumps([self.rows[cmd[-1]]])
        assert cmd[1:3] == ['rm', '--force']
        self.removed.append(cmd[-1])
        del self.rows[cmd[-1]]
        return cmd[-1]

    @staticmethod
    def assert_quick(opts):
        assert 0 < opts['timeout'] <= 10


class AttestationFixtureTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.fixtures = Fixtures()
        self.args = ('run', '--name', NAME, IMAGE)

    def test_only_created_id_binding_is_removed_and_sibling_survives(self):
        OWNER['start_fixture'](self.fixtures.start, self.args, self.directory, JOB)
        sibling = 'b' * 64
        self.fixtures.rows[sibling] = {'Id': sibling, 'Name': '/other',
                                       'Config': {'Image': IMAGE, 'Labels': {LABEL: 'another job'}}}
        OWNER['drain_containers'](self.directory, JOB, self.fixtures.cli)
        self.assertEqual(self.fixtures.removed, [CID])
        self.assertIn(sibling, self.fixtures.rows)

    def test_mismatching_image_does_not_authorize_removal(self):
        OWNER['start_fixture'](self.fixtures.start, self.args, self.directory, JOB)
        self.fixtures.rows[CID]['Config']['Image'] = 'another-image'
        with self.assertRaisesRegex(RuntimeError, 'unconfirmed container ownership'):
            OWNER['drain_containers'](self.directory, JOB, self.fixtures.cli)
        self.assertEqual(self.fixtures.removed, [])

    def test_uncertain_create_with_no_visible_id_holds(self):
        def interrupted(*args):
            raise InterruptedError
        with self.assertRaises(InterruptedError):
            OWNER['start_fixture'](interrupted, self.args, self.directory, JOB)
        with self.assertRaisesRegex(RuntimeError, 'container cleanup unconfirmed'):
            OWNER['drain_containers'](self.directory, JOB, self.fixtures.cli)

    def test_confirmed_auto_removed_container_needs_no_stop(self):
        OWNER['start_fixture'](self.fixtures.start, self.args, self.directory, JOB)
        self.fixtures.rows.clear()
        OWNER['drain_containers'](self.directory, JOB, self.fixtures.cli)
        self.assertEqual(self.fixtures.removed, [])


if __name__ == '__main__':
    unittest.main()
