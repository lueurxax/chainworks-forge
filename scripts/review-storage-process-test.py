#!/usr/bin/env python3
"""Exercise the qualification timeout against an owned detached worker."""
import fcntl
import signal
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
STORAGE = runpy.run_path(str(SCRIPTS / "review-storage-gate.py"))["run"]
ISOLATION = runpy.run_path(str(SCRIPTS / "execution-isolation-gate.py"))["capture"]

WORKER = """
import fcntl, sys, time
from pathlib import Path
root = Path(sys.argv[1])
with (root/'lease').open('w') as lease:
    fcntl.flock(lease, fcntl.LOCK_EX)
    (root/'ready').touch()
    deadline = time.monotonic() + 15
    while not (root/'rescue').exists() and time.monotonic() < deadline:
        time.sleep(.02)
"""

DRIVER = """
import os, signal, subprocess, sys, time
from pathlib import Path
root = Path(sys.argv[1])
worker = subprocess.Popen([sys.executable, '-c', sys.argv[2], str(root)], start_new_session=True)
try:
    while not (root/'ready').exists():
        time.sleep(.01)
    print('detached', worker.pid, flush=True)
    time.sleep(20)
except KeyboardInterrupt:
    pass
finally:
    if sys.argv[3] == 'join':
        worker.terminate()
        worker.wait(timeout=2)
        print('teardown complete', flush=True)
"""


def released(path):
    with path.open('r') as lease:
        try:
            fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
    return True


class SessionWaitTests(unittest.TestCase):
    def setUp(self):
        self.session = runpy.run_path(str(SCRIPTS / "review-storage-process.py"))["SessionProcess"]

    def test_exit_notice_can_precede_reap(self):
        # The exit event is one-shot. Simulate an unreapable child on the first poll after it.
        child = unittest.mock.Mock(pid=1234, args=["fixture"])
        child.poll.side_effect = [None, None, -signal.SIGKILL]
        with patch("select.kqueue") as queue:
            status = self.session.wait(child, timeout=3)
            queue.return_value.control.assert_called_once()
        self.assertEqual(status, -signal.SIGKILL)

    def test_wait_uses_one_deadline_for_exit_and_reap(self):
        child = unittest.mock.Mock(pid=1234, args=["fixture"])
        child.poll.return_value = None
        with patch("select.kqueue") as queue, patch("time.monotonic", side_effect=[10, 11, 12, 13]),                 patch("time.sleep") as delay:
            with self.assertRaises(subprocess.TimeoutExpired) as expired:
                self.session.wait(child, timeout=3)
        self.assertEqual(expired.exception.timeout, 3)
        self.assertEqual(queue.return_value.control.call_args.args[-1], 2)
        self.assertEqual(delay.call_count, 1)


