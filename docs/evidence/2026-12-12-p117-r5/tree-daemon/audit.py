"""Verify the scope and peer-channel observations on the isolated Linux fixture only."""
import collections, hashlib, json, re
from pathlib import Path
def check(ok,reason):
    if not ok:
        raise ValueError(reason)
def sha(f):
    return hashlib.sha256(f.read_bytes()).hexdigest()
def audit(root):
    check(not (root/'stderr').read_bytes(), "tracer diagnostic")
    lines=(root/'observed.log').read_text().splitlines()
    result=json.loads(lines[-1])
    check(result['status']=='completed' and len(set(result['processes']))==2, "application result")
    check(hashlib.sha256(result['challenge_sha256'].encode()).hexdigest()==result['proof_sha256'],"proof")
    check([s['stage_id'] for s in result['stages']]==['write','approve','read','done'],"route")
    prefix=lines[0].removeprefix('root ')
    trace={int(path.suffix[1:]):path for path in root.glob('event.*')}
    parents={}
    images={}
    exits={}
    files=[]
    stats=collections.Counter()
    legacy=[]
    peer_writes=[]
    objects=set()
    observations=collections.defaultdict(list)
    for pid,path in sorted(trace.items()):
        entries=path.read_text().splitlines()
        check(entries and re.match(r"^\d+\.\d+ \+\+\+ (exited with 0|killed by SIGKILL) \+\+\+$",entries[-1]),"incomplete process")
        exits[pid]=entries[-1].split(' ',1)[1]
        images[pid]=[]
        for num,line in enumerate(entries,1):
            check(re.match(r"^\d+\.\d+ ",line) and 'unfinished' not in line and 'resumed>' not in line, "fragment")
            event=line.split()[1].split('(')[0]
            stats[event]+=1
            if 'challenge.md' in line or 'proof.md' in line:
                legacy.append([pid,num])
            if event in ('clone','clone3','fork','vfork'):
                child=int(line.rsplit(' = ',1)[1])
                check(child>0 and child not in parents, "process edge")
                parents[child]=pid
            if event == 'execve' and line.endswith(' = 0'):
                image=re.search(r'execve\("([^"]+)"',line)[1]
                images[pid].append(image)
            if images[pid] and images[pid][-1]==prefix+'/archive-acp':
                if event in ('write','writev','pwrite64','unlinkat','renameat','mkdirat','ftruncate','openat','statx','newfstatat','read','pread64','execve','mmap'):
                    if event in ('write','writev','pwrite64','unlinkat','renameat','ftruncate') or (event=='openat' and any(s in line for s in ('O_CREAT','O_WRONLY','O_RDWR'))):
                        check(re.search(r' writev?\(1<pipe:\[\d+\]>',line) is not None, "peer write outside ACP stdio")
                        peer_writes.append([pid,num])
                    if event=='mkdirat':
                        check(prefix+'/tmp/p117-peer-'+str(pid)+'", 0700) = 0' in line, "unregistered directory")
                    for name in re.findall(r'["<](/[^">]*)[">]',line):
                        if name.startswith(prefix+'/'):
                            local=name[len(prefix)+1:]
                            objects.add(local)
                            check(local in {'archive-acp','daemon.log','workspaces/isolated','test-process-home/.local/lib/python3.11/site-packages',
                                            'tmp/p117-peer-'+str(pid)},'unexpected peer object')
                observations[pid].append([num,event])
        files.append(dict(pid=pid,sha256=sha(path),events=len(entries),exit=exits[pid],images=images[pid]))
    roots=set(trace)-parents.keys()
    check(len(roots)==1 and set(parents)<=set(trace) and set(parents.values())<=set(trace),"unobserved child")
    supervisor,=roots
    check(images[supervisor]==['/usr/bin/python3'],"wrong supervisor")
    for d in result['processes']:
        check(parents[d]==supervisor and len(images[d])==1 and images[d][0].endswith('/debug/control-plane'),"daemon linkage")
    check('killed by SIGKILL' in exits[result['processes'][0]],"no abrupt restart")
    check('exited with 0' in exits[result['processes'][1]],"unclean final shutdown")
    ancestry={}
    for pid in trace:
        p=pid
        chain=[]
        while p!=supervisor:
            check(p not in chain and p in parents,'bad ancestry')
            chain.append(p)
            p=parents[p]
        ancestry[pid]=chain
    check(len(observations)==2 and len(set(p for p,_ in peer_writes))==2,"two peers")
    for daemon in result['processes']:
        check(sum(daemon in ancestry[p] for p in observations)==1,'stage peer lineage')
    check(not legacy,'known legacy path')
    return dict(scope='Linux isolated two-stage versioned daemon, random challenge and digest across restart',
        stock_e1=False,limits=['No complete release route','Whole-tree path purpose and drop accounting unresolved beyond controlled events'],
        daemon=result,trace_files=files,parent=parents,event_counts=stats,total_events=sum(stats.values()),
        process_and_thread_count=len(trace),legacy_challenge_or_proof_path_hits=len(legacy),
        peer_scratch_and_lab_paths=sorted(objects),peer_ancestor_chains={p:ancestry[p] for p in observations},
        peer_observed_stdio_writes=len(peer_writes))
if __name__=='__main__':
    print(json.dumps(audit(Path('.')),indent=2))

