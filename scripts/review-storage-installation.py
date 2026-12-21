"""Exercise the sealed daemon in a fresh macOS service profile. No product credentials."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import runpy
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT/"scripts"))
from review_storage_fixture import Client, new_key

LAUNCH = ROOT / "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist"
CHECKS = ("concurrent_first_launch", "interrupted_provisioning", "relaunch_after_reboot",
          "foreign_listener_or_cluster", "missing_existing_store", "binding_mismatch",
          "insufficient_space", "scheduled_backup", "restart_service", "upgrade",
          "interrupted_upgrade", "damaged_snapshot_refused", "restore_verified_backup")


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def tool(*args, **kwargs):
    return subprocess.run(list(map(str, args)), capture_output=True, check=True, timeout=90, **kwargs)


class Installation:
    def __init__(self, gate, root, candidate, identity, component):
        self.gate, self.root, self.identity = gate, root, identity
        self.home = root/"profile"
        self.home.mkdir(mode=0o700)
        self.support = self.home/"Library/Application Support/Chainworks Forge"
        self.support.mkdir(parents=True, mode=0o700)
        self.live = self.support/"ManagedPostgreSQL"
        self.status = self.support/"postgresql-status.json"
        self.app = root/"Forge.app"
        self.contents = self.app/"Contents"
        self.plist = self.contents/"Library/LaunchAgents"/LAUNCH.name
        self.plist.parent.mkdir(parents=True)
        shutil.copyfile(LAUNCH,self.plist)
        self.launch = plistlib.loads(self.plist.read_bytes())
        self.binary = self.app/self.launch["BundleProgram"]
        require(self.binary==self.contents/"MacOS/chainworks-forge-daemon","wrong launch executable")
        self.binary.parent.mkdir()
        shutil.copy2(candidate, self.binary)
        self.digest = gate["digest"](candidate)
        self.resources = self.contents/"Resources"
        self.resources.mkdir()
        self.pg = self.resources/"ForgePostgreSQL"
        shutil.copytree(component,self.pg)
        shutil.copy2(ROOT/"examples/agents/agents.yaml", self.resources/"agents.yaml")
        (self.resources/"bundled-daemon-build-sha.txt").write_text("1"*40+"\n")
        # A separate, non-launchable shell keeps the daemon signature byte for byte.
        tool("clang","-x","c","-","-o",self.binary.parent/"Proof",input=b"int main(void){return 1;}")
        self.seal("1")
        keychain = root/"installation.keychain-db"
        helper = root/"enroll"
        source = root/"enroll.c"
        source.write_text(gate["KEYCHAIN_PROVISION_C"])
        tool("clang", "-framework","CoreFoundation","-framework","Security",source,"-o",helper)
        # Create an empty, isolated login domain, with an unrelated sentinel.
        # All service items must be provisioned by Forge.
        tool(helper,keychain,self.binary,"proof_sentinel",
             input=(secrets.token_urlsafe(32)+"\n"+secrets.token_urlsafe(32)).encode())
        keychain.chmod(0o600)
        self.seen = []
        self.pending = {}
        self.token = None

    def seal(self, version):
        (self.contents/"Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier":"xax.Chainworks-Forge.InstallProof",
            "CFBundleExecutable":"Proof","CFBundlePackageType":"APPL","CFBundleVersion":version}))
        tool("codesign","--force","--options","runtime","--sign",self.identity,self.app)
        tool("codesign","--verify","--strict",self.app)
        require(self.gate["digest"](self.binary)==self.digest,"daemon changed in package")

    def launch_process(self):
        env={"PATH":"/usr/bin:/bin","TMPDIR":str(self.root),"HOME":str(self.home),
             "GRAPHQL_ADDR":"127.0.0.1:0","MODE":self.launch["EnvironmentVariables"]["MODE"]}
        require(env["MODE"]=="packaged-app","invalid LaunchAgent mode")
        i=len(self.seen)
        with (self.root/f"process-{i}.log").open("xb") as f:
            p=subprocess.Popen([self.binary],cwd=self.home,env=env,stdin=subprocess.DEVNULL,
                stdout=f,stderr=subprocess.STDOUT,start_new_session=True)
        self.pending[p.pid]=p
        self.seen.append({"pid":p.pid,"role":"daemon","exit":None})
        return p

    def end(self,p, *, expected):
        if expected==0 and p.poll() is None:
            p.send_signal(signal.SIGTERM)
        code=p.wait(timeout=55)
        self.pending.pop(p.pid)
        next(e for e in self.seen if e["pid"]==p.pid)["exit"]=code
        require(code==expected,f"unexpected service exit {code}, expected {expected}")

    def stopped(self, code, *, check_status=True):
        self.end(self.launch_process(),expected=1)
        if check_status:
            record=json.loads(self.status.read_bytes())
            require(record["state"]=="hold" and record["detail"]==code,
                    "unexpected refusal: "+str(record.get("detail")))

    def start(self):
        p=self.launch_process()
        deadline=time.monotonic()+80
        while time.monotonic()<deadline:
            if p.poll() is not None:
                cause=json.loads(self.status.read_bytes())["detail"] if self.status.exists() else "before service"
                raise RuntimeError("installation unavailable: "+cause)
            try:
                port=int((self.support/"daemon.port").read_text().strip())
                auth=json.loads((self.home/".chainworks/auth/principals.json").read_bytes())
                token=next(a["token"] for a in auth["principals"] if a["id"]=="default-operator")
                # The UI bootstrap bearer must remain unable to create ideas.
                require(not Client(port,token).known,"bootstrap bearer gained MCP privileges")
                client=Client(port,self.token) if self.token else None
            except (FileNotFoundError,ConnectionError,ValueError,RuntimeError,TimeoutError):
                time.sleep(.15)
                continue
            record=json.loads(self.status.read_bytes())
            health=record["maintenance"]
            require(record["state"]=="ready" and record["last_verified_backup"]>0
                    and health["durable"] and health["autovacuum"] and health["wal_bytes"]>0
                    and health["checkpoints"]>=0 and health["free_bytes"]>=10*1024**3,
                    "unverified service health")
            return p,client
        raise RuntimeError("service startup timeout")

    def cleanup(self):
        for p in list(self.pending.values()):
            if p.poll() is None:
                p.terminate()
            p.wait(timeout=55)

    def authorize_test_operator(self):
        # A separate isolated principal. Never expand the UI bearer's policy.
        path=self.home/".chainworks/auth/principals.json"
        auth=json.loads(path.read_bytes())
        self.token=secrets.token_urlsafe(32)
        auth["principals"].append(dict(id="p115-install-test",token=self.token,
            **{"class":"operator"},surface_policies={"mcp":{"allowed_tools":["ideas.create","ideas.list"]}}))
        path.write_text(json.dumps(auth))


def exercise(lab):
    checked=[]
    # No previously administered PostgreSQL instance or profile is present.
    lab.live.mkdir(mode=0o700)
    sentinel=lab.live/"other"
    sentinel.write_bytes(b"untouched")
    lab.stopped("managed_storage_owner_mismatch_or_missing_restore_required")
    require(list(lab.live.iterdir())==[sentinel] and sentinel.read_bytes()==b"untouched","foreign directory modified")
    sentinel.unlink()
    lab.live.rmdir()
    space=lab.support/"insufficient-space"
    space.touch()
    lab.stopped("managed_storage_insufficient_space")
    require(not lab.live.exists(),"installation without reserve")
    space.unlink()
    checked.append("insufficient_space")

    marker=lab.support/"interrupt-preparation"
    marker.touch()
    a=lab.launch_process()
    b=lab.launch_process()
    lab.end(a,expected=1)
    lab.end(b,expected=1)
    require(json.loads(lab.status.read_bytes())["detail"]=="managed_preparation_interrupted"
            and not lab.live.exists() and len(list(lab.support.glob(".prepare-*")))==1,
            "concurrent or interrupted preparation created a second store")
    marker.unlink()
    checked.extend(["concurrent_first_launch","interrupted_provisioning"])
    p,_=lab.start()
    require(len(list(lab.support.glob("snapshot-*")))==1,"initial backup missing")
    lab.stopped(None,check_status=False)
    require(p.poll() is None,"second launch displaced owner")
    lab.end(p,expected=0)
    checked.append("scheduled_backup")
    lab.authorize_test_operator()

    profile=lab.live/"profile.json"
    original=profile.read_bytes()
    port=json.loads(original)["port"]
    with socket.socket() as other:
        other.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
        other.bind(("127.0.0.1",port))
        other.listen()
        lab.stopped("managed_address_in_use")
        require(other.getsockname()==("127.0.0.1",port),"foreign listener changed")
    checked.append("foreign_listener_or_cluster")
    profile.write_text(json.dumps(dict(json.loads(original),port=1)))
    lab.stopped("managed_profile_binding_mismatch")
    profile.write_bytes(original)
    checked.append("binding_mismatch")

    p,client=lab.start()
    args={"title":"P115 installation","body":"durable operator receipt","idempotency_key":new_key()}
    first=client.call("ideas.create",args)
    require(first["journal_id"] and first["idea"]["id"],"missing receipt")
    def verify(client):
        rows=client.call("ideas.list",{})
        require(len(rows)==1 and rows[0]["id"]==first["idea"]["id"]
                and client.call("ideas.create",args)==first and client.call("ideas.list",{})==rows,
                "missing, stale or duplicated receipt")
    verify(client)
    lab.end(p,expected=0)
    checked.append("restart_service")

    saved=lab.live.with_name("disconnected")
    lab.live.rename(saved)
    lab.stopped("managed_storage_owner_mismatch_or_missing_restore_required")
    require(not lab.live.exists(),"missing store replaced")
    saved.rename(lab.live)
    checked.append("missing_existing_store")
    p,client=lab.start()
    verify(client)
    lab.end(p,expected=0)
    checked.append("relaunch_after_reboot")

    lab.seal("2")
    marker=lab.support/"interrupt-upgrade"
    marker.touch()
    lab.stopped("managed_upgrade_interrupted")
    marker.unlink()
    checked.append("interrupted_upgrade")
    copies=set(lab.support.glob("snapshot-*"))
    p,client=lab.start()
    verify(client)
    require(profile.read_bytes()==original and len(list((lab.support/"execution").iterdir()))==1,
            "changed authority during upgrade")
    lab.end(p,expected=0)
    checked.append("upgrade")
    snapshot,=set(lab.support.glob("snapshot-*"))-copies
    require((snapshot/"data/PG_VERSION").read_text().strip()=="18"
            and len(list((snapshot/"execution").glob("*/objects")))==1
            and len(list((snapshot/"execution").glob("*/execution-archive")))==1,
            "verified copy incomplete")
    # A detached or changed copy cannot be reported as a verified recovery
    # point. Only this disposable harness moves data, with all writers stopped.
    fault=snapshot/"data"/"invalid-copy"
    with fault.open("xb") as f:
        f.write(b"altered cold copy")
    lab.stopped("managed_backup_unverified")
    fault.unlink()
    checked.append("damaged_snapshot_refused")
    require(not lab.pending and not list(lab.root.rglob("postmaster.pid")),
            "active process before isolated restore")
    (lab.live/"data").rename(lab.root/"offline-server")
    (lab.support/"execution").rename(lab.root/"offline-execution")
    shutil.copytree(snapshot/"data",lab.live/"data")
    shutil.copytree(snapshot/"execution",lab.support/"execution")
    p,client=lab.start()
    verify(client)
    lab.end(p,expected=0)
    require(profile.read_bytes()==original,"binding changed across restored service")
    checked.append("restore_verified_backup")
    require(sorted(checked)==sorted(CHECKS),"incomplete installation proof")
    return {"checks":checked,"launches":[[r["role"],r["pid"],r["exit"]] for r in lab.seen],
            "passed":True,"initial_profile":"empty","production_eligible":False,
            "confirmed_journal_sha256":hashlib.sha256(first["journal_id"].encode()).hexdigest(),
            "component_sha256":lab.gate["digest"](lab.pg/"bin/postgres"),
            "package_plist_sha256":lab.gate["digest"](lab.plist)}

def qualify(candidate,directory,env,receipt,gate):
    identity=gate["find_developer_id_identity"]()
    require(identity is not None, "packaging identity unavailable")
    print("Checking packaged PostgreSQL on a fresh isolated profile", flush=True)
    with tempfile.TemporaryDirectory(prefix="forge-p115-",dir="/private/tmp") as tmp:
        root=Path(tmp).resolve()
        package=root/"ForgePostgreSQL"
        gate["run"](["/bin/bash",str(ROOT/"scripts/review-storage-embed-postgresql.sh"),
                       str(package),identity[0]],directory/"installation-build.log",env=env,timeout=900)
        lab=Installation(gate,root,candidate,identity[0],package)
        require(lab.digest==receipt["binary_sha256"],"different installation candidate")
        gate["run"]([sys.executable,"-B",str(Path(__file__).resolve()),str(root)],
                directory/"installation.log",env=env,timeout=720,
                observe=(directory,"installation",lab.binary,receipt["source_sha256"]))
        result=json.loads((root/"result.json").read_bytes())
        require(gate["digest"](lab.binary)==lab.digest and not list(root.rglob("postmaster.pid")),
                "installation process still running or image changed")
        result.update(binary_sha256=lab.digest,source_sha256=receipt["source_sha256"],
                      revision=receipt["revision"],schema_version="review_storage_installation_v6")
        receipt["installation_sha256"]=gate["V6"]["seal"](directory/"installation.json",result)
        gate["V6"]["verify_installation"](directory,receipt)


def observed(root):
    root=root.resolve(strict=True)
    require(root.parent==Path("/private/tmp") and root.name.startswith("forge-p115-")
            and root.stat().st_uid==os.getuid() and root.stat().st_mode & 0o077==0,
            "private installation fixture required")
    gate=runpy.run_path(str(ROOT/"scripts/review-storage-gate.py"))
    lab=Installation.__new__(Installation)
    lab.root,lab.gate=root,gate
    lab.home=root/"profile"
    lab.support=lab.home/"Library/Application Support/Chainworks Forge"
    lab.live=lab.support/"ManagedPostgreSQL"
    lab.status=lab.support/"postgresql-status.json"
    lab.app=root/"Forge.app"
    lab.contents=lab.app/"Contents"
    lab.plist=lab.contents/"Library/LaunchAgents"/LAUNCH.name
    lab.launch=plistlib.loads(lab.plist.read_bytes())
    lab.binary=lab.app/lab.launch["BundleProgram"]
    lab.pg=lab.contents/"Resources/ForgePostgreSQL"
    lab.identity=gate["find_developer_id_identity"]()[0]
    lab.digest=gate["digest"](lab.binary)
    lab.pending,lab.seen,lab.token={},[],None
    require(lab.binary==lab.contents/"MacOS/chainworks-forge-daemon" and lab.binary.resolve()==lab.binary
            and lab.support.resolve()==lab.support and lab.plist.read_bytes()==LAUNCH.read_bytes(),
            "indirect launch profile")
    try:
        result=exercise(lab)
        (root/"result.json").write_text(json.dumps(result))
    finally:
        lab.cleanup()


if __name__=="__main__":
    observed(Path(sys.argv[1]))
