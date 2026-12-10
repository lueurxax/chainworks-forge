"""P117 research transports. File generations or a JSONL API over anonymous pipes."""

import argparse
import base64
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
from validation import InvalidBundle, validate


SCHEMA = 'p117.replay.v1'


def compact(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(',', ':')).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(members):
    return {name: base64.b64encode(body).decode('ascii') for name, body in members.items()}


def decode(members):
    return {name: base64.b64decode(value, validate=True) for name, value in members.items()}


class Conflict(RuntimeError):
    pass


class Missing(KeyError):
    pass


def make_receipt(scope, key, version, members):
    hashes = {name: sha(body) for name, body in members.items()}
    fingerprint = hashes['body'] if set(hashes) == {'body'} else sha(compact(hashes))
    identity = sha(compact([scope, key, version, hashes]))
    return {'id': identity, 'version': version, 'sha256': fingerprint, 'members': hashes}


def request_hash(key, expected, members, dependencies):
    hashes = {name: sha(body) for name, body in members.items()}
    fields = [key, expected, hashes]
    if dependencies is not None:
        fields.append(dependencies)
    return sha(compact(fields))


def check_publication(read_latest, dependencies, expected, members):
    source, inputs = read_latest('inputs')
    draft, retained = read_latest('draft')
    if source['version'] != dependencies['inputs'] or draft['version'] != dependencies['draft']:
        raise Conflict('stale_input_or_draft_version')
    return validate(inputs, retained, source, expected, members)


def handoff(receipt, checked):
    return {'version':receipt['version'], 'publication_id':receipt['id'], 'review_pass':checked['review_pass'],
            'revision':checked['revision'], 'holds':checked['holds'], 'next':'ready_for_next_review'}


def lost_response(checkpoint, receipt=None):
    event = {'event': 'SIGKILL', 'checkpoint': checkpoint, 'pid': os.getpid(),
             'clock_ns': time.perf_counter_ns(), 'receipt': receipt}
    os.write(2, compact(event) + b'\n')
    os.kill(os.getpid(), signal.SIGKILL)


class ClientMethods:
    def get(self, scope, key, version=None):
        _, parts = self.get_bundle(scope, key, version)
        return parts['body']

    def put(self, scope, key, expected, idem, body):
        return self.put_bundle(scope, key, expected, idem, {'body': body})

    def seed(self, scope, records):
        for key, body in records.items():
            self.put(scope, key, 0, 'seed:' + key, body)

    def publish(self, scope, expected, idem, members, *, source_version=1, draft_version=1, cut=False):
        return self.put_bundle(scope, 'published', expected, idem, members, cut=cut,
                               dependencies={'inputs': source_version, 'draft': draft_version})

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()


def fsync_dir(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_durable(path, body):
    with path.open('xb') as handle:
        handle.write(body)
        handle.flush()
        os.fsync(handle.fileno())


class FileClient(ClientMethods):
    def __init__(self, root):
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)

    def _dir(self, scope):
        return self.root / sha(scope.encode())

    def _manifest(self, root):
        try:
            return json.loads((root / 'manifest.json').read_bytes())
        except FileNotFoundError:
            return {'commands': {}, 'versions': {}}

    def get_bundle(self, scope, key, version=None):
        root = self._dir(scope)
        history = self._manifest(root)['versions'].get(key, [])
        if version is None:
            version = len(history)
        if not 1 <= version <= len(history):
            raise Missing(key)
        entry = history[version - 1]
        dest = root / entry['generation']
        result = {name: (dest / name).read_bytes() for name in entry['receipt']['members']}
        if make_receipt(scope, key, version, result) != entry['receipt']:
            raise IOError('File generation checksum mismatch')
        return entry['receipt'], result

    def put_bundle(self, scope, key, expected, idem, members, *, cut=False, dependencies=None):
        if not members or any(not name or Path(name).name != name or name in ('.', '..') for name in members):
            raise ValueError('Member names must be single file components')
        root = self._dir(scope)
        root.mkdir(exist_ok=True)
        with (root / 'writer.lock').open('a+b') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            state = self._manifest(root)
            payload = request_hash(key, expected, members, dependencies)
            previous = state['commands'].get(idem)
            if previous:
                if previous['hash'] != payload:
                    raise Conflict('idempotency_key_reused')
                return previous['receipt']
            history = state['versions'].setdefault(key, [])
            if expected != len(history):
                raise Conflict('stale_version')
            receipt = make_receipt(scope, key, expected + 1, members)
            if dependencies is not None:
                checked = check_publication(lambda name: self.get_bundle(scope, name), dependencies, expected, members)
                state.setdefault('handoffs',{}).setdefault(key,[]).append(handoff(receipt, checked))
            generation = Path(tempfile.mkdtemp(prefix='generation-', dir=root))
            for name, data in members.items():
                write_durable(generation / name, data)
            fsync_dir(generation)
            history.append({'generation': generation.name, 'receipt': receipt})
            state['commands'][idem] = {'hash': payload, 'key': key, 'receipt': receipt}
            fd, stage = tempfile.mkstemp(prefix='manifest-', dir=root)
            with os.fdopen(fd, 'wb') as handle:
                handle.write(compact(state))
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(stage, root / 'manifest.json')
            fsync_dir(root)
            if cut:
                lost_response('committed_before_response', receipt)
            return receipt

    def list_keys(self, scope):
        return sorted(self._manifest(self._dir(scope))['versions'])

    def stats(self, scope, key):
        state = self._manifest(self._dir(scope))
        return {'versions': len(state['versions'].get(key, [])),
                'commands': sum(cmd['key'] == key for cmd in state['commands'].values())}

    def handoffs(self, scope, key):
        return self._manifest(self._dir(scope)).get('handoffs',{}).get(key,[])

    def crash_before_accept(self):
        lost_response('draft_durable_before_accept')

    def close(self):
        pass


