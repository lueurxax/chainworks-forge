"""Cancel a native qualification driver without stranding its separate-session children."""
import ctypes
import errno
import os
import json
from contextlib import closing, ExitStack
from pathlib import Path
import select
import tempfile
import threading
import uuid
import signal
import struct
import subprocess
import time
from typing import NamedTuple


class Process(NamedTuple):
    pid: int
    unique: int
    parent_unique: int
    version: int
    birth_parent_version: int


def read_process(lib, pid, *, zombie=False):
    # Darwin's PROC_PIDUNIQIDENTIFIERINFO includes 64-bit child and parent
    # lifetimes and the pidversion required by the kernel signal selector.
    buf = ctypes.create_string_buffer(56)
    ctypes.set_errno(0)
    n = lib.proc_pidinfo(pid, 17, ctypes.c_uint64(int(zombie)), buf, len(buf))
    if not n and ctypes.get_errno() in (errno.ESRCH, errno.ENOENT):
        return None
    if n != len(buf):
        raise RuntimeError(f'cannot verify native process {pid}: size={n} errno={ctypes.get_errno()}')
    return Process(pid, *struct.unpack_from('=QQII', buf.raw, 16))


class NativeTree:
    """Bind the gate's tree to Darwin process lifetimes, including orphaned sessions."""

    def __init__(self):
        self.lib = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
        self.members = {}
        self.owned = set()
        self.generation_owners = {}
        self.before_launch = set()
        self.refresh(initial=True)

    def attach(self, pid):
        # The Popen owner has not entered waitpid yet. Capture the root once,
        # so even an interrupt racing with waitpid cannot select a reused PID.
        root = read_process(self.lib, pid)
        if root:
            self.owned.add(root.unique)
            self.generation_owners[root.version] = {root.unique}
        return root

    def user_pids(self):
        # Read only PID/lifetime metadata for the gate UID. An orphan's current
        # PPID is 1, so a walk from the driver's current children misses it.
        capacity = 1024
        while True:
            buf = (ctypes.c_int * capacity)()
            size = self.lib.proc_listpids(4, os.geteuid(), buf, ctypes.sizeof(buf))  # PROC_UID_ONLY
            if size <= 0 or size % ctypes.sizeof(ctypes.c_int):
                raise RuntimeError('cannot verify native cancellation inventory')
            if size < ctypes.sizeof(buf):
                return buf[:size // ctypes.sizeof(ctypes.c_int)]
            capacity *= 2

    def log_holders(self, path):
        # A file reference is evidence of an unresolved association only. It
        # never authorizes a signal, even if another tool opens this gate log.
        capacity = 32
        while True:
            buf = (ctypes.c_int * capacity)()
            size = self.lib.proc_listpidspath(4, os.geteuid(), os.fsencode(path), 0, buf, ctypes.sizeof(buf))
            if size < 0 or size % ctypes.sizeof(ctypes.c_int):
                raise RuntimeError('cannot verify native gate log holders')
            if size < ctypes.sizeof(buf):
                return set(buf[:size // ctypes.sizeof(ctypes.c_int)])
            capacity *= 2

    def refresh(self, initial=False):
        rows = [row for pid in self.user_pids() if (row := read_process(self.lib, pid))]
        children = {}
        by_id = {}
        for row in rows:
            by_id[row.unique] = row
            self.generation_owners.setdefault(row.version, set()).add(row.unique)
            children.setdefault(row.parent_unique, []).append(row)
        if initial:
            self.before_launch = set(by_id)
        # Reparenting followed by exec can replace parent_unique with launchd.
        # XNU preserves p_orig_ppidversion across that sequence. Use it only
        # for processes absent before this gate launched its driver.
        for row in rows:
            if row.unique in self.before_launch or row.parent_unique != 1:
                continue
            parents = self.generation_owners.get(row.birth_parent_version, set())
            if parents & self.owned:
                if len(parents) != 1 or row.unique <= next(iter(parents)):
                    raise RuntimeError('ambiguous native birth-parent lifetime during cancellation')
                self.owned.add(row.unique)
        pending = list(self.owned)
        while pending:
            for child in children.get(pending.pop(), ()):
                if child.unique not in self.owned:
                    self.owned.add(child.unique)
                    pending.append(child.unique)
        self.members = {uid: by_id[uid] for uid in self.owned if uid in by_id}
        # Never signal a new orphan whose intermediate creator was not
        # witnessed. Its absence from the proven set is not proof of a drain.
        self.unresolved = [
            row for row in rows
            if row.unique not in self.before_launch and row.unique not in self.owned
            and (row.parent_unique == 1 or row.parent_unique not in by_id)
            and row.parent_unique not in self.before_launch
            and row.birth_parent_version not in self.generation_owners
        ]

    def record_child(self, caller_pid, child_pid):
        # The request carries hints only. Validate both lifetimes through
        # libproc while the Popen owner still holds the child unreaped.
        caller = read_process(self.lib, caller_pid)
        if caller and caller.unique not in self.owned:
            self.refresh()
        child = read_process(self.lib, child_pid, zombie=True)
        if (not caller or caller.unique not in self.owned or not child
                or child.parent_unique != caller.unique):
            return False
        self.owned.add(child.unique)
        self.generation_owners.setdefault(child.version, set()).add(child.unique)
        return True

    def kill_survivors(self):
        for member in self.members.values():
            # XNU's target selector resolves PID + pidversion atomically. The
            # generation above comes from the same kernel read as parent_unique.
            key = (ctypes.c_uint32 * 8)()
            key[5], key[7] = member.pid, member.version
            error = self.lib.proc_signal_with_audittoken(ctypes.byref(key), signal.SIGKILL)
            if error not in (0, errno.ESRCH):
                raise OSError(error, f'cannot terminate owned process {member.pid}')


REGISTRIES = 'CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES'


class SessionRegistry:
    """A private rendezvous for enrollment at launch and before reap."""

    def __init__(self, resources, tree, operator=False):
        self.tree = tree
        self.operator = operator
        self.path = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix='review-storage-owned-')))
        fd = os.open(self.path, os.O_RDONLY)
        resources.callback(os.close, fd)
        self.events = resources.enter_context(closing(select.kqueue()))
        self.events.control([select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                            flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR, fflags=select.KQ_NOTE_WRITE)], 0)

    def has_unfinished_supervisors(self):
        return self.operator and next(self.path.glob('supervising.*'), None) is not None

    def serve(self):
        for req in self.path.glob('request.*'):
            fields = req.name.split('.')
            if len(fields) != 4:
                continue
            _, nonce, parent, child = fields
            if len(nonce) != 32 or any(ch not in '0123456789abcdef' for ch in nonce):
                continue
            pids = (parent, child)
            valid = all(pid.isascii() and pid.isdecimal() and len(pid) <= 10
                        and 0 < int(pid) <= 2**31 - 1 for pid in pids)
            accepted = valid and self.tree.record_child(int(parent), int(child))
            req.rename(self.path / (('accepted.' if accepted else 'rejected.') + nonce))

    def wait(self, driver, timeout, owner_fd=None):
        deadline = time.monotonic() + timeout
        try:
            self.events.control([select.kevent(driver.pid, filter=select.KQ_FILTER_PROC,
                                flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT, fflags=select.KQ_NOTE_EXIT)], 0)
        except ProcessLookupError:
            pass
        if owner_fd is not None:
            self.events.control([select.kevent(owner_fd, filter=select.KQ_FILTER_READ,
                                flags=select.KQ_EV_ADD)], 0)
        while True:
            self.serve()
            status = driver.poll()
            if status is not None:
                return status
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(driver.args, timeout)
            events = self.events.control(None, 2, remaining)
            if any(ev.filter == select.KQ_FILTER_READ and ev.ident == owner_fd for ev in events):
                raise InterruptedError("attestation owner closed its control pipe")


