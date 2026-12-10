"""Run the frozen P117 matched historical replay and its restart controls."""

import argparse
import datetime as dt
import json
import platform
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from archive_fixtures import CASES, OUTPUTS, load
from transport import ApiClient, FileClient, compact, encode, sha


HERE = Path(__file__).resolve().parent
NOW = time.perf_counter_ns


def write(path, value):
    path.write_text(json.dumps(value,ensure_ascii=False,indent=2,sort_keys=True)+'\n')


def parse_events(data):
    return [json.loads(line) for line in data.splitlines() if line]


class Episode:
    def __init__(self, path, backend, fixture):
        self.path, self.backend, self.fixture = path, backend, fixture
        self.location = path/('authority.db' if backend=='api' else 'generations')
        self.server = None
        self.events = []
        self.phases = []
        start = NOW()
        client = ApiClient(self.location) if backend=='api' else FileClient(self.location)
        with client:
            scope = fixture['plan']['scope']
            client.put_bundle(scope,'inputs',0,'import-frozen-inputs',fixture['frozen'])
            client.put_bundle(scope,'published',0,'seed-previous-generation',fixture['previous'])
        self.setup_ns = NOW()-start

    def start_authority(self):
        if self.backend=='api' and self.server is None:
            self.server = ApiClient(self.location,stderr=subprocess.PIPE)

    def stop_authority(self, killed=False):
        if self.server is None:
            return
        self.server.close()
        code = self.server.process.returncode
        logs = self.server.process.stderr.read()
        self.server.process.stderr.close()
        if code != (-signal.SIGKILL if killed else 0):
            raise AssertionError(f'authority exit={code}: {logs.decode()[-1500:]}')
        self.events.extend(parse_events(logs))
        self.events.append({'event':'authority_exit','pid':self.server.pid,'code':code,'clock_ns':NOW()})
        self.server = None

    def worker(self, phase, cut='none', *, expect_kill=False, sandbox=True, **extra):
        f = self.fixture
        payload = {}
        if phase=='fresh':
            payload['reject']=f['rejected']
        if phase in ('fresh','resume_draft','replay_commit','stale_review'):
            payload.update(correction=f['correction'],**f['accepted'])
        config = {'backend':self.backend,'phase':phase,'cut':cut,'plan':f['plan'],'editor':f['script'],
                  'fixture':encode(payload),'sandbox':sandbox,**extra}
        self.start_authority()
        pass_fds = ()
        if self.backend=='file':
            config['location']=str(self.location)
        else:
            pass_fds=(self.server.writer.fileno(),self.server.reader.fileno())
            config['api_fds']=[*pass_fds,self.server.pid]
        start = NOW()
        result = subprocess.run([sys.executable,'-B',str(HERE/'worker.py')],input=compact(config),capture_output=True,
                                pass_fds=pass_fds,timeout=30)
        stop = NOW()
        expected = (73 if self.backend=='api' else -signal.SIGKILL) if expect_kill else 0
        if result.returncode != expected:
            raise RuntimeError(f'{phase} backend={self.backend}, worker exit={result.returncode} expected={expected}\n'
                               +result.stderr.decode()[-5400:])
        self.events.extend(parse_events(result.stderr))
        self.phases.append({'phase':phase,'start_ns':start,'end_ns':stop,'ns':stop-start,'worker_exit':result.returncode})
        if expect_kill:
            assert not result.stdout
            self.stop_authority(killed=self.backend=='api')
            return None
        return json.loads(result.stdout)

    def execute(self, cut, repetition, sequence):
        start = NOW()
        self.events.append({'event':'episode_open','clock_ns':start})
        try:
            first = self.worker('fresh',cut,expect_kill=cut!='none')
            published = first
            if cut!='none':
                checkpoint = 'draft_durable_before_accept' if cut=='before' else 'committed_before_response'
                stops=[e for e in self.events if e['event']=='SIGKILL']
                assert len(stops)==1 and stops[0]['checkpoint']==checkpoint
                published=self.worker('resume_draft' if cut=='before' else 'replay_commit')
            checked=self.worker('verify')
            assert checked['publication']==published['receipt'] and checked['draft_id']==published['draft_id']
            if cut=='after':
                assert stops[0]['receipt']==published['receipt']
        finally:
            self.stop_authority()
        end = NOW()
        self.events.sort(key=lambda e:e['clock_ns'])
        if self.backend=='api':
            assert not [e for e in self.events if e['event']=='path_attempt']
            assert all('(deny file-read* file-write*)' in e['enforcement'] for e in self.events if e['event']=='worker_ready')
        ready=[e for e in self.events if e['event']=='worker_ready']
        if cut!='none':
            assert ready[0]['authority_pid']!=ready[1]['authority_pid']
        return {'case':self.fixture['plan']['case'],'run_id':self.fixture['plan']['run_id'],'backend':self.backend,
                'scenario':cut,'repeat':repetition,'sequence':sequence,'setup_ns':self.setup_ns,'wall_ns':end-start,
                'start_ns':start,'end_ns':end,'phases':self.phases,'events':self.events,'downstream':checked}