class CancellationTests(unittest.TestCase):
    def exercise(self, run, behavior):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / 'gate.log'
            try:
                with self.assertRaises(subprocess.TimeoutExpired):
                    run([sys.executable, '-c', DRIVER, directory, WORKER, behavior], log,
                        env=os.environ.copy(), timeout=.8)
                self.assertIn('detached', log.read_text())
                self.assertTrue(released(root/'lease'), 'separate-session worker survived the gate timeout')
                if behavior == 'join':
                    self.assertIn('teardown complete', log.read_text())
            finally:
                # The RED runner bypasses finally in DRIVER. Its disposable worker
                # owns the lease until this fixture asks it to leave (also self-expires).
                (root/'rescue').touch()
                limit = time.monotonic() + 3
                while (root/'ready').exists() and not released(root/'lease') and time.monotonic() < limit:
                    time.sleep(.02)
                if (root/'ready').exists():
                    self.assertTrue(released(root/'lease'), 'disposable worker did not leave')

    def test_storage_driver_unwinds(self):
        self.exercise(STORAGE, 'join')

    def test_isolation_driver_unwinds(self):
        self.exercise(ISOLATION, 'join')

    def test_exited_driver_with_detached_survivor(self):
        self.exercise(STORAGE, 'leave')

    def test_real_scratch_wrapper_releases_detached_command_and_scratch(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scratch = root / 'scratch'
            scratch.mkdir()
            env = dict(os.environ, TMPDIR=str(scratch), CHAINWORKS_RUN_SCRATCH=directory,
                       CHAINWORKS_AUTO_CACHE_CLEANUP='0')
            try:
                with self.assertRaises(subprocess.TimeoutExpired):
                    ISOLATION([SCRIPTS/'with-build-scratch', 'cargo', '--', sys.executable,
                               '-c', WORKER, directory], root/'cargo.log', env, timeout=.8)
                self.assertTrue((root/'ready').is_file())
                self.assertTrue(released(root/'lease'))
                self.assertEqual(list(scratch.iterdir()), [])
            finally:
                (root/'rescue').touch()

    def test_scratch_does_not_forward_at_reap_or_during_maintenance(self):
        run = runpy.run_path(str(SCRIPTS/'with-build-scratch'))['run']
        finish_status = subprocess.Popen._handle_exitstatus
        injected = []
        forwarded = []

        def between_reap_and_returncode(child, status, *args, **kwargs):
            self.assertIsNone(child.returncode)
            injected.append('reaped')
            signal.raise_signal(signal.SIGTERM)
            return finish_status(child, status, *args, **kwargs)

        cleanup = run.__globals__['shutil'].rmtree

        def maintenance(*args, **kwargs):
            # Main runs cache maintenance before starting Cargo. Exercise the
            # actual post-reap cleanup while the wrapper still owns the handlers.
            injected.append('maintenance')
            signal.raise_signal(signal.SIGHUP)
            return cleanup(*args, **kwargs)

        def group_sender(_pgid, sig):
            if sig == 0:
                raise ProcessLookupError
            forwarded.append((injected[-1], signal.Signals(sig).name))

        with patch.dict(os.environ, {'CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES': '[]'}), \
                patch.object(run.__globals__['shutil'], 'rmtree', maintenance), \
                patch.object(subprocess.Popen, '_handle_exitstatus', between_reap_and_returncode), \
                patch.object(os, 'killpg', group_sender):
            os.environ.pop('CHAINWORKS_RUN_SCRATCH', None)
            status = run('cargo', None, [sys.executable, '-c', 'pass'])
        self.assertEqual(injected, ['reaped', 'maintenance'])
        self.assertEqual(status, 128 + signal.SIGTERM)
        self.assertEqual(forwarded, [])

    def test_scratch_forwards_interrupt_and_termination_to_live_session(self):
        worker = """
import signal, sys, time
from pathlib import Path
root = Path(sys.argv[1])
def finish(sig, _frame):
    (root/'received').write_text(signal.Signals(sig).name)
    sys.exit(0)
signal.signal(signal.SIGINT, finish)
signal.signal(signal.SIGTERM, finish)
(root/'ready').touch()
time.sleep(5)
"""
        for sig in (signal.SIGINT, signal.SIGTERM):
            with self.subTest(signal=sig.name), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                env = dict(os.environ, CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES='[]',
                           CHAINWORKS_RUN_SCRATCH=directory, TMPDIR=directory)
                wrapper = subprocess.Popen([SCRIPTS/'with-build-scratch', 'cargo', '--',
                                           sys.executable, '-c', worker, directory], env=env)
                try:
                    deadline = time.monotonic() + 3
                    while not (root/'ready').exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    self.assertTrue((root/'ready').exists())
                    wrapper.send_signal(sig)
                    self.assertEqual(wrapper.wait(timeout=5), 128 + sig)
                    self.assertEqual((root/'received').read_text(), sig.name)
                finally:
                    if wrapper.poll() is None:
                        wrapper.terminate()
                        wrapper.wait(timeout=6)

    def test_detached_session_created_as_interrupted_driver_exits(self):
        driver = """
import signal, subprocess, sys, time
try:
    time.sleep(20)
except KeyboardInterrupt:
    subprocess.Popen([sys.executable, '-c', sys.argv[2], sys.argv[1]], start_new_session=True)
"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            try:
                with self.assertRaises(subprocess.TimeoutExpired):
                    STORAGE([sys.executable, '-c', driver, directory, WORKER], root/'stage.log', timeout=.5)
                # A survivor might still be starting when its parent exits.
                time.sleep(.2)
                self.assertFalse((root/'ready').exists() and not released(root/'lease'),
                                 'late detached session survived teardown')
            finally:
                (root/'rescue').touch()

    def test_unrelated_same_command_survives_forced_descendant_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sibling = subprocess.Popen([sys.executable, '-c', WORKER, directory], start_new_session=True)
            try:
                limit = time.monotonic() + 2
                while not (root/'ready').exists() and time.monotonic() < limit:
                    time.sleep(.02)
                self.assertTrue((root/'ready').exists())
                self.exercise(STORAGE, 'leave')
                self.assertIsNone(sibling.poll())
                self.assertFalse(released(root/'lease'))
            finally:
                (root/'rescue').touch()
                sibling.wait(timeout=3)

    def test_external_termination_preserves_teardown_and_fails(self):
        outer = """
import os, runpy, sys
from pathlib import Path
run = runpy.run_path(sys.argv[1])['capture']
run([sys.executable, '-c', sys.argv[2], sys.argv[3], sys.argv[4], 'join'],
    Path(sys.argv[3])/'stage.log', os.environ.copy(), timeout=20)
"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            gate = subprocess.Popen([sys.executable, '-c', outer, str(SCRIPTS/'execution-isolation-gate.py'),
                                     DRIVER, directory, WORKER], stderr=subprocess.DEVNULL)
            try:
                limit = time.monotonic() + 3
                while not (root/'ready').exists() and time.monotonic() < limit:
                    time.sleep(.02)
                self.assertTrue((root/'ready').exists())
                gate.terminate()
                self.assertNotEqual(gate.wait(timeout=5), 0)
                self.assertTrue(released(root/'lease'))
                self.assertIn('teardown complete', (root/'stage.log').read_text())
            finally:
                (root/'rescue').touch()
                if gate.poll() is None:
                    gate.kill()
                    gate.wait()

    def test_command_error_releases_its_already_detached_worker(self):
        driver = DRIVER.split('try:')[0] + """
while not (root/'ready').exists():
    time.sleep(.01)
print('failing with live detached worker', flush=True)
sys.exit(23)
"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root/'error.log'
            try:
                with self.assertRaisesRegex(RuntimeError, '23'):
                    STORAGE([sys.executable, '-c', driver, directory, WORKER, 'leave'], log, timeout=5)
                self.assertIn('failing with live detached worker', log.read_text())
                self.assertTrue(released(root/'lease'), 'an unsuccessful command stranded its detached worker')
            finally:
                (root/'rescue').touch()

    def test_dead_scratch_command_leaves_its_new_session_to_the_gate(self):
        middle = """
