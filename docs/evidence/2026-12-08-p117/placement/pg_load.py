"""Postregistered P115/P117 private PG placement against the native operator window."""

import argparse
import base64
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid

from postgres_restore import IMAGE, docker, literal

HERE = Path(__file__).resolve().parent
SCHEMA = 'p117.pg-placement.v1'
TABLES = '''CREATE TABLE p117_prepared (
    scope text NOT NULL, logical_key text NOT NULL, version bigint NOT NULL, digest text NOT NULL,
    byte_length integer NOT NULL, marker text NOT NULL, excerpt text NOT NULL,
    terms tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig,
        marker || ' ' || regexp_replace(excerpt,'[^a-zA-Z0-9]+',' ','g'))) STORED,
    PRIMARY KEY (scope,logical_key,version,digest));
CREATE INDEX p117_prepared_fts ON p117_prepared USING gin(terms);'''
SQLITE_TABLES = '''CREATE TABLE IF NOT EXISTS p117pg_accepted (
    scope TEXT NOT NULL, logical_key TEXT NOT NULL, version INTEGER NOT NULL, digest TEXT NOT NULL,
    PRIMARY KEY(scope,logical_key,version));
CREATE TABLE IF NOT EXISTS p117pg_commands (
    scope TEXT NOT NULL, idem TEXT NOT NULL, fingerprint TEXT NOT NULL, receipt TEXT NOT NULL,
    PRIMARY KEY(scope,idem));'''


def compact(value):
    return json.dumps(value,ensure_ascii=False,sort_keys=True,separators=(',',':')).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def fsync_dir(path):
    fd=os.open(path,os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


class PgConflict(RuntimeError):
    pass


class Psql:
    def __init__(self,container,db='postgres'):
        self.proc=subprocess.Popen(['docker','exec','-i','-u','postgres',container,'psql','-XAtq','-v','ON_ERROR_STOP=1',
                                    '-P','pager=off','-d',db],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE)

    def sql(self,statement):
        marker=b'__P117_STMT_DONE__'
        self.proc.stdin.write(statement.rstrip().encode()+b'\n\\echo '+marker+b'\n')
        self.proc.stdin.flush()
        rows=[]
        while True:
            line=self.proc.stdout.readline()
            if not line:
                raise RuntimeError('private psql: '+self.proc.stderr.read().decode()[-1600:])
            value=line.rstrip(b'\r\n')
            if value==marker:
                return [v.decode() for v in rows]
            rows.append(value)

    def one(self,query):
        rows=self.sql(query)
        if len(rows)!=1:
            raise ValueError(f'Expected one PostgreSQL result, received {len(rows)}')
        return rows[0]

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=12)
        self.proc.stdout.close()
        self.proc.stderr.close()


@contextlib.contextmanager
def cluster():
    name='forge-p117-placement-'+uuid.uuid4().hex[:12]
    image_id=docker(['image','inspect','--format','{{.Id}}',IMAGE]).stdout.decode().strip()
    docker(['run','--rm','--pull=never','-d','--network','none','--user','postgres','--cap-drop=ALL',
            '--security-opt=no-new-privileges','--name',name,'-e','POSTGRES_HOST_AUTH_METHOD=trust',IMAGE])
    try:
        for _ in range(120):
            ready=docker(['exec',name,'sh','-c','test "$(cat /proc/1/comm)" = postgres && pg_isready -q'],check=False)
            if ready.returncode==0:
                break
            time.sleep(.25)
        else:
            raise TimeoutError('Private PostgreSQL startup')
        admin=Psql(name)
        try:
            admin.sql('CREATE DATABASE p117placement;')
        finally:
            admin.close()
        admin=Psql(name,'p117placement')
        try:
            admin.sql(TABLES)
            ext=admin.one("SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name='pgstattuple');")=='t'
            if ext:
                admin.sql('CREATE EXTENSION pgstattuple;')
            yield name,{'image':IMAGE,'image_id':image_id,'server':admin.one('SHOW server_version;'),'pgstattuple':ext}
        finally:
            admin.close()
    finally:
        docker(['stop','--time','3',name])


