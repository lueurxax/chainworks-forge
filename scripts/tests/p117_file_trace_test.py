"""The trace auditor must catch exchanges, unknown paths and lost events."""
import copy
import json
import lzma
from pathlib import Path
import signal
import sys
import tempfile
import unittest

sys.path[:0] = [str(Path(__file__).resolve().parents[1]), str(Path(__file__).resolve().parent)]
import p117_file_trace as trace
import p117_observation as observation
import p117_readiness as ready
import p117_study_protocol as study
from p117_route_journal_test import preset

ROOT = '/private/tmp/lab'
RUN = ROOT + '/workspaces/case/.chainworks/runs/3ebb7bfd-200f-4b5a-bb09-bda6bf96c770'
LAUNCHER, DAEMON, AGENT = 10, 11, 12


class Stream:
    def __init__(self):
        self.rows, self.number, self.kinds = [], 40, {'lookup': 7}
        self.add('lookup', LAUNCHER, ROOT + '/settle/p117-barrier')
        self.add('fork', LAUNCHER, child=DAEMON)
        self.add('fork', DAEMON, child=AGENT)
        self.add('open', AGENT, ROOT + '/archive-acp')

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
        self.assertTrue(trace.expected('api', [dict(result, exit=0, unparsed=0)]))

    def test_every_way_to_exchange_a_file_is_caught(self):
        for kind in ('lookup', 'stat', 'open', 'create', 'write', 'rename', 'unlink', 'clone', 'access'):
            for path in (RUN + '/proposals/current/proposal.md', RUN + '/context/idea.md', RUN + '/state/x.json',
                         ROOT + '/workspaces/case/.chainworks/input-snapshots/a'):
                stream = api()
                stream.add(kind, AGENT, path)
                result = stream.result()
                self.assertIn('intermediate workflow file', [f[0] for f in result['findings']], (kind, path))
                self.assertFalse(trace.expected('api', [dict(result, exit=0, unparsed=0)]))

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

    def test_every_session_must_show_what_it_exists_for(self):
        good = dict(api().result(), unparsed=0, exit=0)

        def writes(workspace):
            stream = api()
            stream.add('write', AGENT, ROOT + f'/workspaces/{workspace}/.chainworks/runs/x/proposal.md')
            stream.add('open', DAEMON, ROOT + f'/workspaces/{workspace}/.chainworks/runs/x/proposal.md')
            return dict(stream.result(), unparsed=0, exit=0)
        control, leak = writes('p070-r4-files-reject'), writes('p070-r4-api-reject')
        for mode, records, verdict in [
                ('api', [good], True), ('api', [good, good], True), ('api', [], False), ('api', [control], False),
                ('api', [dict(good, unparsed=1)], False), ('api', [good, leak], False),
                ('files', [control], True), ('files', [good], False), ('files', [dict(control, gaps=1)], False),
                ('mixed', [control], True), ('mixed', [good], False), ('mixed', [leak], False), ('mixed', [control, leak], False)]:
            self.assertEqual(trace.expected(mode, records), verdict, (mode, len(records)))

    def test_a_registered_path_still_cannot_carry_data_between_processes(self):
        for path in (ROOT + '/tmp/private-prompt-1.txt', ROOT + '/tmp/chainworks-test-app-support/execution/x/objects/a'):
            for reads in ('open', 'stat', 'access'):
                stream = api()
                stream.add('write', AGENT, path)
                stream.add(reads, DAEMON, path)
                record = dict(stream.result(), exit=0, unparsed=0)
                foreign = [f[0] for f in record['findings']]
                self.assertEqual(foreign, [] if 'prompt' in path else
                                 ['internal database, WAL and object store used by provider'])
                self.assertTrue(record['read_after_write_by_another_process'])
                self.assertFalse(trace.expected('api', [record]), (path, reads))

    def test_every_process_keeps_to_the_purposes_of_its_role(self):
        tool = 13
        for pid, path, allowed in [
                (tool, ROOT + '/workspaces/case/.git/HEAD', True), (tool, ROOT + '/receiver.git/HEAD', True),
                (AGENT, ROOT + '/worktrees/run/docs/a.md', True), (AGENT, ROOT + '/workspaces/case/.forge-codex-acp/a', True),
                (AGENT, ROOT + '/receiver.git/HEAD', False), (AGENT, ROOT + '/daemon.log', False),
                (AGENT, ROOT + '/auth/principals.json', True), (tool, ROOT + '/auth/principals.json', False),
                (tool, ROOT + '/workspaces/case/.forge-codex-acp/a', False), (tool, ROOT + '/tmp/chainworks-test-app-support/a', False)]:
            stream = api()
            stream.add('fork', DAEMON, child=tool)
            stream.add('open', pid, path)
            stream.add('exit', tool)
            self.assertEqual(stream.result()['findings'] == [], allowed, (pid, path))
        # Project files are the product. The tool may read what the agent changed,
        # but a run directory inside a worktree is still an intermediate file.
        stream = api()
        stream.add('fork', DAEMON, child=tool)
        stream.add('write', AGENT, ROOT + '/worktrees/run/docs/a.md')
        stream.add('open', tool, ROOT + '/worktrees/run/docs/a.md')
        stream.add('exit', tool)
        self.assertTrue(trace.clean([stream.result()]))
        stream = api()
        stream.add('write', AGENT, ROOT + '/worktrees/run/.chainworks/runs/x/handoff.json')
        self.assertEqual(stream.result()['findings'][0][0], 'intermediate workflow file')

    def test_published_events_keep_the_verdict(self):
        stream = api()
        stream.add('open', AGENT, '/usr/lib/dyld')
        stream.add('write', AGENT, '/private/tmp/shared/handoff.json')
        stream.add('open', DAEMON, '/private/tmp/shared/handoff.json')
        result, kept = stream.result(), trace.compact(stream.rows, ROOT)
        self.assertEqual(trace.audit(kept, ROOT, DAEMON), result)
        names = {path for row in kept for path, _ in row[5]}
        self.assertIn('/private/tmp/shared/handoff.json', names)
        self.assertNotIn('/usr/lib/dyld', names)

    def test_readiness_judges_the_published_events_again(self):
        matrix = {'workflows': [preset(), preset('proposal_to_release')], 'opt_in_repair': {'model': study.PIN}}
        schedule = [{'name': 'pair', 'kind': 'clean', 'modes': ['files', 'api'], 'obligations': ['E2']},
                    {'name': 'kill', 'kind': 'crash', 'modes': ['api'], 'obligations': ['E3']},
                    {'name': 'load', 'kind': 'load', 'obligations': ['DB1']}]
        reg = {'schedule': schedule, 'filesystem_protocol': observation.protocol()}

        def launch(stream, code=0):
            for kind in ('create', 'write', 'stat', 'rename', 'unlink'):
                stream.add(kind, AGENT, ROOT + '/workspaces/case/docs/a.md')
            stream.result()
            return dict(root=ROOT, pid=DAEMON, exit=code, unparsed=0, rows=stream.rows)

        def forbidden():
            stream = api()
            stream.add('open', AGENT, ROOT + '/workspaces/case-files-1/.chainworks/runs/x/idea.md')
            stream.add('rename', AGENT, ROOT + '/tmp/handoff')
            return stream

        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)

            def publish(trial, mode, launches, **identity):
                record = dict(trial=trial, mode=mode, launches=launches, **identity)
                path = folder / f"{len(list(folder.iterdir()))}.xz"
                with lzma.open(path, 'wt', encoding='utf-8') as stream:
                    json.dump(record, stream)
                return dict(identity, trial=trial, mode=mode, file=path.name, sha256=ready.sha256(path),
                            launches=trace.verdicts(record))
            killed = [launch(api(), -signal.SIGKILL), launch(api())]
            routes = {trial: f'run-{i}' for i, trial in enumerate(ready.route_trials(matrix))}
            good = {'control': publish('negative-control', 'files', [launch(forbidden(), -signal.SIGKILL), launch(forbidden())]),
                    'sessions': [publish('pair', 'files', [launch(forbidden())]), publish('pair', 'api', [launch(api())]),
                                 publish('kill', 'api', killed),
                                 *[publish(t, 'api', killed if t.endswith('/nominal') else [launch(api())], run_id=r)
                                   for t, r in routes.items()]]}
            receipts = {'receipts': [{'trial': t, 'run_id': r} for t, r in routes.items()]}

            def check(traces, supplement=receipts):
                ready.filesystem(folder, traces, matrix, reg, supplement)
            check(good)

            def swap(index, row):
                rows = copy.deepcopy(good['sessions'])
                rows[index] = row
                return {**good, 'sessions': rows}
            nominal = next(i for i, r in enumerate(good['sessions']) if r['trial'].endswith('/nominal'))
            route = good['sessions'][nominal]
            forged = copy.deepcopy(good['sessions'][1])
            forged['launches'][0]['findings'] = [['invented', 'open', 'x']]
            for reason, traces, supplement in [
                    ('population', {**good, 'sessions': good['sessions'][1:]}, receipts),
                    ('population', {**good, 'sessions': good['sessions'] + good['sessions'][:1]}, receipts),
                    ('unbound trace', swap(1, {**good['sessions'][1], 'sha256': '0' * 64}), receipts),
                    ('trace identity', swap(1, forged), receipts),
                    ('another run', good, {'receipts': receipts['receipts'][1:]}),
                    ('negative controls', {**good, 'control': publish('negative-control', 'api', [launch(forbidden())])}, receipts),
                    ('negative controls', {**good, 'control': publish('negative-control', 'mixed', [launch(api(), -signal.SIGKILL), launch(api())])}, receipts)]:
                with self.assertRaisesRegex(ValueError, reason):
                    check(traces, supplement)

            def without(one):
                return dict(one, rows=[r for r in one['rows'] if r[2] != 'unlink'])
            for reason, index, row in [
                    ('unobserved restart', nominal, lambda: publish(route['trial'], 'api', [launch(api())], run_id=route['run_id'])),
                    ('unexpected file use', 1, lambda: publish('pair', 'api', [launch(forbidden())])),
                    ('incomplete trace', 2, lambda: publish('kill', 'api', [without(one) for one in killed]))]:
                with self.assertRaisesRegex(ValueError, reason):
                    check(swap(index, row()))


if __name__ == '__main__':
    unittest.main()