import subprocess, sys, time
from pathlib import Path
leaf = subprocess.Popen([sys.executable, '-c', sys.argv[2], sys.argv[1]], start_new_session=True)
while not (Path(sys.argv[1])/'ready').exists():
    time.sleep(.01)
print('intermediate exiting before gate failure', flush=True)
sys.exit(23)
"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            other = root/'sibling'
            other.mkdir()
            sibling = subprocess.Popen([sys.executable, '-c', WORKER, str(other)], start_new_session=True)
            env = dict(os.environ, TMPDIR=directory, CHAINWORKS_RUN_SCRATCH=directory,
                       CHAINWORKS_AUTO_CACHE_CLEANUP='0')
            try:
                with self.assertRaisesRegex(RuntimeError, '23'):
                    ISOLATION([SCRIPTS/'with-build-scratch', 'cargo', '--', sys.executable,
                               '-c', middle, directory, WORKER], root/'cargo.log', env, timeout=5)
                self.assertIn('intermediate exiting', (root/'cargo.log').read_text())
                self.assertTrue(released(root/'lease'), 'the grandchild outlived its already-dead parent')
                self.assertIsNone(sibling.poll())
                self.assertFalse(released(other/'lease'))
            finally:
                (root/'rescue').touch()
                (other/'rescue').touch()
                sibling.wait(timeout=3)

    def test_unregistered_dead_middle_does_not_claim_verified_cleanup(self):
        middle = """
import subprocess, sys
subprocess.Popen([sys.executable, '-c', sys.argv[2], sys.argv[1]], start_new_session=True)
"""
        driver = """
import subprocess, sys, time
from pathlib import Path
subprocess.run([sys.executable, '-c', sys.argv[3], sys.argv[1], sys.argv[2]], check=True)
while not (Path(sys.argv[1])/'ready').exists():
    time.sleep(.01)
time.sleep(20)
"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root/'unknown.log'
            try:
                with self.assertRaisesRegex(RuntimeError, 'unobserved parent'):
                    STORAGE([sys.executable, '-c', driver, directory, WORKER, middle], log, timeout=.6)
                self.assertNotIn('cleanup verified', log.read_text())
                self.assertFalse(released(root/'lease'), 'an unproven lifetime was signalled')
            finally:
                (root/'rescue').touch()
                limit = time.monotonic() + 3
                while (root/'ready').exists() and not released(root/'lease') and time.monotonic() < limit:
                    time.sleep(.02)
                if (root/'ready').exists():
                    self.assertTrue(released(root/'lease'), 'the negative fixture must release its own worker')

    def test_registration_rejects_unrelated_pid_hints(self):
        driver = """
import json, os, sys, time, uuid
from pathlib import Path
registry = json.loads(os.environ['CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES'])[-1]
root = Path(registry)
for alleged_parent in (os.getpid(), os.getppid()):
    nonce = uuid.uuid4().hex
    (root/f'request.{nonce}.{alleged_parent}.{sys.argv[1]}').touch()
    deadline = time.monotonic() + 2
    while not (root/('rejected.' + nonce)).exists():
        assert time.monotonic() < deadline
        time.sleep(.005)
print('both hints rejected')
sys.exit(23)
"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root/'invalid.log'
            sibling = subprocess.Popen([sys.executable, '-c', WORKER, directory], start_new_session=True)
            try:
                with self.assertRaisesRegex(RuntimeError, '23'):
                    STORAGE([sys.executable, '-c', driver, str(sibling.pid)], log, timeout=5)
                self.assertIn('both hints rejected', log.read_text())
                self.assertIsNone(sibling.poll())
            finally:
                (root/'rescue').touch()
                sibling.wait(timeout=3)

    def test_command_error_keeps_log_and_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / 'error.log'
            for run in (STORAGE, ISOLATION):
                with self.assertRaisesRegex(RuntimeError, '23'):
                    run([sys.executable, '-c', 'print("before failure"); raise SystemExit(23)'],
                        log, env=os.environ.copy())
                self.assertEqual(log.read_text().strip(), 'before failure')


if __name__ == '__main__':
    unittest.main()