def sqlite_authority(database,*,initialize=False):
    database=Path(database)
    # mode=rw is deliberate: this must already be the experiment's native SQLite.
    conn=sqlite3.connect(database.resolve().as_uri()+'?mode=rw',uri=True,isolation_level=None,timeout=15)
    conn.execute('PRAGMA busy_timeout=15000')
    conn.execute('PRAGMA synchronous=FULL')
    if conn.execute('PRAGMA journal_mode').fetchone()[0].lower()!='wal':
        raise ValueError('Expected WAL on the private native SQLite')
    if initialize:
        conn.executescript(SQLITE_TABLES)
    return conn


class Authority:
    def __init__(self,container,database,objects):
        self.pg=Psql(container,'p117placement')
        self.sqlite=sqlite_authority(database)
        self.objects=Path(objects)

    def object_path(self,scope,digest):
        return self.objects/sha(scope.encode())/digest

    def save_object(self,scope,digest,body):
        path=self.object_path(scope,digest)
        path.parent.mkdir(mode=0o700,parents=True,exist_ok=True)
        if path.exists():
            if sha(path.read_bytes())!=digest:
                raise IOError('Corrupt existing object')
            return
        fd,stage=tempfile.mkstemp(prefix='incoming-',dir=path.parent)
        try:
            with os.fdopen(fd,'wb') as out:
                out.write(body); out.flush(); os.fsync(out.fileno())
            try:
                os.link(stage,path)
            except FileExistsError:
                if sha(path.read_bytes())!=digest:
                    raise IOError('Conflicting object')
            fsync_dir(path.parent)
        finally:
            os.unlink(stage)

    def journal(self,scope,idem,fingerprint):
        row=self.sqlite.execute('SELECT fingerprint,receipt FROM p117pg_commands WHERE scope=? AND idem=?',(scope,idem)).fetchone()
        if row is None:
            return None
        if row[0]!=fingerprint:
            raise PgConflict('idempotency_key_reused')
        return json.loads(row[1])

    def head(self,scope,key):
        return self.sqlite.execute('SELECT max(version) FROM p117pg_accepted WHERE scope=? AND logical_key=?',(scope,key)).fetchone()[0] or 0

    def put(self,scope,key,expected,idem,body):
        digest=sha(body); version=expected+1
        fingerprint=sha(compact([key,expected,digest]))
        previous=self.journal(scope,idem,fingerprint)
        if previous is not None:
            return previous
        if self.head(scope,key)!=expected:
            raise PgConflict('stale_version')
        self.save_object(scope,digest,body)
        marker='p117'+sha(compact([scope,key,version,digest]))[:28]
        excerpt=body[:512].decode('utf-8',errors='replace').replace('\x00',' ')
        self.pg.sql('INSERT INTO p117_prepared(scope,logical_key,version,digest,byte_length,marker,excerpt) VALUES ('+
                    ','.join((literal(scope),literal(key),str(version),literal(digest),str(len(body)),literal(marker),literal(excerpt)))+
                    ') ON CONFLICT DO NOTHING;')
        self.sqlite.execute('BEGIN IMMEDIATE')
        try:
            previous=self.journal(scope,idem,fingerprint)
            if previous is None:
                if self.head(scope,key)!=expected:
                    raise PgConflict('stale_version')
                previous={'id':sha(compact([scope,key,version,digest])),'version':version,'sha256':digest}
                self.sqlite.execute('INSERT INTO p117pg_accepted VALUES(?,?,?,?)',(scope,key,version,digest))
                self.sqlite.execute('INSERT INTO p117pg_commands VALUES(?,?,?,?)',(scope,idem,fingerprint,compact(previous).decode()))
            self.sqlite.commit()
            return previous
        except BaseException:
            self.sqlite.rollback()
            raise

    def accepted(self,scope,key,version):
        args=(scope,key)
        match='scope=? AND logical_key=?'
        if version is not None:
            match+=' AND version=?'; args+=(version,)
        row=self.sqlite.execute('SELECT version,digest FROM p117pg_accepted WHERE '+match+' ORDER BY version DESC LIMIT 1',args).fetchone()
        if row is None:
            raise KeyError('accepted_version_missing')
        return row

    def exact(self,scope,key,version):
        version,digest=self.accepted(scope,key,version)
        row=self.pg.sql('SELECT json_build_array(byte_length,marker,excerpt) FROM p117_prepared WHERE scope='+literal(scope)+
                        ' AND logical_key='+literal(key)+' AND version='+str(version)+' AND digest='+literal(digest)+';')
        if len(row)!=1:
            raise KeyError('prepared_generation_unavailable')
        size,marker,excerpt=json.loads(row[0]); body=self.object_path(scope,digest).read_bytes()
        if sha(body)!=digest or len(body)!=size:
            raise IOError('Wrong generation bytes')
        return body,digest,marker,excerpt

    def check_heads(self,heads,plans=False):
        matches={}
        for scope,head in sorted(heads.items()):
            tick=time.monotonic_ns()
            version=head['version']; key='history'
            body,digest,marker,excerpt=self.exact(scope,key,version)
            source_term=next((x for x in re.findall(r'[A-Za-z0-9]+',excerpt.lower()) if x.isalpha() and len(x)>=3),None)
            query=' '.join(x for x in [marker,source_term] if x)
            search_sql="SELECT json_build_array(scope,logical_key,version,digest) FROM p117_prepared WHERE terms @@ plainto_tsquery('simple',"+literal(query)+');'
            hits=[json.loads(line) for line in self.pg.sql(search_sql)]
            trusted=[item for item in hits if item[0]==scope and item[1]==key and item[2]==version and item[3]==self.accepted(scope,key,version)[1]]
            good=(digest==head['sha256'] and len(trusted)==1)
            row={'version':version,'sha256':digest,'exact_and_search':good,'matches':len(hits),
                 'marked_bytes':len(body),'source_term':source_term,'search_marker':marker,'duration_ms':round((time.monotonic_ns()-tick)/1e6,3)}
            if plans and not matches:
                def plan_nodes(plan):
                    nodes=[{'node':plan['Node Type'],'index':plan.get('Index Name')}]
                    for child in plan.get('Plans',[]): nodes.extend(plan_nodes(child))
                    return nodes
                def explain():
                    report='\n'.join(self.pg.sql('EXPLAIN (FORMAT JSON) '+search_sql))
                    return plan_nodes(json.loads(report)[0]['Plan'])
                row['natural_search_plan']=explain()
                self.pg.sql('BEGIN; SET LOCAL enable_seqscan=off;')
                try:
                    row['eligible_index_plan']=explain()
                finally:
                    self.pg.sql('ROLLBACK;')
            matches[scope]=row
        return matches

    def list_keys(self,scope):
        return [r[0] for r in self.sqlite.execute('SELECT DISTINCT logical_key FROM p117pg_accepted WHERE scope=? ORDER BY logical_key',(scope,))]

    def close(self):
        self.pg.close(); self.sqlite.close()


