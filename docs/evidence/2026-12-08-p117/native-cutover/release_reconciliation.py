"""Probe the operator release boundary on a SQLite backup of the recorded native Git crash."""
import argparse
import json
import shlex
import shutil
import sqlite3
import uuid
from pathlib import Path

from common import Lab, digest_file, new_key, version, write
from release_suffix import run_git, utc


def call(fn):
    try:
        return {'result':fn()}
    except RuntimeError as err:
        return {'error':str(err)}


def probe(binary, source, result):
    original = json.loads(source.read_text())
    assert all(original['checks'].values())
    checkpoint = Path(original['fixture_root']).resolve()
    assert checkpoint.parent == Path('/private/tmp') and checkpoint.name.startswith('p117-db-')
    remote = checkpoint/'receiver.git'
    ref = 'refs/heads/'+original['branch']
    rid = original['run_id']
    effect_id = original['before_crash']['id']
    watch = remote/'accepted-ref-updates'
    initial_updates = watch.read_text().splitlines()
    observed = run_git(remote,'rev-parse',ref)
    assert len(initial_updates)==1 and observed==original['received_before_crash']
    lab = Lab(binary)
    try:
        source_db = checkpoint/'control-plane.db'
        with sqlite3.connect(source_db.as_uri()+'?mode=ro',uri=True) as src, sqlite3.connect(lab.database) as dst:
            src.backup(dst)
        objects = source_db.with_name(source_db.name+'.workflow-objects')
        if objects.exists():
            shutil.copytree(objects,lab.database.with_name(lab.database.name+'.workflow-objects'))
        trace = lab.root/'continuation-git-trace.jsonl'
        wrapper = lab.root/'continuation-daemon'
        wrapper.write_text('#!/bin/sh\nexport CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED=true\n'
                           +'export GIT_TRACE2_EVENT='+shlex.quote(str(trace))+'\nexec '+shlex.quote(str(binary))+' "$@"\n')
        wrapper.chmod(0o700)
        lab.binary=wrapper
        result.update(run_id=rid,effect_id=effect_id,receiver_ref=ref,receiver_sha=observed,
                      crash_binary_sha256=original['binary_sha256'],probe_binary_sha256=digest_file(binary))
        lab.start()
        key={'effect_id':effect_id}
        reports_before=sorted(str(p) for p in checkpoint.rglob('reconciliation-report.json'))
        result['effect_before']=lab.client.call('effects.inspect',key)
        result['readback']=lab.client.call('effects.reconcile',key)
        decision={'schema_version':'side_effect_decision_v1','decision':'manual_verified',
                  'operator_notes':'The disposable bare receiver separately confirms this ref and exact commit.',
                  'verified_ref':ref,'verified_commit':observed,'effect_id':effect_id}
        request={**key,'disposition_id':str(uuid.uuid4()),'decision_json':json.dumps(decision,sort_keys=True),
                 'idempotency_key':new_key()}
        result['manual_verification']={'request':request,**call(lambda:lab.client.call('effects.clear_after_manual_verification',request))}
        result['effect_after']=lab.client.call('effects.inspect',key)
        result['records']={n:call(lambda:version(lab.client,rid,'latest',n)) for n in ('git_push_receipt','delivery_receipt')}
        result['accepted_records']=lab.read("""SELECT name,generation,sha256 FROM workflow_output_versions
            WHERE run_id=? AND name IN ('git_push_receipt','delivery_receipt') ORDER BY generation""",(rid,))
        result['settlements']=lab.read('SELECT settlement_status,settlement_source FROM side_effect_settlements WHERE side_effect_id=?',(effect_id,))
        result['receiver_sha_after']=run_git(remote,'rev-parse',ref)
        result['receiver_updates_after']=watch.read_text().splitlines()
        git_events=(json.loads(s) for s in trace.read_text().splitlines()) if trace.exists() else ()
        result['additional_push_invocations']=[e['argv'] for e in git_events if e.get('event')=='start' and e.get('argv',[])[1:2]==['push']]
        reports_after=sorted(str(p) for p in checkpoint.rglob('reconciliation-report.json'))
        result['report_files_before']=reports_before
        result['report_files_after']=reports_after
        assert result['readback']['readback_source']=='side_effects_ledger'
        assert result['readback']['report_details']['receipt'] is None and result['readback']['report_path'] is None
        assert not reports_before and not reports_after
        result['finished']=utc()
        assert result['receiver_updates_after']==initial_updates and result['receiver_sha_after']==observed and not result['additional_push_invocations']
        result['accepted_git_receipt']=any(v['name']=='git_push_receipt' for v in result['accepted_records'])
    finally:
        lab.close()


if __name__=='__main__':
    args=argparse.ArgumentParser(description=__doc__)
    args.add_argument('--binary',type=Path,required=True)
    args.add_argument('--crash',type=Path,required=True)
    args.add_argument('--out',type=Path,required=True)
    opts=args.parse_args()
    result={'scope':'Manual receiver-verified decision on a separate crash database backup.',
            'crash_observation_sha256':digest_file(opts.crash),'scenario_sha256':digest_file(Path(__file__))}
    try:
        probe(opts.binary.resolve(),opts.crash,result)
    except Exception as err:
        result['error']=f'{type(err).__name__}: {err}'
    write(opts.out,result)
    raise SystemExit('error' in result)