def probe(directory,fixture,replacement,allow):
    episode=Episode(directory,'api',fixture)
    old=directory/fixture['plan']['old_backlog_relative_path']
    old.parent.mkdir(parents=True)
    old.write_bytes(fixture['frozen']['score_lift_backlog'])
    src=directory/'producer-opaque-tmp'; src.write_bytes(b'pre-existing staging source')
    dst=directory/'renamed-opaque'; dst.write_bytes(b'pre-existing destination')
    ready=[]
    try:
        episode.worker('fresh','before',expect_kill=True)
        held=episode.worker('probe',sandbox=not allow,probe_paths=[str(old),str(src),str(dst)],allow_probes=allow)
        outdated=episode.worker('stale_review',replacement_inputs=encode(replacement['frozen']))
        ready=[e['authority_pid'] for e in episode.events if e['event']=='worker_ready']
        assert ready[0]!=ready[1] and ready[1]==ready[2]
    finally:
        episode.stop_authority()
    results=[e for e in episode.events if e['event']=='probe_result']
    assert len(results)==5 and all(e['success']==allow for e in results)
    assert len({e['pid'] for e in results})==2
    return {'allow':allow,'held':held,'outdated_review':outdated,'authority_pids':ready,
            'events':sorted(episode.events,key=lambda e:e['clock_ns'])}


def ms_total(rows,field):
    return sum(row[field] for row in rows)/1e6


def active_ns(record):
    """Sum nonoverlapping instrumented operations. Include the lost operation through SIGKILL on file."""
    total=sum(e['ns'] for e in record['events'] if e['event']=='end')
    if record['backend']=='file' and record['scenario']!='none':
        killed=next(e for e in record['events'] if e['event']=='SIGKILL')
        begin=next(e for e in reversed(record['events']) if e['event']=='begin' and e['pid']==killed['pid'] and e['clock_ns']<killed['clock_ns'])
        total+=killed['clock_ns']-begin['start_ns']
    return total


