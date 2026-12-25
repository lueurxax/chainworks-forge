# Scoped filesystem observation on SMacBook

The macOS File Activity calibration and the Debian process-tree experiment address different questions. Neither establishes zero file exchange across the entire stock workflow.

## macOS calibration

[Resolved trace events](../observations-1/calibration.json) retain the two File Activity captures for the [short](../observations-1/probe-1.c) and [delayed](../observations-1/probe-2.c) child controls. Both invocations recorded the failed parent stat and missed the child operations. These captures cannot support E1.

## Linux control

The isolated ARM64 Debian 12 guest uses an unprivileged user and strace 6.1 to observe only descendants of the selected command. No system-wide trace was collected. The [static control](../tree-control/control.c) has a supervisor and two generations of a service. Each service starts a child. The service reads a legacy name. The child creates a temporary payload, renames it and reads it back. The service reads the renamed payload and unlinks it. Both processes also look up a missing path. The [checker](../tree-control/verify.py) requires a fixed syscall sequence for this target and checks the process edges, return values, descriptor paths and access order.

From the control directory, replay the saved events with

```sh
python3 -B verify.py | cmp - summary.json
```

[All 107 single-event omissions, five missing process streams and five injected unknown paths](../tree-control/summary.json) were rejected. These mutation checks cover the controlled event stream. A dynamic production trace cannot assume the same sequence.

## Versioned daemon

The [supervisor](driver.py) uses a private SQLite database, fresh MCP principals and isolated workspaces. It launches the managed Linux daemon under strace with a synthetic two-stage agent workflow. Each [ACP supplier](peer.py) creates its own scratch directory. The first generates 24 random bytes at invocation time and returns the hex challenge over ACP. The supervisor reads exact generation 1, kills only the disposable daemon group while it awaits approval, reopens it, checks the same approval ID and generation, and grants the approval. The second supplier verifies the hash in its input binding. It returns the digest as a second versioned output. The supervisor reads exact generation 2 and verifies the answer against the original bytes.

[Registration](registered) binds the code and [declared purposes](purposes) before execution. [Analysis](analysis.json) links the two service processes and both suppliers, checks complete trace file endings and records each original trace digest. The archived per-thread streams omit buffer contents and invocation arguments. Replay them in fresh scratch space with

```sh
set -eu
sha256sum --check SHA256SUMS
scratch=$(mktemp -d)
cp audit.py observed.log stderr "$scratch/"
for log in event.*.gz
do
    gzip -dc "$log" > "$scratch/$(basename "$log" .gz)"
done
python3 -B -c 'from pathlib import Path
import audit, hashlib, json, sys
p=Path(sys.argv[1])
expected=json.loads(Path("analysis.json").read_text())
for item in expected["trace_files"]:
    assert hashlib.sha256((p/("event."+str(item["pid"]))).read_bytes()).hexdigest()==item["sha256"]
assert json.loads(json.dumps(audit.audit(p)))==expected' "$scratch"
```

[Recording commands](record.sh) require the prepared test account in the guest and an empty working directory with copies of the input scripts and purposes file. The daemon was built using `./scripts/cargo-managed build --locked --manifest-path control-plane/Cargo.toml -p daemon --bin control-plane` with Rust 1.95.0 and a private managed target. The [earlier run](../tree-daemon/analysis.json) predates the optional input change. The two runs have distinct source and binary identities.

This checks the two legacy output names, the observed peer writes and the process ancestry. The trial does not qualify every path in every process by purpose or rule out arbitrary losses in a dynamic trace. It omits the stock profile matrix, Xcode and release actions. Linux results cannot be substituted for observations of the macOS-only stages.