def serve(container,database,objects):
    backend=Authority(container,database,objects)
    try:
        for line in sys.stdin.buffer:
            try:
                frame=json.loads(line); assert frame['schema']==SCHEMA
                op=frame['op']; args=frame['args']
                if op=='put':
                    args['body']=base64.b64decode(args['body'],validate=True)
                    result=backend.put(**args)
                elif op=='get':
                    body,*unused=backend.exact(**args)
                    result=base64.b64encode(body).decode()
                elif op=='list':
                    result=backend.list_keys(**args)
                elif op=='check_heads':
                    result=backend.check_heads(**args)
                else:
                    raise ValueError('unknown_operation')
                response={'ok':True,'result':result}
            except (PgConflict,KeyError,ValueError,OSError,RuntimeError,sqlite3.Error) as err:
                response={'ok':False,'error':type(err).__name__,'reason':str(err)}
            sys.stdout.buffer.write(compact({'schema':SCHEMA,**response})+b'\n'); sys.stdout.buffer.flush()
    finally:
        backend.close()


class PgClient:
    def __init__(self,container,database,objects):
        self.proc=subprocess.Popen([sys.executable,'-B',str(HERE/'pg_load.py'),'--serve',container,str(database),str(objects)],
                                   stdin=subprocess.PIPE,stdout=subprocess.PIPE)

    def request(self,op,**args):
        self.proc.stdin.write(compact({'schema':SCHEMA,'op':op,'args':args})+b'\n'); self.proc.stdin.flush()
        reply=self.proc.stdout.readline()
        if not reply: raise EOFError('Placement authority closed without response')
        row=json.loads(reply); assert row['schema']==SCHEMA
        if not row['ok']:
            raise (PgConflict if row['error']=='PgConflict' else RuntimeError)(row['reason'])
        return row['result']

    def list_keys(self,scope): return self.request('list',scope=scope)

    def get(self,scope,key,version=None):
        return base64.b64decode(self.request('get',scope=scope,key=key,version=version),validate=True)

    def put(self,scope,key,expected,idem,body):
        return self.request('put',scope=scope,key=key,expected=expected,idem=idem,body=base64.b64encode(body).decode())

    def seed(self,scope,records):
        for key,body in records.items(): self.put(scope,key,0,'seed:'+key,body)

    def close(self):
        self.proc.stdin.close(); self.proc.wait(timeout=15); self.proc.stdout.close()


