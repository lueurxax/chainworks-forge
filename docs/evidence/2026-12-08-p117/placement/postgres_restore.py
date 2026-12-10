"""Verify a P115-layout coordinated A backup, later B, read hold and archive recovery."""

import argparse
import io
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "replay"))
from archive_fixtures import load
from transport import compact, sha

IMAGE = "postgres:17.10-alpine"
DDL = """CREATE TABLE generations(scope text, version integer, digest text NOT NULL, manifest jsonb NOT NULL,
                                   PRIMARY KEY(scope,version));
CREATE TABLE findings(scope text, version integer, item text, snippet text NOT NULL,
                      PRIMARY KEY(scope,version,item), FOREIGN KEY(scope,version) REFERENCES generations);
CREATE INDEX findings_text ON findings USING gin(to_tsvector('simple', snippet));"""


def docker(args, data=None, check=True):
    p = subprocess.run(["docker", *args], input=data, capture_output=True, timeout=90)
    if check and p.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {p.stderr.decode()[-1500:]}")
    return p


def literal(value):
    return "convert_from(decode('" + value.encode().hex() + "','hex'),'UTF8')"


def snapshots(cases, registry, version):
    records, objects = [], {}
    for case, source in cases.items():
        scope = registry["cases"][case]["run_id"] + "/" + case
        parts = source["previous" if version == 1 else "accepted"]
        refs = {name: sha(b) for name, b in parts.items()}
        for name, body in parts.items():
            objects[scope + "/" + refs[name]] = body
        rows = json.loads(source["frozen"]["stage-open-items.json"])
        items = {row["id"]: compact(row).decode()[:1024] for row in rows}
        manifest = {"scope": scope, "version": version, "parts": refs,
                    "findings": {key: sha(text.encode()) for key,text in items.items()}}
        records.append((scope, version, manifest, items, sha(compact(manifest))))
    return records, objects


def backup_objects(objects):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for key, body in sorted(objects.items()):
            z.writestr(key, body)
    return buf.getvalue()


def restore_objects(payload):
    with zipfile.ZipFile(io.BytesIO(payload)) as z:
        return {key: z.read(key) for key in z.namelist()}


