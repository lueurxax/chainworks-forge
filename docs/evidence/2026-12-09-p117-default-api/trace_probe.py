"""Calibrate File Activity against known parent and child operations on private test paths."""
import argparse
import json
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from pathlib import Path


def io_probe(directory, role):
    if role == "parent":
        (directory / "ready").touch()
        deadline = time.monotonic() + 40
        while not (directory / "start").exists() and time.monotonic() < deadline:
            time.sleep(.1)
        if not (directory / "start").exists():
            raise TimeoutError("trace controller did not release the probe")
    source = directory / (role + "-present")
    target = directory / (role + "-renamed")
    source.write_bytes(b"fixture")
    source.stat()
    source.read_bytes()
    source.rename(target)
    target.unlink()
    assert not (directory / (role + "-missing")).exists()
    if role == "parent":
        subprocess.run([sys.executable, "-B", __file__, "--io", str(directory), "child"], check=True)
    (directory / (role + "-finished")).touch()


def calibrate(out):
    root = Path(tempfile.mkdtemp(prefix="p117-file-activity-", dir="/private/tmp"))
    trace = root / "private.trace"
    target = subprocess.Popen([sys.executable, "-B", __file__, "--io", str(root), "parent"])
    deadline = time.monotonic() + 7
    while not (root / "ready").is_file() and time.monotonic() < deadline:
        time.sleep(.05)
    assert (root / "ready").is_file()
    args = ["/usr/bin/xctrace", "record", "--no-prompt", "--template", "File Activity", "--output", str(trace),
            "--time-limit", "16s", "--attach", str(target.pid)]
    recorder = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    time.sleep(6)
    (root / "start").touch()
    target.wait(timeout=10)
    log, _ = recorder.communicate(timeout=50)
    data = {"returncode": recorder.returncode, "tool_output": log[-2600:],
            "probe_exit": target.returncode, "parent_completed": (root / "parent-finished").exists(),
            "child_completed": (root / "child-finished").exists(),
            "target": "one private Python process plus its child", "trace": str(trace), "tables_checked": {}}
    # xctrace can return 54 at its time limit after successfully saving the trace.
    if trace.exists():
        toc = subprocess.run(["/usr/bin/xctrace", "export", "--input", trace, "--toc"],
                             capture_output=True, timeout=40)
        if toc.returncode == 0:
            schemas = sorted({t.attrib["schema"] for t in ET.fromstring(toc.stdout).iter("table") if t.attrib.get("schema")})
            data["schemas"] = schemas
            for schema in schemas:
                if not any(term in schema.lower() for term in ("file", "syscall", "system-call", "vnode", "vfs", "kdebug-strings")):
                    continue
                table = subprocess.run(["/usr/bin/xctrace", "export", "--input", trace, "--xpath",
                                        f'/trace-toc/run/data/table[@schema="{schema}"]'],
                                       capture_output=True, timeout=60)
                data["tables_checked"][schema] = {f"{role}-{kind}": f"{root}/{role}-{kind}".encode() in table.stdout
                    for role in ("parent", "child") for kind in ("present", "missing", "renamed")}
    data["all_required_paths_observed"] = all(any(t[k] for t in data["tables_checked"].values())
        for k in ("parent-present", "parent-missing", "parent-renamed", "child-present", "child-missing", "child-renamed"))
    out.write_text(json.dumps(data, indent=2) + "\n")
    print(json.dumps({k: v for k, v in data.items() if k != "schemas"}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--out", type=Path)
    group.add_argument("--io", nargs=2)
    args = parser.parse_args()
    if args.io:
        io_probe(Path(args.io[0]), args.io[1])
    else:
        calibrate(args.out)