class SessionProcess(subprocess.Popen):
    """Keep the original PID and profile; let each supervising gate witness its lifetime."""

    def __init__(self, *args, relay_attestation_gate=False, **kwargs):
        self.registries = json.loads(os.environ[REGISTRIES])
        self.lib = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
        self.collect_lock = threading.Lock()
        self.group_relay_closed = False
        env = dict(os.environ if kwargs.get('env') is None else kwargs['env'])
        env.pop(REGISTRIES, None)
        if relay_attestation_gate:
            # Only the outer supervisor grants its direct driver's kernel lifetime
            # this one hop. Ordinary scratch commands and measured leaves stay closed.
            caller = read_process(self.lib, os.getpid())
            deadline = time.monotonic() + 5
            while caller:
                grants = [path for path in self.registries
                          if (Path(path) / f'gate-entry.{caller.unique}').is_file()]
                if len(grants) == 1:
                    env[REGISTRIES] = json.dumps(grants)
                    break
                if time.monotonic() >= deadline:
                    raise RuntimeError('operator gate registration relay unconfirmed')
                time.sleep(.005)
            if REGISTRIES not in env:
                raise RuntimeError('operator gate driver lifetime unconfirmed')
        super().__init__(*args, **{**kwargs, 'env': env})
        try:
            self.publish()
        except BaseException:
            self.group_relay_closed = True
            # This direct Popen child is unreaped even if startup failed.
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            super().wait(timeout=5)
            raise

    def publish(self):
        for folder in self.registries:
            path = Path(folder)
            nonce = uuid.uuid4().hex
            request = path / f'request.{nonce}.{os.getpid()}.{self.pid}'
            request.touch(exist_ok=False)
            deadline = time.monotonic() + 5
            accepted = path / ('accepted.' + nonce)
            rejected = path / ('rejected.' + nonce)
            while not accepted.exists():
                if rejected.exists() or time.monotonic() >= deadline:
                    raise RuntimeError(f'qualification session enrollment unconfirmed for {self.pid}')
                time.sleep(.005)
            accepted.unlink()

    def poll(self):
        with self.collect_lock:
            if self.returncode is None and read_process(self.lib, self.pid) is None:
                # Scratch forwards from its main-thread signal handler. Close
                # that path before waitpid can release this numeric group ID.
                self.group_relay_closed = True
                # Exec can change pidversion. The zombie retains the final
                # generation until the owner reaps it after this acknowledgment.
                self.publish()
                return super().poll()
            return self.returncode

    def wait(self, timeout=None):
        deadline = None if timeout is None else time.monotonic() + timeout
        status = self.poll()
        if status is None:
            with closing(select.kqueue()) as events:
                try:
                    events.control([select.kevent(self.pid, filter=select.KQ_FILTER_PROC,
                                   flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
                                   fflags=select.KQ_NOTE_EXIT)], 1,
                                   None if deadline is None else max(0, deadline - time.monotonic()))
                except ProcessLookupError:
                    pass
            # Darwin can post NOTE_EXIT before the child becomes waitable.
            # Keep polling through the ownership handshake on the original
            # deadline. A premature timeout could signal the group again.
            while (status := self.poll()) is None:
                remaining = None if deadline is None else deadline - time.monotonic()
                if remaining is not None and remaining <= 0:
                    raise subprocess.TimeoutExpired(self.args, timeout)
                time.sleep(.005 if remaining is None else min(.005, remaining))
        return status


