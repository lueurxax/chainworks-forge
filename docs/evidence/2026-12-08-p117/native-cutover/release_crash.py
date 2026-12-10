"""Kill the private Forge daemon after the bare receiver accepts a ref and before its push receipt."""
import argparse
import datetime as dt
import json
import signal
import time
import uuid
from pathlib import Path

from common import digest_file, outcome, wait_for, write
from release_suffix import HERE as SUFFIX, SOURCE, run_arm, run_git, utc


def crash(lab, remote, row, approval):
    rid = row['run_id']
    log = remote/'accepted-ref-updates'
    release_hook = remote/'release-hook'
    hook_done = remote/'returned-hook'
    hook = remote/'hooks/post-receive'
    with hook.open('a') as f:
        # A bounded receiver wait also allows cleanup if the fixture runner fails.
        f.write('n=0\nwhile [ ! -e release-hook ] && [ "$n" -lt 300 ]; do n=$((n+1)); sleep 0.1; done\n')
        f.write('touch returned-hook\n')
    row['approval'] = {'time':utc(), 'request':approval, 'reply':lab.client.call('approvals.resolve',approval)}
    wait_for(lambda: log.exists() and log.read_text().strip(), timeout=40, description='bare Git post-receive')
    ref = 'refs/heads/'+row['branch']
    row['received_before_crash'] = run_git(remote, 'rev-parse', ref)
    assert log.read_text().split()[1] == row['received_before_crash'] and not hook_done.exists()
    def effect():
        return lab.read("""SELECT id,stage_execution_id,agent_execution_id,status,external_write_attempted,
                                  lease_expires_at,last_error_kind,settlement_txn_id
                           FROM side_effects WHERE run_id=? AND effect_kind='git_push'""",(rid,))[0]
    def receipts():
        return lab.read("""SELECT name,generation FROM workflow_output_versions WHERE run_id=?
                           AND name IN ('git_push_receipt','delivery_receipt') ORDER BY generation""",(rid,))
    row['before_crash'] = effect()
    row['receipts_before_crash'] = receipts()
    assert row['before_crash']['external_write_attempted'] == 1
    assert row['before_crash']['status'] == 'executing' and not row['receipts_before_crash']
    try:
        row['crash_time'] = utc()
        lab.process.kill()  # This is the exact private Popen handle, not the receiver or its process group.
        row['daemon_exit'] = lab.process.wait(timeout=4)
        assert row['daemon_exit'] == -signal.SIGKILL
    finally:
        release_hook.touch()
    wait_for(hook_done.exists, timeout=5, description='receiver hook exit')
    expiry = dt.datetime.fromisoformat(row['before_crash']['lease_expires_at'])
    wait_for(lambda: dt.datetime.now(dt.timezone.utc) > expiry, timeout=45, interval=.3, description='original release lease expiry')
    lab.start()
    row['restarted_at'] = utc()
    row['approval_replay'] = lab.client.call('approvals.resolve',approval)
    retry = {'stage_execution_id':row['before_crash']['stage_execution_id'], 'caller_request_id':str(uuid.uuid4())}
    try:
        row['retry'] = {'request':retry,'reply':lab.client.call('stages.retry',retry)}
    except RuntimeError as err:
        row['retry'] = {'request':retry,'error':str(err)}
    # Give the ordinary executor several scheduler cycles after both commands.
    time.sleep(6)
    row['finished'] = utc()
    row['outcome'] = outcome(lab,rid)
    row['after_recovery'] = effect()
    row['all_effects'] = lab.read('SELECT effect_kind,status FROM side_effects WHERE run_id=? ORDER BY created_at',(rid,))
    row['queue_errors'] = lab.read('SELECT kind,last_error FROM work_items WHERE run_id=? AND last_error IS NOT NULL',(rid,))
    row['receipts_after_recovery'] = receipts()
    row['receiver_updates'] = log.read_text().splitlines()
    row['received_after_recovery'] = run_git(remote,'rev-parse',ref)
    events = (json.loads(s) for s in (lab.root/'git-trace.jsonl').read_text().splitlines() if s)
    row['git_push_invocations'] = [e['argv'] for e in events if e.get('event')=='start' and e.get('argv',[None,None])[1:2]==['push']]
    row['checks'] = {
        'accepted_ref_before_sigkill':row['daemon_exit']==-signal.SIGKILL and row['received_before_crash']==row['received_after_recovery'],
        'one_bare_ref_update':len(row['receiver_updates'])==1,
        'one_git_push_invocation':len(row['git_push_invocations'])==1,
        'same_unresolved_push':row['before_crash']['id']==row['after_recovery']['id']
            and row['after_recovery']['status'] in ('executing','externally_observed','needs_reconciliation')
            and row['after_recovery']['settlement_txn_id'] is None,
        'no_unverified_receipts':not row['receipts_after_recovery'],
        'no_downstream_release':all(e['effect_kind'] in ('git_commit','git_push') for e in row['all_effects']),
        'operator_retry_held':'error' in row['retry'] or row['retry'].get('reply',{}).get('status')=='rejected',
        'run_held':row['outcome']['state']=='state_11_manual_release' and row['outcome']['status']!='completed',
    }
    assert all(row['checks'].values()),row['checks']


if __name__ == '__main__':
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('--binary',type=Path,required=True)
    args.add_argument('--out',type=Path,required=True)
    args.add_argument('--keep-private',action='store_true')
    opts = args.parse_args()
    binary = opts.binary.resolve()
    result = {'scope':'Separate synthetic API release crash after physical Git acceptance.',
              'binary_sha256':digest_file(binary),'workflow_sha256':digest_file(SOURCE),
              'release_setup_sha256':digest_file(SUFFIX),'scenario_sha256':digest_file(Path(__file__))}
    try:
        run_arm(binary,'api',result,opts.keep_private,crash)
    except Exception as err:
        result['error']=f'{type(err).__name__}: {err}'
    write(opts.out,result)
    raise SystemExit('error' in result)
