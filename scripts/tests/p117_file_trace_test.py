"""The trace auditor must catch exchanges, unknown paths and lost events."""
from pathlib import Path
import signal
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import p117_file_trace as trace

ROOT = '/private/tmp/lab'
RUN = ROOT + '/workspaces/case/.chainworks/runs/3ebb7bfd-200f-4b5a-bb09-bda6bf96c770'
LAUNCHER, DAEMON, AGENT = 10, 11, 12


class Stream:
    def __init__(self):
        self.rows, self.number, self.kinds = [], 40, {'lookup': 7}
        self.add('lookup', LAUNCHER, ROOT + '/settle/p117-barrier')
        self.add('fork', LAUNCHER, child=DAEMON)
        self.add('fork', DAEMON, child=AGENT)

    def add(self, kind, pid, *paths, directory=False, child=None):
        self.kinds[kind] = self.kinds.get(kind, -1) + 1
        self.rows.append([self.number, self.kinds[kind], kind, pid, child,
                          [[p, None if kind == 'lookup' else directory] for p in paths]])
        self.number += 1

    def result(self):
        for pid in (AGENT, DAEMON, LAUNCHER):
            self.add('exit', pid)
        return trace.audit(self.rows, ROOT, DAEMON)


def api():
    stream = Stream()
    for path in (RUN, RUN + '/artifacts'):
        stream.add('lookup', DAEMON, path)
        stream.add('create', DAEMON, path, directory=True)
        stream.add('stat', DAEMON, path, directory=True)
    stream.add('open', DAEMON, ROOT + '/workspaces/case/examples/agents/agents.yaml')
    stream.add('write', DAEMON, ROOT + '/tmp/chainworks-test-app-support/execution/x/objects/a')
    stream.add('create', AGENT, ROOT + '/tmp/private-prompt-1.txt')
    return stream


class FileTrace(unittest.TestCase):
    def test_empty_layout_and_registered_paths_are_not_an_exchange(self):
        result = api().result()
        self.assertEqual((result['gaps'], result['findings'], result['all_processes_exited']), (0, [], True))
        verdict = trace.judge('clean', 'api', [dict(result, exit=0, unparsed=0)])
        self.assertTrue(verdict['expected'] and verdict['lossless'] and not verdict['file_exchange_observed'])

    def test_every_way_to_exchange_a_file_is_caught(self):
        for kind in ('lookup', 'stat', 'open', 'create', 'write', 'rename', 'unlink', 'clone', 'access'):
            for path in (RUN + '/proposals/current/proposal.md', RUN + '/context/idea.md', RUN + '/state/x.json',
                         ROOT + '/workspaces/case/.chainworks/input-snapshots/a'):
                stream = api()
                stream.add(kind, AGENT, path)
                result = stream.result()
                self.assertIn('intermediate workflow file', [f[0] for f in result['findings']], (kind, path))
                self.assertFalse(trace.judge('clean', 'api', [dict(result, exit=0, unparsed=0)])['expected'])

    def test_a_file_named_like_the_layout_or_a_listing_is_not_layout(self):
        stream = api()
        stream.add('create', DAEMON, RUN + '/context', directory=False)
        self.assertEqual(stream.result()['findings'][0][0], 'intermediate workflow file')
        stream = api()
        stream.add('readdir', AGENT, RUN + '/artifacts', directory=True)
        self.assertEqual(stream.result()['findings'], [['used run layout', 'readdir', RUN[len(ROOT)+1:] + '/artifacts']])

    def test_scratch_transfer_and_outside_write_need_a_registered_purpose(self):
        for path, label in ((ROOT + '/tmp/handoff.json', 'unclassified'),
                            (ROOT + '/workspaces/case/handoff.json', 'unclassified'),
                            ('/private/tmp/shared/handoff.json', 'write outside the private root')):
            stream = api()
            stream.add('rename', AGENT, path)
            self.assertEqual([f[0] for f in stream.result()['findings']], [label])
        stream = api()
        stream.add('open', AGENT, '/usr/lib/dyld')
        self.assertEqual(stream.result()['findings'], [])

    def test_loss_unknown_process_and_missing_exit_fail(self):
        for index in range(3, len(api().rows)):
            for column in (0, 1):
                stream = api()
                kind = stream.rows[index][2]
                if column and kind not in [r[2] for r in stream.rows[:index]]:
                    continue
                stream.rows[index][column] += 5
                self.assertGreater(stream.result()['gaps'], 0)
        stream = api()
        stream.add('open', 99, '/usr/lib/dyld')
        self.assertEqual(stream.result()['findings'][0][0], 'process outside the tree')
        stream = api()
        stream.add('fork', DAEMON, child=13)
        self.assertFalse(stream.result()['all_processes_exited'])
        with self.assertRaises(ValueError):
            trace.audit(api().rows[1:], ROOT, DAEMON)

    def test_control_and_crash_arms_must_show_what_they_exist_for(self):
        good = dict(api().result(), unparsed=0)
        stream = api()
        stream.add('write', AGENT, RUN + '/proposals/current/proposal.md')
        exchanged = dict(stream.result(), exit=0, unparsed=0)
        self.assertTrue(trace.judge('clean', 'files', [exchanged])['expected'])
        self.assertFalse(trace.judge('clean', 'files', [dict(good, exit=0)])['expected'])
        self.assertFalse(trace.judge('crash', 'api', [dict(good, exit=0)])['expected'])
        self.assertTrue(trace.judge('crash', 'api', [dict(good, exit=-signal.SIGKILL), dict(good, exit=0)])['expected'])
        self.assertFalse(trace.judge('clean', 'api', [])['expected'])
        self.assertFalse(trace.judge('clean', 'api', [dict(good, exit=0, unparsed=1)])['expected'])

    def test_a_registered_path_still_cannot_carry_data_between_processes(self):
        for path in (ROOT + '/tmp/private-prompt-1.txt', ROOT + '/tmp/chainworks-test-app-support/execution/x/objects/a'):
            for reads in ('open', 'stat', 'access'):
                stream = api()
                stream.add('write', AGENT, path)
                stream.add(reads, DAEMON, path)
                record = dict(stream.result(), exit=0, unparsed=0)
                self.assertEqual(record['findings'], [])
                self.assertFalse(trace.judge('clean', 'api', [record])['expected'], (path, reads))


if __name__ == '__main__':
    unittest.main()
