"""Recalculate the per-run, per-wave source bytes in complete registered load windows."""
import argparse
import collections
import math
from pathlib import Path

from common import digest_file, read, sha, write
from load import body, sources


def expected_workload(documents,tier):
    expected={}
    quantities=collections.Counter()
    sizes={}
    for run in range(tier):
        for wave in range(4):
            for lane,name in enumerate(('history_alpha','history_beta')):
                data=body(documents,run,wave,lane)
                digest=sha(data)
                expected[run,f'wave_{wave}',name]=digest
                quantities[len(data)]+=1
                sizes[digest]=len(data)
    return expected, {'records':len(expected),'logical_bytes':sum(n*c for n,c in quantities.items()),
                      'size_distribution':dict(quantities),'unique_objects':len(sizes),'unique_bytes':sum(sizes.values())}


def inspect(raw,expected,workload):
    tier=raw['tier']
    ordered=[r['run_id'] for r in raw['workload_frozen_transports']]
    assert len(set(ordered))==tier
    expected_mode='versioned_api' if raw['mode']=='api' else 'files'
    assert all(r['effective']==r['expected']==expected_mode for r in [*raw['workload_frozen_transports'],*raw['operator_frozen_transports']])
    visited={}
    generations=collections.defaultdict(list)
    physical_reads=0
    for publication in raw['publications']:
        rid=publication['run_id']
        key=(ordered.index(rid),publication['stage'],publication['name'])
        assert key not in visited
        assert publication['sha256']==expected[key]
        visited[key]=publication['sha256']
        if expected_mode=='versioned_api':
            generations[rid].append(publication['generation'])
        else:
            assert publication['native_capture_sha256']==publication['observed_file']['sha256']==expected[key]
            physical_reads+=publication['post_registration_observation_matches_source']
    assert visited==expected
    if expected_mode=='versioned_api':
        assert all(sorted(v)==list(range(1,9)) for v in generations.values())
        assert len(raw['submissions'])==workload['records']
        assert sum(d['duplicate_equal'] is True for d in raw['submissions'])==2*tier
        assert raw['native_objects']['unique_objects']==workload['unique_objects'] and raw['native_objects']['unique_bytes']==workload['unique_bytes']
    rows=raw['operator']
    followed={r['run_id']:r for r in raw['operator_followthrough']}
    assert len(rows)==len({r['request_id'] for r in rows})==len(followed)==40
    assert all(r['run_id'] in followed and followed[r['run_id']]['command']==r['command'] and followed[r['run_id']]['verified'] for r in rows)
    assert sum(r['accepted'] and r['journal_unique'] and r['state_verified'] for r in rows)==40
    reader=raw['reader']
    assert max(n for _,n in [*raw['wal_samples'],*raw['wal_drain_samples']])==reader['whole_workload_wal_peak_bytes']
    counts=raw['accepted_count_samples']+raw['drain_accepted_count_samples']
    all_at=min(t for t,v in counts if v==workload['records'])
    observed=max(v for t,v in counts if t<=10000)
    pending=[r for r in rows if r['send_ms']<=reader['release_ms']<=r['reply_ms']]
    last=max((r['reply_ms']-reader['release_ms'] for r in pending),default=0)
    assert len(pending)==reader['outstanding_at_release'] and math.isclose(last,reader['last_outstanding_reply_after_release_ms'])
    offsets=sorted(r['send_ms']-r['scheduled_ms'] for r in rows)
    sample_times=[t for t,_ in raw['wal_samples']]
    sample_gaps=sorted(b-a for a,b in zip(sample_times,sample_times[1:]))
    return {'native_source_bytes_matched':len(visited),'actual_frozen_workload_runs':len(ordered),
            'actual_frozen_operator_targets':len(raw['operator_frozen_transports']),
            'complete_followthrough':len(followed),'distinct_accepted_command_ids':len(rows),
            'agent_concurrency_at_barrier':raw['initial_live_provider_processes'],'provider_mix':raw['initial_native_provider_mix'],
            'received_within_first_ten_seconds':observed,'all_source_records_observed_by_s':round(all_at/1000,3),
            'initial_average_records_per_s':round(observed/10,3),
            'host_loadavg_at_start':raw['host_load_average_at_start'],'host_loadavg_after_drain':raw['host_load_average_after_drain'],
            'operator_send_schedule_lateness_ms':{'p95':round(offsets[math.ceil(.95*len(offsets))-1],3),'max':round(offsets[-1],3)},
            'main_interval_wal_sample_gap_ms':{'p95':round(sample_gaps[math.ceil(.95*len(sample_gaps))-1],3),'max':round(sample_gaps[-1],3)},
            'average_records_per_s_until_last':round(1000*workload['records']/all_at,4),
            'exact_generations_per_run':8 if generations else None,'native_object_placement':raw['native_objects'],
            'exact_file_execution_hashes':len(visited) if not generations else None,
            'post_registration_file_samples_matching_own_execution':physical_reads if not generations else None,
            'http_outstanding_at_reader_release':len(pending),'last_outstanding_reply_after_release_ms':round(last,3)}


def main(args):
    directory=args.directory
    documents=sources(args.archive)
    reg=read(directory/'registration.json')
    assert digest_file(args.archive)==reg['archive_sha256'][args.archive.name]
    answer={'binary_sha256':reg['binary_sha256'],'source_archive_sha256':digest_file(args.archive),
            'posthoc_verifier_sha256':digest_file(Path(__file__)),'profiles':{}}
    for tier,place,orders in [(10,directory,('AF','FA','AF')),(1,directory/'control-one',('FA',))]:
        expected,workload=expected_workload(documents,tier)
        profile=answer['profiles'][str(tier)]={'workload':workload,'windows':{}}
        for num,order in enumerate(orders,1):
            for mode in order:
                path=place/f'load-{num}-{mode}.json'
                raw=read(path)
                assert raw['binary_sha256']==reg['binary_sha256'] and raw['tier']==tier
                profile['windows'][path.name]={'sha256':digest_file(path),**inspect(raw,expected,workload)}
    write(directory/'load-verification.json',answer)


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory',type=Path)
    parser.add_argument('--archive',type=Path,required=True)
    main(parser.parse_args())