class WindowMetrics:
    def __init__(self,container,database,objects,metadata):
        self.pg=Psql(container,'p117placement')
        self.reader=Psql(container,'p117placement')
        self.checker=PgClient(container,database,objects)
        self.database=database; self.objects=objects; self.has_stattuple=metadata['pgstattuple']
        self.baseline_lsn=None; self.marked={}; self.first_visible=None

    def snapshot(self):
        return json.loads(self.reader.one('SELECT json_build_array(count(*),coalesce(max(version),0)) FROM p117_prepared;'))

    def wal(self):
        lsn=self.pg.one('SELECT pg_current_wal_insert_lsn();')
        if self.baseline_lsn is None: self.baseline_lsn=lsn
        delta=int(self.pg.one('SELECT pg_wal_lsn_diff('+literal(lsn)+'::pg_lsn,'+literal(self.baseline_lsn)+'::pg_lsn);'))
        return {'insert_lsn':lsn,'generated_bytes':delta}

    def dead(self):
        stats=json.loads(self.pg.one("SELECT json_build_object('estimated_live',n_live_tup,'estimated_dead',n_dead_tup,"+
                                    "'manual_vacuums',vacuum_count,'autovacuums',autovacuum_count) "+
                                    "FROM pg_stat_user_tables WHERE relname='p117_prepared';"))
        if self.has_stattuple:
            stats.update(json.loads(self.pg.one("SELECT json_build_object('physical_live',tuple_count,'physical_dead',dead_tuple_count) FROM pgstattuple('p117_prepared');")))
        return stats

    def checked(self,heads,plans=False):
        return self.checker.request('check_heads',heads=heads,plans=plans)

    def marked_lookup(self,context):
        before=time.monotonic()
        rows=self.checked(self.marked)
        complete=bool(rows) and all(v['exact_and_search'] for v in rows.values()) and len(rows)==len(self.marked)
        elapsed=(time.monotonic()-self.release_clock)*1000
        if complete and self.first_visible is None: self.first_visible=round(elapsed,3)
        return {'marked':rows,'all_visible':complete,'lookup_ms':round((time.monotonic()-before)*1000,3),
                'completed_after_release_ms':round(elapsed,3),'first_observed_all_ms':self.first_visible,
                'inside_30s':self.first_visible is not None and self.first_visible<=30000}

    def callback(self,phase,context):
        if phase=='setup': return {'private_authority':'SQLite acceptance + PG prepared revision + CAS'}
        if phase=='before_window':
            self.reader.sql('BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY;')
            self.pinned_start=self.snapshot()
            return {'snapshot':self.pinned_start,'wal':self.wal(),'dead':self.dead()}
        if phase=='pinned_exact':
            observed=self.snapshot()
            return {'long_reader_snapshot':observed,'same_snapshot':observed==self.pinned_start,'wal':self.wal(),
                    'new_accepted_heads_on_independent_session':self.checked(context['heads'],plans=True),'dead':self.dead()}
        if phase=='reader_release':
            self.release_clock=time.monotonic(); self.reader.sql('ROLLBACK;')
            self.marked=context['heads'].copy()
            result=self.marked_lookup(context)
            result.update(pg_release_ms_from_hook=round((time.monotonic()-self.release_clock)*1000-result['lookup_ms'],3),wal=self.wal())
            return result
        if phase=='post_release_1s':
            result=self.marked_lookup(context); result['wal']=self.wal(); return result
        if phase=='end_stream':
            result=self.marked_lookup(context); result['wal']=self.wal(); return result
        if phase=='verified':
            before=self.dead(); before_wal=self.wal()
            self.pg.sql('VACUUM (ANALYZE) p117_prepared;')
            after=self.dead()
            accepted=sqlite_authority(self.database)
            try:
                live=set(accepted.execute('SELECT scope,logical_key,version,digest FROM p117pg_accepted'))
                ledger=accepted.execute('SELECT count(*) FROM p117pg_commands').fetchone()[0]
            finally:
                accepted.close()
            prepared={tuple(json.loads(x)) for x in self.pg.sql('SELECT json_build_array(scope,logical_key,version,digest) FROM p117_prepared;')}
            assert live.issubset(prepared) and len(live)==ledger
            blobs=[p for p in self.objects.glob('*/*') if p.is_file()]
            return {'before_vacuum':before,'after_vacuum':after,'wal_before_vacuum':before_wal,'wal_after_vacuum':self.wal(),
                    'accepted':len(live),'journal':ledger,'prepared':len(prepared),'unaccepted_preparations':sorted(prepared-live),
                    'object_count':len(blobs),'object_bytes':sum(p.stat().st_size for p in blobs),
                    'history_table_index_bytes':int(self.pg.one("SELECT pg_total_relation_size('p117_prepared');")),
                    'version_lookup_results':self.checked(context['heads'],plans=True)}
        raise ValueError(phase)

    def close(self):
        self.reader.close(); self.pg.close(); self.checker.close()


