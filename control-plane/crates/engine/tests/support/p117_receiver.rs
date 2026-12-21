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
