"""P117 DB2. Measure search and writer drain separately from the unperturbed DB1 windows."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import secrets
from p117_postgres import isolated_postgres, lock_command_runs
import threading
import time

from p117_evidence import sha256, verify_candidate
from p117_load_trace import command_identity, epoch_ms, require, storage_driver, verify_writer, writer_timings

WAVES = 6
READER_MS = 4000
# Admission allows a command two seconds. Leave it time to finish.
READER_LIMIT_MS = 5200
QUEUE_PROOF_MS = 100
POSTGRES = 'postgresql_v1'
OWNER = runpy.run_path(str(Path(__file__).with_name('review-storage-attestation.py')))


def search_protocol():
    return {'version':'p117_marked_search_postgresql_v4', 'scope':'additional API window per tier, separate from DB1',
            'fixture_enabled':os.environ.get('CHAINWORKS_P117_DB2_DOCKER')=='1',
            'fixture_image':OWNER['IMAGE'], 'placement':POSTGRES, 'publication_waves':WAVES,
            'publication_schedule':'P115 two real ACP peers per run at 1 + 2 * wave + .35 * run seconds',
            'reader_release':{'earliest_ms':READER_MS,'latest_ms':READER_LIMIT_MS,
                              'condition':'the daemon reports an operator command waiting to execute',
                              'waiting_ms':QUEUE_PROOF_MS}, 'operator_pairs':2,
            'interlocks':'hold the private search index through paired miss/exact/miss, hold four operator control_runs rows for simultaneous commands at reader release',
            'search':'review_history.search.v1 by accepted run, source name, producing generation and SHA256',
            'agent_history':'after DB2 sampling, run-scoped agent searches the same marked generation',
            'limit_ms':30000, 'wal_warning_bytes':128*1024*1024}


@contextmanager
def private_backend(directory):
    """Use only the P115 gate's cached test image. Never read a configured service address."""
    directory.mkdir(mode=0o700)
    with isolated_postgres(directory) as (_, port):
        yield port


def accepted(lab, runs):
    return lab.read("""SELECT a.event_id,a.run_id,a.generation,v.name,v.sha256,g.agent_execution_id,
                              s.stage_id,r.backend
                       FROM review_storage_acceptances a
                       JOIN workflow_output_generations g USING(run_id,generation)
                       JOIN workflow_output_versions v USING(run_id,generation)
                       JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=a.run_id
                       JOIN review_storage_routes r ON r.run_id=a.run_id
                       WHERE a.run_id IN (""" + ','.join('?' for _ in runs) + """)
                         AND v.name IN ('proposal_review_alpha','proposal_review_beta') ORDER BY a.event_id""",runs)


def exact_read(driver, lab, mark):
    item = driver.version(lab.client,mark['run_id'],mark['generation'],mark['name'])
    digest = hashlib.sha256(item['content'].encode()).hexdigest()
    require(item['name']==mark['name'] and item['generation']==mark['generation']
            and item['agent_execution_id']==mark['agent_execution_id'] and item['sha256']==mark['sha256']==digest,
            'authorized exact bytes, generation or producer differ')
    return digest


def page_matches(page, mark):
    expected = {'run_id':mark['run_id'],'name':mark['name'],'source_sha256':mark['sha256'],
                'producing_generation':mark['generation']}
    return any(hit['run_id']==mark['run_id'] and hit['producing_generation']==mark['generation']
               and expected in hit['sources'] for hit in page['hits'])


_QUEUE = re.compile(r'\bPostgreSQL command (queued|executing)\b')
_OPERATION = re.compile(r'\bdb_operation="command\.(?:ResolveApproval|RetryStage)"')
_FINGERPRINT = re.compile(r'\bwrite_id_hash=([0-9a-f]{16})\b')
_COLOR = re.compile(r'\x1b\[[\d;]*m')