def initialize(database,objects):
    db=sqlite_authority(database,initialize=True); db.close()
    objects.mkdir(mode=0o700,parents=True,exist_ok=True)


def observe_outcomes(window):
    from measure import percentile
    command={}
    for name in ('approve','retry'):
        rows=[r for r in window['operator'] if r['command']==name]
        passed=[r for r in rows if r['accepted'] and r['journal_unique'] and r['state_verified']]
        lat=[r['latency_ms']for r in passed]
        command[name]={'total':len(rows),'accepted_and_verified':len(passed),'p95_ms':percentile(lat,95),'p99_ms':percentile(lat,99),
                       'timed_out':sum(bool(r.get('timeout')) for r in rows),'busy':sum(bool(r.get('busy')) for r in rows),
                       'errors':[r.get('error','unverified command') for r in rows if r not in passed],
                       'overlap':sum(r['overlapping_history_calls']>0 for r in rows)}
    history=window['history']; calls=history['calls']; observed={x['phase']:x for x in window.get('external_observations',[])}
    result={'commands':command,'main_wal_peak_bytes':window['wal']['peak_window_bytes'],
            'main_wal_growth_while_pinned_bytes':window['wal']['pinned_growth_bytes'],
            'pinned_exact':window['reader']['exact_pinned'],'verified_all_generations':history['all_version_bytes_verified'],
            'verified_race':history['race_verified'],'calls':len(calls),'history_call_p95_ms':round(percentile([c[3]-c[2] for c in calls],95),3)}
    if observed:
        release=observed['reader_release']; found=release['result']['first_observed_all_ms']
        visible_time=release['context']['relative_ms']+found if found is not None else None
        result['pg']={'release_initial_heads':len(release['context']['heads']),'first_complete_exact_and_search_ms':found,
                      'within_30s':release['result']['inside_30s'],
                      'accepted_unique_writes_after_first_full_read':sum(not row[5] and row[3]>visible_time for row in calls) if visible_time is not None else 0,
                      'end_stream_generated_wal_bytes':observed['end_stream']['result']['wal']['generated_bytes'],
                      'dead_before_vacuum':observed['verified']['result']['before_vacuum'],
                      'dead_after_vacuum':observed['verified']['result']['after_vacuum'],
                      'old_snapshot_stable':observed['pinned_exact']['result']['same_snapshot'],
                      'all_pinned_exact_and_search':all(v['exact_and_search']for v in observed['pinned_exact']['result']['new_accepted_heads_on_independent_session'].values()),
                      'prepared':observed['verified']['result']['prepared'],'accepted':observed['verified']['result']['accepted']}
    return result