class SqliteStore:
    def __init__(self, database):
        self.db = sqlite3.connect(database, isolation_level=None, timeout=15)
        self.db.execute('PRAGMA busy_timeout=15000')
        self.db.execute('PRAGMA journal_mode=WAL')
        self.db.execute('PRAGMA synchronous=FULL')
        self.db.executescript('''
            CREATE TABLE IF NOT EXISTS p117_versions (
                scope TEXT, key TEXT, version INTEGER, receipt TEXT NOT NULL,
                PRIMARY KEY (scope, key, version));
            CREATE TABLE IF NOT EXISTS p117_members (
                scope TEXT, key TEXT, version INTEGER, member TEXT, body BLOB NOT NULL,
                PRIMARY KEY (scope, key, version, member));
            CREATE TABLE IF NOT EXISTS p117_commands (
                scope TEXT, idem TEXT, key TEXT NOT NULL, payload TEXT NOT NULL, receipt TEXT NOT NULL,
                PRIMARY KEY (scope, idem));
            CREATE INDEX IF NOT EXISTS p117_commands_by_key ON p117_commands(scope,key);
            CREATE TABLE IF NOT EXISTS p117_handoffs (
                scope TEXT, key TEXT, version INTEGER, record TEXT NOT NULL, PRIMARY KEY (scope,key,version));
        ''')

    @contextlib.contextmanager
    def transaction(self, mode):
        self.db.execute('BEGIN ' + mode)
        try:
            yield
            self.db.commit()
        except BaseException:
            self.db.rollback()
            raise

    def put_bundle(self, scope, key, expected, idem, members, *, cut=False, dependencies=None):
        if not members:
            raise ValueError('Empty bundle')
        payload = request_hash(key, expected, members, dependencies)
        with self.transaction('IMMEDIATE'):
            previous = self.db.execute('SELECT payload, receipt FROM p117_commands WHERE scope=? AND idem=?',
                                       (scope, idem)).fetchone()
            if previous:
                if previous[0] != payload:
                    raise Conflict('idempotency_key_reused')
                return json.loads(previous[1])
            current = self.db.execute('SELECT max(version) FROM p117_versions WHERE scope=? AND key=?',
                                      (scope, key)).fetchone()[0] or 0
            if expected != current:
                raise Conflict('stale_version')
            version = expected + 1
            receipt = make_receipt(scope, key, version, members)
            if dependencies is not None:
                checked = check_publication(lambda name: self._read_bundle(scope, name), dependencies, expected, members)
                self.db.execute('INSERT INTO p117_handoffs VALUES(?,?,?,?)',
                                (scope,key,version,compact(handoff(receipt,checked)).decode()))
            saved = compact(receipt).decode()
            self.db.execute('INSERT INTO p117_versions VALUES(?,?,?,?)', (scope, key, version, saved))
            self.db.executemany('INSERT INTO p117_members VALUES(?,?,?,?,?)',
                                ((scope, key, version, name, body) for name, body in members.items()))
            self.db.execute('INSERT INTO p117_commands VALUES(?,?,?,?,?)', (scope, idem, key, payload, saved))
        if cut:
            lost_response('committed_before_response', receipt)
        return receipt

    def get_bundle(self, scope, key, version=None):
        with self.transaction('DEFERRED'):
            return self._read_bundle(scope, key, version)

    def _read_bundle(self, scope, key, version=None):
        where = 'scope=? AND key=?'
        args = (scope, key)
        if version is not None:
            where += ' AND version=?'
            args += (version,)
        row = self.db.execute(f'SELECT version,receipt FROM p117_versions WHERE {where} ORDER BY version DESC LIMIT 1',
                              args).fetchone()
        if row is None:
            raise Missing(key)
        version, stored = row
        receipt = json.loads(stored)
        parts = dict(self.db.execute('SELECT member,body FROM p117_members WHERE scope=? AND key=? AND version=?',
                                     (scope, key, version)))
        if make_receipt(scope, key, version, parts) != receipt:
            raise IOError('SQLite generation checksum mismatch')
        return receipt, parts

    def list_keys(self, scope):
        return [r[0] for r in self.db.execute('SELECT DISTINCT key FROM p117_versions WHERE scope=? ORDER BY key',(scope,))]

    def stats(self, scope, key):
        with self.transaction('DEFERRED'):
            return {name: self.db.execute(f'SELECT count(*) FROM p117_{name} WHERE scope=? AND key=?',
                                          (scope, key)).fetchone()[0] for name in ('versions','commands')}

    def handoffs(self, scope, key):
        return [json.loads(row[0]) for row in self.db.execute(
            'SELECT record FROM p117_handoffs WHERE scope=? AND key=? ORDER BY version',(scope,key))]


