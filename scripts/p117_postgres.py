"""Disposable, identity-checked PostgreSQL for P117 native and remote UI tests."""
from contextlib import contextmanager
from functools import lru_cache
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import uuid


@lru_cache(maxsize=1)
def _cluster_factory():
    # Keep the canonical schema compiler's own cache across windows. Each
    # context still creates and authenticates a distinct physical cluster.
    return runpy.run_path(str(Path(__file__).with_name('review-storage-postgres.py')))['temporary_cluster']


@contextmanager
def isolated_postgres(directory):
    seed = directory / 'accepted-seed'
    if seed.exists() or seed.is_symlink():
        raise ValueError('P117 requires a fresh PostgreSQL seed directory')
    settings = {'MODE': 'test', 'P115_POSTGRES_SEED': str(seed),
                'CHAINWORKS_AUTO_CACHE_CLEANUP': '0', 'RUST_MIN_STACK': '8388608'}
    previous = {key: os.environ.get(key) for key in settings}
    try:
        os.environ.update(settings)
        with _cluster_factory()(directory, uuid.uuid4().hex) as cluster:
            yield cluster
    finally:
        for key, value in previous.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def lock_command_runs(hold, cases):
    """Hold only the imported command targets on this disposable owner.

    Both native operator paths lock control_runs (grant/lock.sql). The
    advance queue advisory lock no longer serializes the command journal.
    Other runs, the reader and search writes must remain independent.
    """
    runs = [case['run'] for case in cases]
    if len(runs) != 4 or len(set(runs)) != len(runs):
        raise ValueError('interlock requires four distinct operator targets')
    rows = hold.execute("""SELECT identity FROM public.publication_guards
        WHERE store_id=current_setting('chainworks.store_id') AND relation='control_runs'
          AND identity IN (?,?,?,?) ORDER BY identity FOR UPDATE""", runs).fetchall()
    if sorted(r[0] for r in rows) != sorted(runs):
        raise ValueError('interlock did not lock every operator target')
    return sorted(runs)


class NewStore:
    """Provision a new disposable owner once, before installing trial launchers.

    The PostgreSQL schema and each execution store have separate lifetimes.
    Restart and DB3 borrow the initialized owner and must never provision it again.
    """

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        try:
            if self.process is not None or self.recovery_point is not None:
                raise RuntimeError("expected an unused PostgreSQL owner")
            receipt = self.admin("provision")
            if (receipt.get("owner") != self.store_id
                    or receipt.get("operation") != "provision"
                    or receipt.get("verified") is not True):
                raise RuntimeError("unverified PostgreSQL provision receipt")
        except BaseException:
            super().close()
            raise


def archive_catalog(workflow, catalog):
    """Adapt only the synthetic roles from the 2026-12-08 archive.

    Auggie is retired for new runs. Use the existing controlled Claude
    profile for the two historical test routes, keeping the writer binding,
    replay packets and the shipped full-mvp-live catalog untouched.
    """
    if workflow['workflow']['id'] not in ('p117_editor', 'p117_archive_continuation'):
        return catalog
    data = json.loads(catalog)
    profiles = data['backend_profiles']
    if (profiles.get('fixture') != {'provider':'auggie', 'mcp':[]}
            or profiles.get('fixture_claude') != {'provider':'claude', 'mcp':[]}):
        raise ValueError('historical fixture profile changed')
    for role in data['agents']:
        if role['backend_profile'] == 'fixture':
            role['backend_profile'] = 'fixture_claude'
    return json.dumps(data)


def archive_query(query):
    """The retained archive module has exactly two diagnostic array joins."""
    for column, key in (('v.record_json', 'output_results'),
                        ('d.discovery_diagnostics_json', 'decisions')):
        legacy = f"JOIN json_each({column},'$.{key}') j"
        if legacy in query:
            return query.replace(legacy,
                f"CROSS JOIN LATERAL jsonb_array_elements({column}::jsonb->'{key}') j(value)"
            ).replace("j.value->>'$.", "j.value->>'")
    return query


@contextmanager
def archive_labs(out):
    """Use the current execution owner for historical input replay, with scoped teardown."""
    from contextlib import ExitStack
    from p117_load_trace import storage_driver
    folder = out.with_name(out.stem + '-postgres')
    folder.mkdir(mode=0o700)
    driver = storage_driver()
    with isolated_postgres(folder) as (_, port), ExitStack() as owners:
        class ArchiveLab(driver.TrialLab):
            def __init__(self, binary, matrix=None):
                super().__init__(binary, port, archive_peer=True)
                if matrix is not None:
                    self.matrix = matrix
                owners.callback(self.close)

            def spawn(self, label, workflow, catalog, fixture, idea_body, **options):
                return super().spawn(label, workflow, archive_catalog(workflow, catalog),
                                     fixture, idea_body, **options)

            def read(self, sql, args=()):
                return super().read(archive_query(sql), args)

            def close(self):
                if not self.root.exists():
                    return
                try:
                    super().close()
                finally:
                    if self.observer is not None:
                        self.observer.close()

        yield ArchiveLab


if __name__ == '__main__':
    with isolated_postgres(Path(sys.argv[1]).resolve(strict=True)):
        sys.exit(subprocess.call(sys.argv[2:]))
