"""Observe the native sandbox Connect step from a separate loopback HTTP receiver."""
import argparse
import http.client
import http.server
import json
import multiprocessing
import tempfile
from pathlib import Path
from unittest.mock import patch

import yaml
from stock_route import CATALOG, guarded_daemon
from common import Lab, digest_file, sha, version, write
import release_suffix


def receiver(channel, output):
    class Handler(http.server.BaseHTTPRequestHandler):
        def record(self):
            with output.open("a") as out:
                out.write(json.dumps({"method": self.command, "path": self.path}) + "\n")
            self.send_response(204)
            self.end_headers()
        do_POST = do_GET = do_PUT = do_HEAD = do_PATCH = record

        def log_message(self, *args):
            pass

    with http.server.HTTPServer(("127.0.0.1", 0), Handler) as server:
        channel.send(server.server_port)
        server.serve_forever()


def main(args):
    with tempfile.TemporaryDirectory(prefix="p117-connect-counter-") as tmp:
        events = Path(tmp) / "receiver.jsonl"
        reader, writer = multiprocessing.Pipe(duplex=False)
        proc = multiprocessing.Process(target=receiver, args=(writer, events))
        proc.start()
        row = {"binary_sha256": digest_file(args.binary),
               "scope": "stock native Git, Connect and finalizer with the registered synthetic release preconditions"}
        try:
            if not reader.poll(5):
                raise RuntimeError("local receiver did not start")
            port = reader.recv()
            url = f"http://127.0.0.1:{port}/sandbox/upload"
            def calibrate(phase):
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                try:
                    conn.request("POST", "/control/" + phase, body=b"")
                    assert conn.getresponse().status == 204
                finally:
                    conn.close()
            calibrate("before")
            instances = []
            class NamedReceiverLab(Lab):
                def start(self):
                    if "observer" not in row:
                        row["observer"] = guarded_daemon(self, yaml.safe_load(CATALOG.read_bytes()))
                        instances.append(self)
                    super().start()
                    normal = self.client.call
                    def call(name, arguments):
                        if name == "runs.start":
                            delivery = json.loads(arguments["delivery_configuration_json"])
                            delivery["release_target_id"] = url
                            arguments = {**arguments, "delivery_configuration_json": json.dumps(delivery)}
                        return normal(name, arguments)
                    self.client.call = call
            trial = row["controlled_release"] = {}
            with patch.object(release_suffix, "Lab", NamedReceiverLab):
                release_suffix.run_arm(args.binary.resolve(), "api", trial, keep=True)
            finalizer = next(e for e in trial["peer"] if e["task"] == "finalize_run_and_produce_receipts")
            binding = finalizer["inputs"]["connect_upload_receipt"]
            lab = instances[0]
            lab.start()
            try:
                record = version(lab.client, trial["run_id"], binding["generation"], "connect_upload_receipt")
                assert sha(record["content"].encode()) == record["sha256"] == binding["sha256"]
                row["reopened_connect_generation"] = binding
                got = json.loads(record["content"])
            finally:
                lab.stop()
            calibrate("after")
            requests = [json.loads(line) for line in events.read_text().splitlines()]
            row["receiver_pid"] = proc.pid
            row["receiver_control"] = [r for r in requests if r["path"].startswith("/control/")]
            row["receiver_requests_from_forge"] = [r for r in requests if not r["path"].startswith("/control/")]
            assert [r["path"] for r in row["receiver_control"]] == ["/control/before", "/control/after"]
            assert got["release_target_id"] == url and got["status"] == "success"
            row["external_delivery_confirmed"] = any(r["path"] == "/sandbox/upload" for r in row["receiver_requests_from_forge"])
            row["local_connect_receipt"] = got
            row["completed_release_suffix"] = all(trial["checks"].values())
        except Exception as exc:
            row["error"] = repr(exc)
            raise
        finally:
            proc.terminate()
            proc.join(5)
            write(args.out, row)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    main(parser.parse_args())
