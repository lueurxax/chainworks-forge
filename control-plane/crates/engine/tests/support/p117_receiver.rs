//! Exercise the separately implemented Python acceptance receiver over HTTP.
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

pub struct Receiver {
    process: Child,
    pub target: String,
}

impl Receiver {
    pub fn start(storage: &Path, lose_reply: bool) -> Self {
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts");
        let mut process=Command::new("python3").args(["-B","-u","-c",
            "import sys,signal; signal.alarm(120); sys.path.insert(0,sys.argv[1]); from p117_acceptance import serve; serve(sys.argv[2],type('Port',(),{'send':staticmethod(print),'close':staticmethod(lambda:None)})(),sys.argv[3]=='drop')"])
            .arg(scripts).arg(storage).arg(if lose_reply {"drop"} else {"ack"})
            .stdout(Stdio::piped()).spawn().unwrap();
        let mut port = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        let port: u16 = port.trim().parse().expect("Python receiver port");
        Self {
            process,
            target: format!("http://127.0.0.1:{port}/upload"),
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

// The receiver is an external Python service with its own journal. Its
// independent readback must never use the control plane's PostgreSQL fixture.
#[derive(serde::Deserialize)]
pub struct Journal {
    pub requests: i64,
    pub uploads: Vec<Upload>,
}

#[derive(serde::Deserialize)]
pub struct Upload {
    pub operation: String,
    pub sha256: String,
    pub upload_id: String,
}

pub fn journal(storage: &Path) -> Journal {
    let output = Command::new("python3")
        .args(["-I", "-B", "-c", r#"
from pathlib import Path
import json, sqlite3, sys
uri = Path(sys.argv[1]).resolve(strict=True).as_uri() + '?mode=ro'
with sqlite3.connect(uri, uri=True) as db:
    db.row_factory = sqlite3.Row
    db.execute('BEGIN')
    print(json.dumps(dict(requests=db.execute('SELECT count(*) FROM requests').fetchone()[0],
                          uploads=[dict(row) for row in db.execute('SELECT * FROM uploads')])))
"#])
        .arg(storage.join("receiver.db"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}