def track_queue(entered, lines, epoch):
    """Keep the entry time of every operator command that has not begun to execute."""
    for raw in lines:
        if b'PostgreSQL command ' not in raw:
            continue
        line = _COLOR.sub('',raw.decode(errors='replace'))
        event = _QUEUE.search(line)
        if not event or not _OPERATION.search(line):
            continue
        key = _FINGERPRINT.search(line)
        require(key, 'unidentified operator queue event')
        if event[1]=='queued':
            require(key[1] not in entered, 'operator command entered the queue twice')
            entered[key[1]] = epoch_ms(line.split(' ',1)[0])-epoch*1000
        else:
            entered.pop(key[1],None)


def await_waiting_commands(lab, offset, epoch, now):
    """End the long read only while the daemon itself reports a waiting command.

    A clock cannot place the commands. Their preflight takes longer with more
    active runs, so a fixed release can precede their arrival in the queue.
    Verification still derives the queue from the committed command trace.
    """
    entered,tail = {},b''
    while True:
        with (lab.root/'daemon.log').open('rb') as stream:
            stream.seek(offset)
            chunk = stream.read()
        offset += len(chunk)
        *lines,tail = (tail+chunk).split(b'\n')
        track_queue(entered,lines,epoch)
        at = now()
        waiting = sorted(key for key,start in entered.items() if at-start>=QUEUE_PROOF_MS)
        if at>=READER_LIMIT_MS or (waiting and at>=READER_MS):
            return waiting
        time.sleep(.02)


def search_sample(lab,runs,result,now):
    mark = result['marked']
    before = len(accepted(lab,runs))
    start = now()
    page = lab.client.call('review_history.search.v1', {
        'run_id':mark['run_id'],'query':'проверка','language':'ru','limit':100})
    end = now()
    require(page.get('next_cursor') is None and len(page['hits'])==page['total'], 'incomplete search page')
    sample = {'start_ms':start,'end_ms':end, 'coverage':page['coverage'],'position':page['position'],
              'hits':[{k:h[k] for k in ('run_id','producing_generation','sources')} for h in page['hits']],
              'accepted_before':before,'accepted_count':len(accepted(lab,runs))}
    result['search'].append(sample)
    return page_matches(sample,mark)