class UnconfirmedLogHolders(RuntimeError):
    def __init__(self, rows):
        super().__init__('qualification log retained by a new orphan with unobserved parent')
        self.rows = rows


def check_nested_drains(registry, tree):
    if not registry.operator:
        return
    if registry.has_unfinished_supervisors():
        raise RuntimeError('nested qualification supervisor did not acknowledge teardown')
    for hint in registry.path.glob('unconfirmed.*'):
        _, pid, unique = hint.name.split('.')
        row = read_process(tree.lib, int(pid))
        if row and row.unique == int(unique):
            # An inner supervisor observed this exact lifetime holding its log.
            # The observation only prevents clean completion. It cannot grant a signal.
            raise RuntimeError('unconfirmed inner qualification log holder is still live')


def drain(tree, stream, registry):
    kill_deadline = time.monotonic() + 5
    registry.serve()
    tree.refresh()
    had_survivors = bool(tree.members)
    if tree.members:
        stream.write(f'Escalating cleanup of {len(tree.members)} owned process(es).\n'.encode())
        stream.flush()
    while tree.members:
        if time.monotonic() >= kill_deadline:
            raise RuntimeError(f'qualification cleanup incomplete for owned lifetimes {list(tree.members.values())}')
        tree.kill_survivors()
        time.sleep(.05)
        tree.refresh()
    if tree.unresolved:
        holders = tree.log_holders(stream.name)
        uncertain = [row for row in tree.unresolved if row.pid in holders]
        if uncertain:
            raise UnconfirmedLogHolders(uncertain)
    check_nested_drains(registry, tree)
    return had_survivors


