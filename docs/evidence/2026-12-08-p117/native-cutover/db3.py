"""Run the earlier eight-command crash interlock unchanged against the frozen candidate."""
import argparse
from pathlib import Path
from common import EVIDENCE, digest_file, write
from restart import experiment


def run(binary, destination):
    report=experiment(binary)
    report['source']='Frozen native candidate, real operator MCP on two isolated loopback daemons.'
    report['binary_sha256']=digest_file(binary)
    report['original_runner_sha256']=digest_file(EVIDENCE/'db/restart.py')
    report['checks']={'all_initial_control_acknowledged':all(c['status']=='accepted' and c['same_request_id'] for c in report['control_responses']),
          'all_redeliveries_acknowledged':all(c['status']=='accepted' and c['same_request_id'] for c in report['redeliveries']),
          'all_eight_unique_and_state_verified':all(c['unique_completed'] and c['state_verified'] for c in report['after_replay']),
          'matches_clean_control':report['normalized_control_matches']}
    write(destination,report)


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__); p.add_argument('--binary',type=Path,required=True); p.add_argument('--out',type=Path,required=True)
    a=p.parse_args()
    if a.out.exists(): raise SystemExit('result exists')
    run(a.binary,a.out)