def compare_windows(pairs):
    files=[w['summary'] for pair in pairs for w in pair['windows'] if w['arm']=='F']
    candidate=[w['summary'] for pair in pairs for w in pair['windows'] if w['arm']=='P']
    assert len(files)==len(candidate)==2
    result={}
    for name in ('approve','retry'):
        controls=[r['commands'][name] for r in files]
        trials=[r['commands'][name] for r in candidate]
        values={}
        for field in ('p95_ms','p99_ms'):
            baseline=[r[field] for r in controls if r[field] is not None]
            cap=max(baseline) if baseline else None
            observed=[r[field] for r in trials]
            values[field]={'file':baseline,'file_ceiling':cap,'pg':observed,
                           'both_pg_at_or_below_file_ceiling':cap is not None and all(v is not None and v<=cap for v in observed)}
        result[name]={**values,'verified_total_file':sum(r['accepted_and_verified'] for r in controls),
                      'verified_total_pg':sum(r['accepted_and_verified'] for r in trials),
                      'pg_p95_below_2s':all(r['p95_ms'] is not None and r['p95_ms']<2000 for r in trials),
                      'pg_timeouts':sum(r['timed_out'] for r in trials),'pg_busy':sum(r['busy'] for r in trials)}
    result['main_wal']={'file_max_bytes':max(r['main_wal_peak_bytes'] for r in files),
                        'pg_max_bytes':max(r['main_wal_peak_bytes'] for r in candidate),'warning_bytes':128*1024*1024}
    return result