def summarize(rows, manifest, probe_controls, start_utc):
    grouped={}
    for case in CASES:
        for cut in ('none','before','after'):
            for backend in ('file','api'):
                group=[r for r in rows if (r['case'],r['scenario'],r['backend'])==(case,cut,backend)]
                assert len(group)==2
                grouped.setdefault(case,{}).setdefault(cut,{})[backend]={
                    'wall_ms':[round(r['wall_ns']/1e6,3) for r in group],
                    'active_measured_operations_ms':[round(active_ns(r)/1e6,3) for r in group],
                    'setup_excluded_ms':[round(r['setup_ns']/1e6,3) for r in group]}
            same=[r for r in rows if r['case']==case and r['scenario']==cut]
            assert all(r['downstream']==same[0]['downstream'] for r in same)
        all_cases=[r['downstream'] for r in rows if r['case']==case]
        assert all(r==all_cases[0] for r in all_cases)
    totals={}
    for label,cases in [('primary',CASES[:3]),('supplement',CASES[3:])]:
        for cut in ('none','before','after'):
            for backend in ('file','api'):
                totals.setdefault(label,{}).setdefault(cut,{})[backend]=[
                    round(ms_total([r for r in rows if r['case'] in cases and r['scenario']==cut and
                                    r['backend']==backend and r['repeat']==rep],'wall_ns'),3) for rep in (1,2)]
    return {'schema':'p117.historical-transport-summary.v1','started_utc':start_utc,
            'completed_utc':dt.datetime.now(dt.timezone.utc).isoformat(),'host':platform.platform(),'macOS':platform.mac_ver()[0],
            'python':sys.version,'sqlite':sqlite3.sqlite_version,'schema_source_sha256':{p.name:sha(p.read_bytes())
            for p in (HERE/'protocol.md',HERE/'transport.py',HERE/'validation.py',HERE/'worker.py',HERE/'observer.py',HERE/'archive_fixtures.py',HERE/'run.py')},
            'episodes':len(rows),'groups':grouped,'group_wall_ms_by_repetition':totals,
            'primary_mandatory':sum(len(manifest['cases'][c]['required']) for c in CASES[:3]),
            'primary_all_current':sum(len(manifest['cases'][c]['all_ids']) for c in CASES[:3]),
            'supplement_mandatory':len(manifest['cases'][CASES[-1]]['required']),
            'supplement_all_current':len(manifest['cases'][CASES[-1]]['all_ids']),
            'bounded_worker_observer':{'api_measured_episodes':sum(r['backend']=='api' for r in rows),
              'api_worker_processes':sum(e['event']=='worker_ready' for r in rows if r['backend']=='api' for e in r['events']),
              'named_attempts':sum(e['event']=='path_attempt' for r in rows if r['backend']=='api' for e in r['events']),
              'probe_outcomes':[[{k:e[k] for k in ('operation','success','errno') if k in e} for e in probe['events']
                                 if e['event']=='probe_result'] for probe in probe_controls]}}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--archives',required=True,type=Path)
    parser.add_argument('--out',type=Path)
    parser.add_argument('--smoke',action='store_true',help='Run only one paired sample with reload and negative controls; no study results written')
    args=parser.parse_args()
    if sys.flags.optimize:
        parser.error('Assertions must be enabled')
    if not args.smoke and args.out is None:
        parser.error('Supply an output directory for the study')
    start=dt.datetime.now(dt.timezone.utc).isoformat()
    manifest,fixtures=load(args.archives,HERE.parent.parent/'2026-12-07-agent-data/measurements.json')
    rows=[]
    with tempfile.TemporaryDirectory(prefix='p117-replay-') as scratch:
        temp=Path(scratch)
        def path(name):
            loc=temp/name; loc.mkdir(); return loc
        if args.smoke:
            for backend in ('file','api'):
                row=Episode(path(backend),backend,fixtures['p070-r4']).execute('after',1,0)
                print(backend,row['downstream']['holds'], row['wall_ns']/1e6)
            result=probe(path('negative'),fixtures['p070-r4'],fixtures['p070-r14'],False)
            print('negative',result['outdated_review'], [e.get('errno') for e in result['events'] if e['event']=='probe_result'])
            return
        for rep in (1,2):
            for index,case in enumerate(CASES):
                for ci,cut in enumerate(('none','before','after')):
                    backends=('file','api') if (index+ci+rep)%2 else ('api','file')
                    for backend in backends:
                        number=len(rows)+1
                        rows.append(Episode(path(f'episode-{number}'),backend,fixtures[case]).execute(cut,rep,number))
        controls=[probe(path('probe-'+str(allow)),fixtures['p070-r4'],fixtures['p070-r14'],allow) for allow in (False,True)]
    summary=summarize(rows,manifest,controls,start)
    args.out.mkdir(parents=True,exist_ok=True)
    write(args.out/'manifest.json',manifest)
    (args.out/'raw.jsonl').write_bytes(b''.join(compact(row)+b'\n' for row in rows))
    write(args.out/'negative-probes.json',controls)
    write(args.out/'summary.json',summary)
    print(json.dumps({'episodes':summary['episodes'],'wall_ms':summary['group_wall_ms_by_repetition'],
                      'observer':summary['bounded_worker_observer']},ensure_ascii=False))


if __name__=='__main__':
    main()
