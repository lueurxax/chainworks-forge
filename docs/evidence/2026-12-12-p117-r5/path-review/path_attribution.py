#!/usr/bin/env python3
"""Replay the captured Linux paths. This cannot attest to events the tracer missed."""
from collections import Counter, defaultdict
from pathlib import Path
import gzip
import hashlib
import json
import posixpath
import re
import sys

HERE = Path(__file__).resolve().parent
FS = set('execve faccessat openat newfstatat getcwd readlinkat mkdirat fchmodat renameat utimensat listxattr unlinkat chdir statx'.split())
READ = set('read pread64 getdents64 execve'.split())
WRITE = set('write writev pwrite64 ftruncate'.split())
LAB = {
    'setup': r'auth(?:/principals\.json)?|registry.yaml|fake-auggie-acp|archive-acp|forge_fixture.py|fixture-events|fixture-plans(?:/isolated\.(?:tmp|json))?|payloads|meta|worktrees|client-port\.(?:json|tmp)|examples(?:/(?:agents(?:/agents.yaml)?|steward(?:/steward_config.yaml)?))?',
    'sqlite-private': r'tmp/etilqs_[0-9a-f]{16}',
    'database': r'control-plane\.db(?:\.review-search)?(?:-(?:wal|shm|journal)|\.lock)?',
    'diagnostic': r'daemon\.log|workspaces/isolated/\.chainworks/acp-stderr\.log',
    'runtime': r'tmp(?:/chainworks-test-app-support(?:/(?:xcode-shim\.sock|daemon\.port|build-sha\.txt|daemon-endpoint\.json|xcode-shims(?:/(?:xcrun|chainworks-test-gate|xcodebuild|mcpbridge|simctl))?))?)?',
    'test-home': r'test-process-home(?:/(\.cargo/bin/sccache|\.codex(?:/(auth.json|config.toml))?|\.local/lib/python3.11/site-packages|providers/(?:xcode|go)|Library(?:/Caches(?:/Chainworks Forge(?:/bin(?:/cargo)?)?)?|/Application Support(?:/Chainworks Forge(?:/runtime(?:/pending-session-stores(?:/auggie(?:/[0-9a-f-]{36}(?:/acp-runtime-receipt.json)?)?)?)?)?)?)?))?',
    'scratch': r'tmp/p117-peer-[0-9]+',
    'workspace': r'workspaces(?:/isolated(?:/(\.forge-codex-acp|load.enabled|\.git/objects|docs/reference/workflow-conflict-evidence/phase-b-dogfood-exit-record.json|\.chainworks(?:/evidence/(?:runs|p088)|/runs(?:/[a-f0-9-]{36}(?:/(?:artifacts|summaries|state|context))?)?)?))?)?',
    'source': r'workspaces/isolated/examples(?:/workflows(?:/trial.yaml)?|/agents(?:/agents.yaml|/codex-model-variant-matrix.v1.json|/escalation_policy.yaml|/proposal-po-reviewer.yaml|/skills(?:/(?:code-implementation|implementation-audit|prepush-review|proposal-review-router|security-review)(?:/SKILL.md)?)?)?)?',
}
def check(ok, text):
    if not ok:
        raise ValueError(text)

def purpose(path, root):
    if path == root:
        return 'setup'
    if path.startswith(root+'/'):
        local = path[len(root)+1:]
        for label, rule in LAB.items():
            if re.fullmatch(rule, local):
                return label
        raise ValueError(local)
    parent = posixpath.dirname(root)
    if path in [parent, parent+'/observed.log', parent+'/stderr', parent+'/driver.py', parent+'/peer.py']:
        return 'supervisor'
    if path.startswith('/home/test/p117/src-v2/'):
        return 'fixture-source'
    if path in ('/proc','/sys') or path.startswith('/proc/') or path.startswith('/sys/'):
        return 'OS-status'
    if path in ('/', '/tmp',posixpath.dirname(parent), '/home', '/home/test', '/home/test/p117', '/home/test/p117/src-v2',
                '/home/test/p117/cargo/bin/python3','/home/test/.local/lib/python3.11/site-packages'):
        return 'runtime-probe'
    if re.match(r'^/(?:home/test/Library|usr|lib|opt|dev|bin|sbin|etc)(/|$)',path):
        return 'host-runtime'
    raise ValueError(path)