def collect(driver, lab, tier, out):
    first = driver.ready_fixture(lab, 0, POSTGRES, waves=WAVES)
    original, = lab.read(driver.PG['BINDING'])
    targets = lab.command_targets(2, 'p117-marked')
    driver.postgres_operator_plans(lab, first[0], targets)
    lab.start()
    require(lab.read(driver.PG['BINDING']) == [original], 'operator setup changed store')
    runs = [driver.release_fixture(lab, first)]
    runs.extend(driver.fixture(lab, n, POSTGRES, waves=WAVES) for n in range(1, tier))
    ids = [rid for rid, _, _ in runs]
    out['runs'] = ids
    out['saturation'] = driver.wait_for(lambda:driver.observe_saturation(lab,ids),timeout=120,
                                        description='marked search native ACP saturation')
    # Admission and schema creation must finish before the disposable index is held.
    lab.client.call('review_history.search.v1',{'run_id':ids[0],'query':'проверка','language':'ru','limit':100})
    commands = [(kind,case,driver.Client(lab.port,lab.token)) for pair in targets for kind,case in pair.items()]
    zero = time.monotonic()+.3
    epoch = time.time()+(zero-time.monotonic())
    out.update(start_wall_epoch=epoch,wal_samples=[],search=[],operator=[],health=[])
    now = lambda:round((time.monotonic()-zero)*1000,3)
    done = threading.Event()

    def sample_wal():
        while not done.is_set():
            out['wal_samples'].append([now(),lab.retained_wal()])
            done.wait(.025)

    with ThreadPoolExecutor(max_workers=5) as pool:
        sampler = pool.submit(sample_wal)
        try:
            # This cluster belongs exclusively to this synthetic window.
            # SHARE permits search reads while delaying projection inserts.
            with (closing(lab.connection(read_only=False)) as projection,
                  closing(lab.connection()) as reader,
                  closing(lab.connection(read_only=False)) as hold):
                projection.execute('BEGIN')
                projection.execute('LOCK TABLE public.review_storage_search_segments IN SHARE MODE')
                reader.execute('BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY')
                reader.execute('SELECT count(*) FROM command_journal').fetchone()
                driver.publish_window_start(lab.root,zero)
                time.sleep(max(0,zero+2-time.monotonic()))
                driver.observe_global_writer_health(lab,out['health'])
                time.sleep(max(0,zero+3.7-time.monotonic()))
                # No synthetic records. Delay only writer ownership so a quiet
                # machine has a nonempty operator queue at the registered mark.
                hold.execute('BEGIN')
                out['locked_targets'] = lock_command_runs(hold, [case for _, case, _ in commands])
                logged = (lab.root/'daemon.log').stat().st_size
                futures = [pool.submit(driver.command_request,client,case,zero,3.8,kind,i//2)
                           for i,(kind,case,client) in enumerate(commands)]
                out['waiting_at_release'] = await_waiting_commands(lab,logged,epoch,now)
                cohort = accepted(lab,ids)
                require(cohort, 'no accepted review source at reader release')
                out.update(marked=cohort[-1],accepted_at_release=len(cohort))
                reader.rollback()
                out['release_ms'] = now()
                # Bound the cross-clock conversion used for writer queue membership.
                out['release_wall_ms'] = (time.time()-epoch)*1000
                hold.rollback()
                out['writer_released_ms'] = now()
                search_sample(lab,ids,out,now)
                out['lag_read'] = {'start_ms':now(),'sha256':exact_read(driver,lab,out['marked']),'end_ms':now()}
                search_sample(lab,ids,out,now)
                projection.rollback()
                out['projection_released_ms'] = now()

            total = tier * WAVES * 2
            while now()-out['release_ms']<=30000:
                if search_sample(lab,ids,out,now) and out['search'][-1]['accepted_before']>len(cohort):
                    break
                time.sleep(.1)
            driver.observe_global_writer_health(lab,out['health'])
            replies = [(kind,case,future.result()) for (kind,case,_),future in zip(commands,futures)]
            traces = writer_timings(lab,0,epoch_zero=epoch)
            for kind,case,row in replies:
                out['operator'].append(row)
                journal_ok,state_ok,jid = driver.verify(lab,case,kind)
                require(journal_ok and state_ok and jid, 'marked command lacks a committed result')
                row.update(command_identity(case,kind,jid))
                row.update(traces[row['write_id_hash']])
                require(row['storage'] == 'postgresql', 'unexpected command owner')
            rows = driver.wait_for(lambda: (events if len(events:=accepted(lab,ids))>=total else None),
                                   timeout=180,interval=.1,description='marked workload completion')
            out['publications'] = rows
            out['clock_drift_ms'] = (time.time()-epoch)*1000-now()
            driver.observe_global_writer_health(lab,out['health'],phase='completion')
            expected = {(rid,stage,name):digest for rid,_,hashes in runs for (stage,name),digest in hashes.items()}
            for row in rows:
                row['expected_sha256'] = expected[row['run_id'],row['stage_id'],row['name']]
                row['observed_sha256'] = exact_read(driver,lab,row)
            require(not driver.native_work_item_failures(lab,set()), 'marked workload contains failed native work')
        finally:
            done.set()
            sampler.result()


def marked_commands(data):
    release = data['release_ms']
    uncertainty = max(1,abs(release-data['release_wall_ms']),abs(data['clock_drift_ms']))
    commands = data['operator']
    require(len(commands)==len({r['request_id'] for r in commands})==len({r['journal_id'] for r in commands})==4
            and len({r['run_id'] for r in commands}) == 4
            and data['locked_targets'] == sorted(r['run_id'] for r in commands)
            and {(r['kind'],r['ordinal']) for r in commands}=={(k,i) for k in ('approve','retry') for i in range(2)},
            'marked command cohort differs')
    queued = []
    for row in commands:
        verify_writer(row)
        require(row['accepted'] and row['kind']==row['command'] and not any(row.get(k) for k in ('busy','timeout','error'))
                and row['send_ms']<=release<=row['reply_ms'], 'marked operator request missing or rejected')
        require(max(row['reply_ms'],row['writer_commit_ms'])-release<=30000, 'command drain exceeded 30 seconds')
        # The writer logs a whole-millisecond floor. Count only unambiguous
        # waiters. Also require *every* in-flight reply to meet the deadline.
        start = row['writer_execution_start_ms']
        if start-row['queue_wait_ms']<=release-uncertainty and start>=release+uncertainty:
            queued.append(row['request_id'])
    require(queued, 'no proven queued writer at reader release')
    proven = {r['write_id_hash'] for r in commands if r['request_id'] in queued}
    require(READER_MS<=release and proven & set(data['waiting_at_release']),
            'reader release did not follow an observed waiting command')
    return queued


def verify_observations(data,tier):
    ids,mark,rows = data['runs'],data['marked'],data['publications']
    count = data['accepted_at_release']
    require(len(set(ids))==len(ids)==tier and len(data['saturation']['peers'])==2*tier,'missing native saturation')
    total = tier*WAVES*2
    require(0<count<total and len(rows)==len({r['event_id'] for r in rows})==total
            and [r['event_id'] for r in rows]==sorted(r['event_id'] for r in rows)
            and all(rows[count-1][k]==mark[k] for k in ('run_id','generation','event_id','name','sha256','agent_execution_id')),
            'marked generation not in the accepted prefix')
    require({(r['run_id'],r['generation']) for r in rows}=={(rid,i) for rid in ids for i in range(1,2*WAVES+1)}
            and len({r['agent_execution_id'] for r in rows})==total
            and all(r['backend']==POSTGRES and r['expected_sha256']==r['sha256']==r['observed_sha256'] for r in rows),
            'registered native publications, producers or checksums differ')
    peak = max(v for _,v in data['wal_samples'])
    require(peak<128*1024*1024, 'PostgreSQL WAL reached 128 MiB')
    queued = marked_commands(data)
    searches,lag = data['search'],data['lag_read']
    release = data['release_ms']
    require(len(searches)>=3 and not any(page_matches(page,mark) for page in searches[:2])
            and release<=searches[0]['start_ms']<=searches[0]['end_ms']<=lag['start_ms']<=lag['end_ms']
            <=searches[1]['start_ms']<=searches[1]['end_ms']<=data['projection_released_ms']
            and lag['sha256']==mark['sha256'], 'no exact pinned read bracketed by authorized search misses')
    visible = [s for s in searches[2:] if data['projection_released_ms']<=s['start_ms']<=s['end_ms']
               and s['end_ms']-release<=30000 and count<s['accepted_before']<=s['accepted_count']<total
               and page_matches(s,mark)]
    require(visible,'marked source did not appear under continuing publication within 30 seconds')
    return {'queued_request_ids':queued,'wal_peak_bytes':peak, 'verified_publications':total,
            'last_pending_reply_ms':max(r['reply_ms'] for r in data['operator'])-release,
            'visible_during_publication_ms':visible[0]['end_ms']-release}


def agent_history(driver, lab, mark):
    """Read the marked history through a run-scoped client after DB2 sampling."""
    # The disposable lab owns this test configuration and all of its callers.
    # Publish a new fixture principal atomically via the normal reload path.
    require(lab.auth == lab.root / 'auth' / 'principals.json' and not lab.auth.is_symlink(),
            'expected a private fixture principal table')
    grant = {'id':'p117-history-reader', 'class':'agent', 'run_scope':[mark['run_id']]}
    fixture = {'schema_version':1, 'principals':[
        {'id':'p117-isolated-operator', 'class':'operator', 'token':lab.token}]}
    require(json.loads(lab.auth.read_bytes()) == fixture, 'unexpected fixture principal table')
    token = secrets.token_urlsafe(32)
    fixture['principals'].append({**grant, 'token':token})
    destination = lab.auth.with_suffix('.next')
    with os.fdopen(os.open(destination,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600),'w') as stream:
        json.dump(fixture,stream)
    destination.replace(lab.auth)

    def connected():
        try:
            return driver.Client(lab.port,token)
        except RuntimeError as err:
            # The private daemon can report a pending reload at either layer.
            # Only initialization polls. Never retry a rejected history request.
            error = str(err)
            if error.startswith('HTTP 401:') or re.fullmatch(
                r"\{'code': -32000, 'message': 'unauthorized', 'data': \{'request_id': '[0-9a-f-]{36}'\}\}",
                error,
            ):
                return None
            raise

    reader = driver.wait_for(connected, interval=.25, timeout=12, description='fixture agent registration')
    args = {'run_id':mark['run_id'], 'query':'проверка', 'language':'ru', 'limit':100}
    page = reader.call('review_history.search.v1',args)
    return {'principal':grant, 'method':'review_history.search.v1', 'arguments':args,
            'total':page['total'], 'complete':page.get('next_cursor') is None,
            'hits':[{k:h[k] for k in ('run_id','producing_generation','sources')} for h in page['hits']]}


def verify_agent_history(record, mark):
    rid = mark['run_id']
    require(record['principal'] == {'id':'p117-history-reader','class':'agent','run_scope':[rid]}
            and record['method'] == 'review_history.search.v1'
            and record['arguments'] == {'run_id':rid,'query':'проверка','language':'ru','limit':100},
            'history search did not use the registered run-scoped agent')
    require(record['complete'] and len(record['hits']) == record['total']
            and page_matches(record,mark)
            and all(hit['run_id']==rid and hit['sources']
                    and all(s['run_id']==rid for s in hit['sources']) for hit in record['hits']),
            'agent history does not resolve the marked source within its run')
    return {'passed':True,'hits':record['total'],'run_id':rid,'generation':mark['generation']}


def search_trial(binary,digest,tier,path):
    verify_candidate(binary,digest)
    require(not path.exists(), 'refusing to replace existing marked trial')
    data = {'protocol':search_protocol(),'tier':tier,'binary_sha256':digest,'status':'not_run'}
    if data['protocol']['fixture_enabled']:
        driver = storage_driver()
        try:
            with private_backend(path.parent/'marked-ownership') as port:
                lab = driver.TrialLab(binary,port)
                try:
                    lab.start()
                    collect(driver,lab,tier,data)
                    data['agent_history'] = agent_history(driver,lab,data['marked'])
                finally:
                    # The relay reads live scopes until lab.close() joins its thread.
                    try:
                        lab.close()
                    finally:
                        if lab.observer is not None:
                            lab.observer.close()
            data['status']='observed'
        except Exception as error:
            data.update(status='failed',error=f'{type(error).__name__}: {error}')
    else:
        data['reason']='Public P115 search needs a verified isolated backend. Set CHAINWORKS_P117_DB2_DOCKER=1 for the cached fixture.'
    path.write_text(json.dumps(data,indent=2,allow_nan=False)+'\n')
    verify_candidate(binary,digest)


def verify_search(path,digest,tier):
    if not path.is_file():
        return {'passed':False,'reason':'missing marked search measurements'}
    data = json.loads(path.read_text())
    result = {'passed':False,'sha256':sha256(path),'status':data.get('status')}
    if data.get('status')!='observed':
        return {**result,'reason':data.get('error',data.get('reason'))}
    try:
        require(data['protocol']=={**search_protocol(),'fixture_enabled':True}
                and data['binary_sha256']==digest and data['tier']==tier, 'marked search identity mismatch')
        health = storage_driver().summarize_global_writer_health(data['health'])
        require(health['state']!='invalid' and len(data['health'])>=3
                and not any(s['payload']['writer']['busyRetryExhaustedTotal'] for s in data['health']),
                'missing public writer observations or exhausted busy retries')
        return {**result,**verify_observations(data,tier),
                'agent_history':verify_agent_history(data['agent_history'],data['marked']),'passed':True}
    except (ValueError,TypeError,KeyError,IndexError) as error:
        return {**result,'reason':str(error)}