def serve(database):
    store = SqliteStore(database)
    for line in sys.stdin.buffer:
        try:
            frame = json.loads(line)
            if frame['schema'] != SCHEMA:
                raise ValueError('Unknown schema version')
            op, args = frame['op'], frame['args']
            if op == 'get':
                receipt, parts = store.get_bundle(**args)
                result = [receipt, encode(parts)]
            elif op == 'put':
                args['members'] = decode(args['members'])
                result = store.put_bundle(**args)
            elif op == 'list':
                result = store.list_keys(**args)
            elif op == 'stats':
                result = store.stats(**args)
            elif op == 'handoffs':
                result = store.handoffs(**args)
            elif op == 'crash_before_accept':
                lost_response('draft_durable_before_accept')
            else:
                raise ValueError('Unknown operation')
            response = {'schema': SCHEMA, 'ok': True, 'result': result}
        except (Conflict, Missing, ValueError, sqlite3.Error) as err:
            response = {'schema': SCHEMA, 'ok': False, 'error': type(err).__name__, 'detail': str(err)}
        sys.stdout.buffer.write(compact(response) + b'\n')
        sys.stdout.buffer.flush()
    store.db.close()


class ApiClient(ClientMethods):
    def __init__(self, database, *, stderr=None):
        self.process = subprocess.Popen([sys.executable, '-B', str(Path(__file__).resolve()), '--serve', str(database)],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr)
        self.writer = self.process.stdin
        self.reader = self.process.stdout
        self.pid = self.process.pid

    @classmethod
    def attach(cls, write_fd, read_fd, pid):
        client = cls.__new__(cls)
        client.process = None
        client.writer = os.fdopen(write_fd,'wb')
        client.reader = os.fdopen(read_fd,'rb')
        client.pid = pid
        return client

    def _request(self, op, **args):
        self.writer.write(compact({'schema': SCHEMA, 'op': op, 'args': args}) + b'\n')
        self.writer.flush()
        reply = self.reader.readline()
        if not reply:
            status = self.process.wait() if self.process is not None else 'supervisor owns waitpid'
            raise EOFError(f'No API response, server exit: {status}')
        result = json.loads(reply)
        if result['schema'] != SCHEMA:
            raise IOError('Unexpected response schema')
        if not result['ok']:
            raise {'Conflict': Conflict, 'Missing': Missing, 'InvalidBundle': InvalidBundle}.get(result['error'], RuntimeError)(result['detail'])
        return result['result']

    def get_bundle(self, scope, key, version=None):
        receipt, parts = self._request('get', scope=scope, key=key, version=version)
        return receipt, decode(parts)

    def put_bundle(self, scope, key, expected, idem, members, *, cut=False, dependencies=None):
        return self._request('put', scope=scope, key=key, expected=expected, idem=idem, members=encode(members),
                             cut=cut, dependencies=dependencies)

    def list_keys(self, scope):
        return self._request('list', scope=scope)

    def stats(self, scope, key):
        return self._request('stats', scope=scope, key=key)

    def handoffs(self, scope, key):
        return self._request('handoffs', scope=scope, key=key)

    def crash_before_accept(self):
        self._request('crash_before_accept')

    def close(self):
        self.writer.close()
        if self.process is not None:
            self.process.wait(timeout=10)
        self.reader.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--serve', required=True)
    serve(parser.parse_args().serve)
