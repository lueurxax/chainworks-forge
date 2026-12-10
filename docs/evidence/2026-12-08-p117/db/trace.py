"""Join native writer transactions to per-run projection completions and MCP replies."""

import argparse
import datetime
import hashlib
import json
from pathlib import Path
import re
import sqlite3

from measure import ANSI, save


def collect(directory, windows, output):
    with sqlite3.connect(f"{(directory/'control-plane.db').as_uri()}?mode=ro",uri=True) as db:
        cases=db.execute("""SELECT j.id,j.run_id,i.title FROM command_journal j
            JOIN runs r ON r.id=j.run_id JOIN ideas i ON i.id=r.idea_id
            WHERE j.command_type IN ('ResolveApproval','RetryStage') AND i.title LIKE 'native-%'""").fetchall()
    writer={}
    rebuilds={}
    for line in (directory/"daemon.log").read_text(errors="replace").splitlines():
        line=ANSI.sub("",line)
        if not any(s in line for s in ("DbWriter: executing write","DbWriter: committed","Full projection rebuild complete")):
            continue
        stamp=datetime.datetime.fromisoformat(line.split(" ",1)[0].replace("Z","+00:00")).timestamp()*1000
        if "Full projection rebuild complete" in line:
            match=re.search(r"run_id=([0-9a-f-]{36})",line)
            if match:
                rebuilds.setdefault(match[1],[]).append(stamp)
        else:
            match=re.search(r'operation_name="command\.(?:ResolveApproval|RetryStage)".*write_id_hash=([0-9a-f]{16})',line)
            if match:
                writer.setdefault(match[1],{})["start" if "executing write" in line else "commit"]=stamp
    expected={f"native-{w['background_runs']}-{r['command']}-{r['ordinal']}":r
              for w in windows for r in w["operator"]}
    out=[]
    for jid,rid,title in cases:
        key=hashlib.sha256(jid.encode()).hexdigest()[:16]
        tx=writer.get(key,{})
        row=expected.get(title)
        if not row or not {"start","commit"}<=tx.keys():
            continue
        t=row["writer_execution_start_ms"]
        end=tx["start"]+(row["reply_ms"]-t)
        relevant=[stamp for stamp in rebuilds.get(rid,[]) if tx["commit"]<=stamp<=end+.5]
        out.append({"fixture":title,"request_to_writer_start_ms":round(t-row["send_ms"],3),
                    "own_transaction_ms":round(tx["commit"]-tx["start"],3),
                    "commit_to_reply_ms":round(end-tx["commit"],3),"full_rebuilds_before_reply":len(relevant),
                    "last_full_rebuild_to_reply_ms":round(end-max(relevant),3) if relevant else None})
    save(output,out)
    return out


def correlate_snapshot(captures, windows):
    rows={f"native-{w['background_runs']}-{r['command']}-{r['ordinal']}":r
          for w in windows for r in w["operator"]}
    out=[]
    for rec in captures:
        row=rows[rec["fixture"]]
        start=row["writer_execution_start_ms"]
        end=row["reply_ms"]-start
        closest=[v for v in rec["rebuilds_ms_after_writer_start"] if rec["writer_ms"]<=v<=end+.5]
        out.append({"fixture":rec["fixture"],"request_to_writer_start_ms":round(start-row["send_ms"],3),
                    "own_transaction_ms":rec["writer_ms"],"commit_to_reply_ms":round(end-rec["writer_ms"],3),
                    "full_rebuilds_before_reply":len(closest),
                    "last_full_rebuild_to_reply_ms":round(end-max(closest),3) if closest else None})
    return out


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture_root",type=Path,help="Live private fixture directory or retained reduced trace JSON")
    parser.add_argument("control",type=Path)
    parser.add_argument("out",type=Path)
    args=parser.parse_args()
    windows=json.loads(args.control.read_text())["windows"]
    if args.fixture_root.is_file():
        rows=correlate_snapshot(json.loads(args.fixture_root.read_text()),windows)
        save(args.out,rows)
    else:
        rows=collect(args.fixture_root,windows,args.out)
    print("traces",len(rows))