def cancel(driver, stream, tree, registry):
    # No inventory or sampling runs during the measured workload.
    stream.write(b'\nQualification cancelled; interrupting driver for teardown.\n')
    stream.flush()
    deadline = time.monotonic() + 30
    try:
        try:
            tree.refresh()
        finally:
            driver.send_signal(signal.SIGINT)
        while time.monotonic() < deadline and (
                driver.poll() is None or registry.has_unfinished_supervisors()):
            registry.serve()
            tree.refresh()
            time.sleep(.05)
        drain(tree, stream, registry)
        driver.wait(timeout=5)
    except Exception as error:
        # Keep giving the direct owner its original teardown grace even when
        # the kernel cannot prove a descendant's state. Never claim a drain.
        stream.write(f'Qualification cleanup could not be verified: {error}\n'.encode())
        stream.flush()
        try:
            driver.wait(timeout=max(0, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            driver.kill()
            driver.wait(timeout=5)
        raise
    stream.write(b'Qualification cancellation cleanup verified for registered sessions and observed descendants.\n')


class OwnerCancellationConfirmed(Exception):
    """The owner requested cancellation and the native process drain completed."""


def supervise(command, stream, cwd, env, timeout, *, owner_fd=None):
    # Defer asynchronous termination across Popen and through teardown. Caller
    # finally blocks still run after the owned workload has been drained.
    received = None
    waiting = False

    def interrupt(signum, _frame):
        nonlocal received
        received = signum
        if waiting:
            raise InterruptedError(f'qualification received signal {signum}')

    handlers = {sig: signal.signal(sig, interrupt) for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)}
    resources = ExitStack()
    tickets = []
    driver = None
    checked = False
    try:
        tree = NativeTree()
        registry = SessionRegistry(resources, tree, operator=owner_fd is not None)
        env = dict(os.environ if env is None else env)
        ancestors = json.loads(os.environ.get(REGISTRIES, "[]"))
        for folder in map(Path, ancestors):
            if next(folder.glob('gate-entry.*'), None):
                ticket = folder / ('supervising.' + uuid.uuid4().hex)
                ticket.touch(exist_ok=False)
                tickets.append(ticket)
        env[REGISTRIES] = json.dumps([*ancestors, str(registry.path)])
        driver = subprocess.Popen(command, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT,
                                  start_new_session=True, stdin=subprocess.DEVNULL if owner_fd is not None else None)
        try:
            root = tree.attach(driver.pid)
            if owner_fd is not None and root:
                (registry.path / f'gate-entry.{root.unique}').touch(exist_ok=False)
            waiting = True
            if received is not None:
                raise InterruptedError(f'qualification received signal {received}')
            status = registry.wait(driver, timeout, owner_fd)
            waiting = False
        except (Exception, KeyboardInterrupt) as reason:
            waiting = False
            cancel(driver, stream, tree, registry)
            checked = True
            if owner_fd is not None and isinstance(reason, (InterruptedError, KeyboardInterrupt, subprocess.TimeoutExpired)):
                raise OwnerCancellationConfirmed from reason
            raise
        if status or owner_fd is not None or tickets:
            # The driver is already reaped. Discover any children it
            # left using the lifetime captured at launch, then preserve its code.
            if drain(tree, stream, registry) and not status:
                status = 1  # A gate that returned early cannot supply an eligible receipt.
        checked = True
        return status
    except UnconfirmedLogHolders as error:
        # Keep uncertainty across shell exit and redirected inner logs. A completed
        # negative fixture that rescues its own orphan no longer prevents a drain.
        for ticket in tickets:
            for row in error.rows:
                (ticket.parent / f'unconfirmed.{row.pid}.{row.unique}').touch()
        checked = True  # Replaced by the more precise lifetime observations above.
        raise
    finally:
        if checked or driver is None:
            for ticket in tickets:
                ticket.unlink()
        resources.close()
        for sig, previous in handlers.items():
            signal.signal(sig, previous)