def objects(event, body):
    """strace -yy resolves descriptor paths and AT_FDCWD, including on errors."""
    paths = re.findall(r'<(/[^<>]+?)(?:<char [0-9:]+>)?>', body)
    if event in FS:
        for value in re.finditer(r'"([^"]+)"',body):
            target = value[1]
            if target[0] != '/':
                base = re.search(r'<(/[^<>]*)>, $',body[:value.start()])
                check(base,body)
                target = posixpath.join(base[1],target)
            paths.append(target)
        check(paths or ('AT_EMPTY_PATH' in body and re.search(r'\d+<(?:pipe:|socket:|TCP|UNIX|anon_inode:)',body)),body)
    if event in (READ | WRITE | {'sendfile','mmap'}) and not paths:
        check('MAP_ANONYMOUS' in body or re.search(r'\d+<(?:pipe:|socket:|TCP|UNIX|anon_inode:)',body),body)
    return [posixpath.normpath(x) for x in paths]

def run(directory):
    raw = json.loads((directory/'analysis.json').read_text())
    root = (directory/'observed.log').read_text().splitlines()[0].removeprefix('root ')
    parents = {int(k):v for k,v in raw['parent'].items()}
    top = {r['pid']:posixpath.basename(r['images'][0]) for r in raw['trace_files'] if r['images']}
    records = defaultdict(lambda:dict(events=Counter(),failed=0,readers=set(),writers=set(),processes=set()))
    totals = Counter()
    files = {f"event.{rec['pid']}.gz":rec for rec in raw['trace_files']}
    check(set(files)=={p.name for p in directory.glob('event.*.gz')},'process streams')
    for name,file in files.items():
        data = gzip.decompress((directory/name).read_bytes())
        check(hashlib.sha256(data).hexdigest()==file['sha256'],name)
        pid = file['pid']
        owner = pid
        while owner not in top:
            owner = parents[owner]
        role = top[owner]+'-'+str(owner)
        for line in data.decode().splitlines():
            body = line.split(' ',1)[1]
            event = body.split('(')[0].split()[0]
            paths = objects(event,body)
            totals[event]+=1
            success = ' = -1 ' not in body
            for index,path in enumerate(dict.fromkeys(paths)):
                item = records[path]
                item['purpose'] = purpose(path,root)
                item['processes'].add(role)
                item['events'][event]+=1
                if not success:
                    item['failed']+=1
                    continue
                if event in READ or (event=='sendfile' and index==1) or (event=='mmap' and 'PROT_READ' in body):
                    item['readers'].add(role)
                if event in WRITE or (event=='sendfile' and index==0) or (event=='mmap' and 'PROT_WRITE' in body and 'MAP_SHARED' in body):
                    item['writers'].add(role)
                    check(top[owner]!='archive-acp' and item['purpose'] not in
                          ('fixture-source','host-runtime','OS-status','runtime-probe','workspace','scratch'),path)
    check(totals==raw['event_counts'],'syscall counts')
    check(len([p for p in records if records[p]['purpose']=='scratch'])==2,'scratch')
    cross = []
    for path,fields in records.items():
        for key in ('writers','readers','processes'):
            fields[key]=sorted(fields[key])
        if any(w!=r for w in fields['writers'] for r in fields['readers']):
            cross.append(path)
    for path in cross:
        item=records[path]
        if item['purpose'] == 'database':
            check(all(p.startswith(('control-plane-', 'python3-')) for p in item['processes']),path)
        else:
            check(item['purpose'] in ('source','setup') and len(item['writers'])==1 and
                  item['writers'][0].startswith('python3-'),path)
    return dict(scope='Retrospective path attribution for this exact Linux trace only',
                source=hashlib.sha256((directory/'analysis.json').read_bytes()).hexdigest(),
                total_events=sum(totals.values()),paths=len(records),
                distribution=Counter(r['purpose'] for r in records.values()),
                shared_read_and_write=sorted(cross),inventory=records)

if __name__=='__main__':
    print(json.dumps(run(Path(sys.argv[1]) if len(sys.argv)>1 else HERE),indent=2,sort_keys=True))
