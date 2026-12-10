"""Short diagnostic pass only; intentionally excluded from measured samples."""

import json
import re
import sys
import time
import uuid

from forge_fixture import Fixture


if __name__ == "__main__":
    fixture = Fixture()
    try:
        fixture.start()
        print("tools", sorted(fixture.client.known), flush=True)
        if "--targets" in sys.argv:
            sample = fixture.command_targets(1, "probe")[0]
            for name, work in sample.items():
                print("case", name, fixture.client.call(work["tool"], work["args"]), flush=True)
                print("stage readback",fixture.read("SELECT stage_id,status,attempt_number FROM stage_executions WHERE run_id=?", (work["run"],)))
                print("journal",fixture.read("SELECT id,command_type,result_status,request_id FROM command_journal WHERE run_id=?", (work["run"],)))
            raise SystemExit(0)
        runs = {}
        for role in ["approve", "retry", "load"]:
            runs[role] = fixture.launch(role, role)
            print("launched", role, flush=True)
        for tick in range(18):
            time.sleep(2)
            stages = fixture.read("SELECT stage_id,status FROM stage_executions")
            agents = fixture.read("SELECT agent_id,status FROM agent_executions")
            active = len(list(runs["load"][1].glob("active-*")))
            print("tick", tick, stages, agents, active, fixture.read("SELECT kind,status FROM work_items"), flush=True)
            if active == 2 and any(s["stage_id"] == "retry" and s["status"] in ("failed", "blocked") for s in stages):
                break
        approvals = fixture.client.call("approvals.list", {})
        print("approvals", approvals, flush=True)
        print("approve", fixture.client.call("approvals.resolve", {"approval_id": approvals[0]["subject_id"],
              "resolution": "approve", "caller_request_id": str(uuid.uuid4())}), flush=True)
        retry = fixture.read("SELECT id FROM stage_executions WHERE stage_id='retry'")
        if retry:
            print("retry", fixture.client.call("stages.retry", {"stage_execution_id": retry[0]["id"],
                  "caller_request_id": str(uuid.uuid4())}), flush=True)
        print("journal", fixture.read("SELECT command_type,result_status,request_id FROM command_journal"))
        print("write_pressure", json.dumps(fixture.client.call("storage.write_pressure", {}))[:2600])
    finally:
        fixture.stop()
        log_path = fixture.root / "daemon.log"
        if log_path.is_file():
            log = re.sub(r"\x1b\[[0-9;]*m", "", log_path.read_text()).replace(fixture.token, "[private]")
            lines = [line for line in log.splitlines() if ("ERROR" in line or "WARN" in line)]
            print("isolated diagnostic events", "\n".join(lines[-14:])[:7000])
        fixture.close()
