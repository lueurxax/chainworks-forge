"""Recheck raw window events and aggregate only independently verified operator effects."""
import argparse
import collections
from pathlib import Path
from common import read, write
from measure import percentile


def summarize(directory,tier=10,orders=('AF','FA','AF')):
    windows=[]
    controls={}
    for i,order in enumerate(orders,1):
        for arm in order:
            path=directory/f'load-{i}-{arm}.json'
            raw=read(path)
            result={'file':path.name,'mode':raw['mode'],'source_sha256':raw['binary_sha256'],'repetition':i,
                    'commands':{},'publication_count':len(raw['publications']),
                    'file_or_api_hashes':{},'registered':raw['registered_work_bundles']}
            assert raw['tier']==tier and raw['registered_work_bundles']==len(raw['publications'])==8*tier
            result['operator_followthrough']=sum(r['verified'] for r in raw['operator_followthrough'])
            assert result['operator_followthrough']==40
            for pub in raw['publications']:
                acc=result['file_or_api_hashes']
                k=(pub['stage']+'/'+pub['name']+'/'+pub['sha256'])
                acc[k]=acc.get(k,0)+1
            for cmd in ('approve','retry'):
                rows=[r for r in raw['operator'] if r['command']==cmd]
                verified=[r for r in rows if r['accepted'] and r['journal_unique'] and r['state_verified']]
                assert len(rows)==20 and len({r['ordinal'] for r in rows})==20
                timing={f'p{p}':percentile([r['latency_ms'] for r in verified],p) for p in (95,99)}
                assert timing==raw['latencies_ms'][cmd]
                result['commands'][cmd]={**timing,'n':len(rows),'verified':len(verified),
                    'errors':sum(not r['accepted'] for r in rows),'timeouts':sum(bool(r.get('timeout')) for r in rows),
                    'busy':sum(bool(r.get('busy')) for r in rows),'unverified':len(rows)-len(verified),
                    'writer_traced':sum('queue_wait_ms' in r for r in rows),
                    'queue_wait_p95_ms':percentile([r['queue_wait_ms'] for r in rows if 'queue_wait_ms' in r],95),
                    'lock_wait_p95_ms':percentile([r['lock_wait_ms'] for r in rows if 'lock_wait_ms' in r],95)}
                settled=[r['from_send_ms'] for r in raw['operator_followthrough'] if r['command']==cmd and 'from_send_ms' in r]
                if settled:
                    result['commands'][cmd]['followthrough_from_send_ms']={f'p{p}':percentile(settled,p) for p in (50,95,99)}
            mon=raw['process_samples']; reader=raw['reader']
            outstanding=[r for r in raw['operator'] if r['send_ms']<=reader['release_ms']<=r['reply_ms']]
            last_after=max((r['reply_ms']-reader['release_ms'] for r in outstanding),default=0)
            assert len(outstanding)==reader['outstanding_at_release'] and last_after==reader['last_outstanding_reply_after_release_ms']
            result.update(wal_baseline=reader['baseline_bytes'],wal_pinned_peak=reader['pinned_peak_bytes'],
                wal_peak=reader['window_peak_bytes'],wal_growth=reader['pinned_peak_bytes']-reader['baseline_bytes'],
                whole_workload_wal_peak=reader['whole_workload_wal_peak_bytes'],
                wal_warning=reader['whole_workload_wal_peak_bytes']>=128*2**20,exact_pinned=reader['exact_while_pinned'],
                http_outstanding_at_reader_release=len(outstanding),last_outstanding_reply_after_release_ms=round(last_after,3),
                writer_queue_bounds_at_reader_release=reader['queue_depth_lower_upper_at_release'],
                native_objects=raw.get('native_objects'),
                run_min=min(x['active_runs'] for _,x in mon),run_max=max(x['active_runs'] for _,x in mon),
                agent_min=min(x['active_agents'] for _,x in mon),agent_max=max(x['active_agents'] for _,x in mon),
                sampled_accepted_within_10s=max((v for t,v in raw['accepted_count_samples'] if t<=10000),default=0),
                all_accepted_by_ms=min((t for t,v in raw['accepted_count_samples']+raw['drain_accepted_count_samples'] if v>=raw['registered_work_bundles']),default=None),
                last_provider_finish_ms=max(p['at_ms'] for p in raw['provider_finishes']),
                errors=raw['fixture_errors'],repeat_checks=sum(x['duplicate_equal'] is True for x in raw['submissions']))
            if arm=='F':
                result['exact_file_capture_receipts']=sum(p.get('native_capture_sha256')==p['sha256'] for p in raw['publications'])
                result['post_registration_file_samples_matched']=sum(p.get('post_registration_observation_matches_source') is True for p in raw['publications'])
            peak=max(v for _,v in raw['wal_samples'])
            assert peak==result['wal_peak']
            if arm=='F': controls[i]=result['file_or_api_hashes']
            windows.append(result)
    comparisons=[x.pop('file_or_api_hashes')==controls[x['repetition']] for x in windows]
    identical=all(comparisons)
    assert len({w['source_sha256'] for w in windows})==1
    limits={cmd:{f'p{p}':max(x['commands'][cmd][f'p{p}'] for x in windows if x['mode']=='files') for p in (95,99)} for cmd in ('approve','retry')}
    for w in windows:
        for k,r in w['commands'].items():
            r['below_2s_p95']=r['p95']<2000
            if w['mode']=='api': r['inside_file_percentiles']=all(r[p]<=v for p,v in limits[k].items())
    return {'tier':tier,'repetitions':len(orders),'matched_publications':identical,'binary_sha256':windows[0]['source_sha256'],'file_ceiling_ms':limits,
        'accepted_commands':sum(r['verified'] for w in windows for r in w['commands'].values()),
        'errors_or_unverified':sum(r['unverified'] for w in windows for r in w['commands'].values()),
        'max_main_wal_bytes':max(w['whole_workload_wal_peak'] for w in windows),'all_below_warning':all(not w['wal_warning'] for w in windows),
        'all_below_2s':all(r['below_2s_p95'] for w in windows for r in w['commands'].values()),
        'all_api_inside_file_ceiling':all(r['inside_file_percentiles'] for w in windows if w['mode']=='api' for r in w['commands'].values()),
        'windows':windows}


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('directory',type=Path)
    p.add_argument('--single-run',action='store_true',help='Use the single registered files/API pair at 1 active run')
    args=p.parse_args()
    result=summarize(args.directory,1,('FA',)) if args.single_run else summarize(args.directory)
    write(args.directory/'load-summary.json',result)
