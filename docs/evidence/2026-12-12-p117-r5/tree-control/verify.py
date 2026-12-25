"""Verify the synthetic Linux ARM64 / Debian 12 static control, including missing events."""
from pathlib import Path
import hashlib, json, re

def require(test, note):
    if not test:
        raise ValueError(note)

def check(events, markers):
    require(set(markers) == {"first", "restart"}, "restart")
    root, _, _ = markers["first"]
    require(root == markers["restart"][0], "supervisor")
    children = [row[1] for row in markers.values()]
    require(len(events) == 5 and set(events) == {n for row in markers.values() for n in row}, "tree")
    start = "execve brk brk set_tid_address set_robust_list rseq prlimit64 readlinkat getrandom brk brk brk mprotect "
    join = "clone wait4 --- "
    end = "exit_group +++"
    def exact(pid, seq):
        lines = events[pid]
        ops = [line.split()[1].split("(")[0] for line in lines]
        require(ops == seq.split(), (pid,ops))
        require("+++ exited with 0 +++" in lines[-1], "exit")
        for line in lines:
            require(re.match(r"^\d+\.\d+ ", line) and "unfinished" not in line and "resumed>" not in line, "format")
            if " readlinkat(" in line:
                require('"/proc/self/exe"' in line, "executable link")
            if " execve(" in line:
                require('execve("./control",' in line and line.endswith("= 0"), "control image")
    def lineage(parent, pids):
        spawned = [int(x.split(" = ")[-1]) for x in events[parent] if " clone(" in x]
        waited = [int(x.split(" = ")[-1]) for x in events[parent] if " wait4(" in x and "WEXITSTATUS(s) == 0" in x]
        require(spawned == waited == pids, "process linkage")
    def once(pid, *items):
        matches = [s for s in events[pid] if all(item in s for item in items)]
        require(len(matches) == 1, (pid,items))
        return float(matches[0].split()[0])
    exact(root, start + join * 2 + end)
    lineage(root, children)
    edges = []
    for phase in ("first", "restart"):
        _, parent, child = markers[phase]
        exact(parent, "set_robust_list " + start + "chdir newfstatat openat read close " + join +
              "openat read close unlinkat getppid getpid newfstatat write " + end)
        exact(child, "set_robust_list newfstatat openat write close renameat openat read close " + end)
        lineage(parent, [child])
        once(parent, ' chdir("' + phase + '")', '= 0')
        at = "/" + phase + ">"
        once(parent, " newfstatat(", at, '"legacy/missing.md"', "= -1 ENOENT")
        once(child, " newfstatat(", at, '"legacy/absent-child"', "= -1 ENOENT")
        def file(role):
            return "/" + phase + "/" + role + ">"
        once(parent, " openat(", file("legacy/idea.md"), "O_RDONLY")
        once(parent, " read(", file("legacy/idea.md"), "= 5")
        once(child, " openat(", file("writer/payload.tmp"), "O_CREAT|O_EXCL")
        written = once(child, " write(", file("writer/payload.tmp"), "= 5")
        renamed = once(child, " renameat(", at, '"writer/payload.tmp"', '"writer/renamed"', "= 0")
        for pid in (child, parent):
            once(pid, " openat(", file("writer/renamed"), "O_RDONLY")
            read = once(pid, " read(", file("writer/renamed"), "= 5")
            require(written <= renamed <= read, "file chronology")
        removed = once(parent, " unlinkat(", at, '"writer/renamed"', "= 0")
        require(read <= removed, "reader before unlink")
        once(parent, " write(1<", "/markers>")
        once(parent, " newfstatat(1<", "/markers>")
        edges.append(dict(phase=phase, writer=child, reader=parent, path=phase + "/writer/renamed", detected=True))
    return edges

def main():
    directory = Path(".")
    require(Path("stderr").read_bytes() == b"", "unexpected tracer diagnostic")
    rows = Path("markers").read_text().splitlines()
    require(len(rows) == 2, "control markers")
    markers = {x[0]:list(map(int,x[1:])) for x in (line.split() for line in rows)}
    logs = {int(p.suffix[1:]):p.read_text().splitlines() for p in directory.glob("event.*")}
    edges = check(logs,markers)
    rejected = 0
    def must_fail(mutated):
        try:
            check(mutated, markers)
        except (ValueError, KeyError, IndexError):
            return
        raise RuntimeError("an incomplete trace passed")
    for pid, lines in logs.items():
        must_fail({p:v for p,v in logs.items() if p != pid})
        for i in range(len(lines)):
            must_fail({**logs, pid:lines[:i]+lines[i+1:]})
            rejected += 1
        must_fail({**logs,pid:lines[:-1]+['123.0 openat(AT_FDCWD, "/unclassified", O_RDONLY) = 3',lines[-1]]})
    result = dict(scope="Debian 12 ARM64 static negative control", qualified_for_stock_e1=False,
                  phases=edges, missing_stat=4, legacy_read=2, traced_pids=len(logs), events=rejected,
                  deleted_single_events_rejected=rejected, missing_processes_rejected=len(logs),
                  unknown_path_injections_rejected=len(logs),
                  observation="strace -ttt -ff -o event -yy -s 0 ./control",
                  trace_sha256={p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(directory.glob("event.*"))})
    print(json.dumps(result, indent=2))

if __name__ == "__main__":
    main()