def run(sources, destination):
    archive, cases = load(sources, HERE.parents[1] / "2026-12-07-agent-data/measurements.json")
    a, blobs_a = snapshots(cases, archive, 1)
    b, blobs_b = snapshots(cases, archive, 2)
    name = "forge-p117-restore-" + uuid.uuid4().hex[:12]
    def sql(db, body):
        return docker(["exec", "-i", "-u", "postgres", name, "psql", "-XAtq", "-v", "ON_ERROR_STOP=1",
                       "-d", db], body.encode()).stdout.decode().strip()
    def write_pg(db, rows):
        statements = ["BEGIN"]
        for scope,v,manifest,items,digest in rows:
            s = literal(scope)
            statements.append(f"INSERT INTO generations VALUES ({s},{v},'{digest}',{literal(compact(manifest).decode())}::jsonb)")
            for key, snippet in sorted(items.items()):
                statements.append(f"INSERT INTO findings VALUES ({s},{v},{literal(key)},{literal(snippet)})")
        statements.append("COMMIT")
        sql(db, ";\n".join(statements) + ";")
    def accept(db, rows):
        with db:
            for scope,v,_,_,digest in rows:
                parent = db.execute("SELECT max(version) FROM accepted WHERE scope=?", (scope,)).fetchone()[0] or 0
                assert parent == v-1
                db.execute("INSERT INTO accepted VALUES(?,?,?)", (scope,v,digest))
    def audit(pg, control, objects):
        pg_records = {tuple(row[:2]): row[2:] for row in json.loads(sql(pg, """
            SELECT COALESCE(json_agg(json_build_array(scope,version,digest,manifest)),'[]') FROM generations;"""))}
        pg_items = {}
        for s,v,i,snippet in json.loads(sql(pg, """
            SELECT COALESCE(json_agg(json_build_array(scope,version,item,snippet)),'[]') FROM findings;""")):
            pg_items.setdefault((s,v),{})[i] = sha(snippet.encode())
        missing, verified, verify_count = [], [], 0
        for scope,v,digest in control.execute("SELECT scope,version,digest FROM accepted ORDER BY scope,version"):
            record = pg_records.get((scope,v))
            if record is None:
                missing.append({"scope": scope,"version": v,"expected_sha256": digest,"reason": "missing_generation"})
                continue
            actual, manifest = record
            assert actual == digest == sha(compact(manifest))
            assert pg_items[scope,v] == manifest["findings"]
            for h in manifest["parts"].values():
                assert sha(objects[scope + "/" + h]) == h
            verified.append(digest)
            verify_count += len(manifest["findings"])
        return {"verified": verified, "unavailable": missing, "verified_findings": verify_count}
    def restore_pg(target, dump):
        sql("postgres", f"CREATE DATABASE {target};")
        docker(["exec","-i","-u","postgres",name,"pg_restore","--exit-on-error","-d",target], dump)
    metadata = docker(["image","inspect","--format","{{.Id}}",IMAGE]).stdout.decode().strip()
    with tempfile.TemporaryDirectory(prefix="forge-p117-backup-") as directory:
        root = Path(directory)
        docker(["run","--pull=never","--rm","-d","--network","none","--user","postgres","--cap-drop=ALL",
                "--security-opt=no-new-privileges","--name",name,
                "-e","POSTGRES_HOST_AUTH_METHOD=trust",IMAGE])
        try:
            for _ in range(120):
                # PID 1 switches to the real postmaster after initdb's temporary server stops.
                proc = docker(["exec",name,"sh","-c","test \"$(cat /proc/1/comm)\" = postgres && pg_isready -q"],check=False)
                if proc.returncode == 0:
                    break
                time.sleep(.25)
            else:
                raise TimeoutError("private postgres startup")
            sql("postgres","CREATE DATABASE p117;")
            sql("p117",DDL)
            control = sqlite3.connect(root / "authority.sqlite")
            control.execute("PRAGMA journal_mode=WAL")
            control.execute("CREATE TABLE accepted(scope TEXT,version INTEGER,digest TEXT, PRIMARY KEY(scope,version))")
            lsn = sql("p117","SELECT pg_current_wal_insert_lsn();")
            write_pg("p117",a)
            accept(control,a)
            mark_a = time.monotonic()
            clock = time.perf_counter()
            snap = sqlite3.connect(root / "a.sqlite")
            control.backup(snap)
            snap.close()
            dumped = docker(["exec","-u","postgres",name,"pg_dump","-Fc","-d","p117"]).stdout
            assets_a = backup_objects(blobs_a)
            backup = time.perf_counter() - clock
            write_pg("p117",b)
            accept(control,b)
            interval = time.monotonic() - mark_a
            expected = audit("p117",control,blobs_a | blobs_b)
            lsn_bytes = int(sql("p117",f"SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'{lsn}');"))
            clock = time.perf_counter()
            restore_pg("restored",dumped)
            snapshot_authority = sqlite3.connect(root / "a.sqlite")
            restored_blobs = restore_objects(assets_a)
            restored_a = audit("restored",snapshot_authority,restored_blobs)
            seconds_a = time.perf_counter() - clock
            snapshot_authority.close()
            gap = audit("restored",control,restored_blobs)
            clock = time.perf_counter()
            write_pg("restored",b)
            recovered = audit("restored",control,restored_blobs | restore_objects(backup_objects(blobs_b)))
            seconds_b = time.perf_counter() - clock
            assert len(restored_a["verified"]) == 4 and not restored_a["unavailable"]
            assert len(gap["unavailable"]) == 4 and all(x["version"] == 2 for x in gap["unavailable"])
            assert recovered == expected and len(recovered["verified"]) == 8 and not recovered["unavailable"]
            out = {"image":IMAGE, "image_id":metadata, "server":sql("restored","SHOW server_version;"),
                   "source_archives":archive["archives"], "backup_a_seconds":backup,
                   "a_to_b_commit_seconds":interval, "restore_and_verify_a_seconds":seconds_a,
                   "archive_replay_and_verify_b_seconds":seconds_b, "postgres_generated_wal_bytes":lsn_bytes,
                   "a_backup_bytes":{"pg_dump_fc":len(dumped), "scope_objects_zip":len(assets_a),
                                     "authority_sqlite":(root/"a.sqlite").stat().st_size},
                   "live_database_bytes":int(sql("p117","SELECT pg_database_size(current_database());")),
                   "live_object_bytes":sum(map(len,(blobs_a | blobs_b).values())), "restored_a":restored_a,
                   "without_later_archive":gap, "with_later_archive":recovered}
            control.close()
        finally:
            docker(["stop","--time","3",name])
    destination.write_text(json.dumps(out,ensure_ascii=False,indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archives",type=Path,required=True)
    parser.add_argument("--out",type=Path,default=HERE / "results.json")
    args = parser.parse_args()
    run(args.archives,args.out)