def study(destination,binary):
    sys.path.insert(0,str(HERE.parent/'db'))
    from forge_fixture import Fixture, DEFAULT_BINARY, digest_file, wait_for
    from measure import freeze_transport, load_status, run_window, save
    import datetime
    report={'protocol_sha256':sha((HERE/'load-protocol.md').read_bytes()),'driver_sha256':sha(Path(__file__).read_bytes()),
            'measure_sha256':sha((HERE.parent/'db/measure.py').read_bytes()),'confirmed_native_binary_sha256':digest_file(binary or DEFAULT_BINARY),
            'start_utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),'order':['FP','PF'],'pairs':[]}
    for index,order in enumerate(report['order'],1):
        fixture=Fixture(binary or DEFAULT_BINARY)
        try:
            fixture.start()
            runs=[fixture.launch('pg-placement-background-'+str(n),'load') for n in range(10)]
            wait_for(lambda:load_status(fixture,runs)=={'agents':20,'runs':10,'live_acp_pids':20,'workspaces_with_two_live_agents':10},
                     timeout=210,interval=.25,description='10 native runs and 20 live fixture ACP processes')
            transport=freeze_transport(fixture.root)
            with cluster() as (name,meta):
                record={'pair':index,'order':order,'cluster':meta,'file_transport_sha256':digest_file(Path(transport.__file__)),
                        'file_validation_sha256':digest_file(fixture.root/'validation.py'),'windows':[]}
                report['pairs'].append(record)
                for arm in order:
                    prefix=f'pgp{index}{arm}'
                    with sqlite3.connect(fixture.database,timeout=2) as db:
                        reset=list(db.execute('PRAGMA wal_checkpoint(TRUNCATE)').fetchone())
                    wall_start=time.time()
                    active_start=time.monotonic()
                    if arm=='F':
                        window=run_window(fixture,runs,10,'F',prefix,transport=transport)
                    else:
                        objects=fixture.root/'p115-objects'; initialize(fixture.database,objects)
                        metrics=WindowMetrics(name,fixture.database,objects,meta)
                        try:
                            window=run_window(fixture,runs,10,'P',prefix,store_factory=lambda:PgClient(name,fixture.database,objects),
                                              conflict_error=PgConflict,event_hook=metrics.callback)
                        finally:
                            metrics.close()
                    wall_elapsed=time.time()-wall_start
                    active_elapsed=time.monotonic()-active_start
                    record['windows'].append({'arm':arm,'checkpoint_before_setup':reset,
                        'whole_arm_including_setup_and_verification':{'wall_s':round(wall_elapsed,6),'monotonic_s':round(active_elapsed,6),
                            'wall_minus_monotonic_s':round(wall_elapsed-active_elapsed,6)},
                        'summary':observe_outcomes(window),'raw':window})
                    save(destination,report)
                    print(f'pair {index}, arm {arm}: {record["windows"][-1]["summary"]}',flush=True)
        finally:
            fixture.close()
    report['comparison']=compare_windows(report['pairs'])
    report['end_utc']=datetime.datetime.now(datetime.timezone.utc).isoformat()
    save(destination,report)


def smoke():
    with tempfile.TemporaryDirectory(prefix='p117-pg-smoke-') as name,cluster() as (server,meta):
        root=Path(name); db=root/'demo.db'; objects=root/'objects'
        control=sqlite3.connect(db); control.execute('PRAGMA journal_mode=WAL'); control.close()
        initialize(db,objects); client=PgClient(server,db,objects); metrics=WindowMetrics(server,db,objects,meta)
        try:
            client.seed('run-0',{'history':b'proposal before review'})
            metrics.callback('before_window',{'heads':{}})
            raw=b'review evidence after approval'*180
            receipt=client.put('run-0','history',1,'two',raw)
            assert client.put('run-0','history',1,'two',raw)==receipt and client.get('run-0','history',2)==raw
            try:
                client.put('run-0','history',1,'stale',b'wrong')
            except PgConflict:
                pass
            else:
                raise AssertionError('Expected conflict')
            heads={'run-0':{'version':2,'sha256':sha(raw)}}
            opaque={'heads':heads}; pinned=metrics.callback('pinned_exact',opaque); released=metrics.callback('reader_release',opaque)
            assert pinned['same_snapshot'] and released['all_visible'] and released['inside_30s']
            assert client.put('run-0','history',2,'three',b'continuing real updates')['version']==3
            end=metrics.callback('verified',opaque)
            assert end['accepted']==end['journal']==end['prepared']==3
            print(json.dumps({'non_timing_smoke':True,'server':meta,'same_snapshot':pinned['same_snapshot'],
                'marked_version_search_ok':released['all_visible'],'accepted_and_journal':end['accepted'],
                'gin_plan':released['marked']['run-0'].get('eligible_index_plan',pinned['new_accepted_heads_on_independent_session']['run-0']['eligible_index_plan']),
                'dead_before':end['before_vacuum'],'dead_after':end['after_vacuum']},sort_keys=True))
        finally:
            client.close(); metrics.close()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    modes=parser.add_mutually_exclusive_group(required=True)
    modes.add_argument('--serve',nargs=3,metavar=('CONTAINER','SQLITE','OBJECTS'))
    modes.add_argument('--smoke',action='store_true')
    modes.add_argument('--study',action='store_true')
    parser.add_argument('--out',type=Path,default=HERE/'pg-load-results.json')
    parser.add_argument('--binary',type=Path)
    args=parser.parse_args()
    if args.serve: serve(*args.serve)
    elif args.smoke: smoke()
    else: study(args.out,args.binary)
