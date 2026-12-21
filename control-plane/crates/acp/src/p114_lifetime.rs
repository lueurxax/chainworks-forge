//! A durable, inherited Seatbelt identity for a P114 provider and its children.
use domain::ids::AgentExecutionId;

const PREFIX: &str = "org.chainworks.p114";

fn service_names(agent: AgentExecutionId) -> (String, String) {
    (
        format!("{PREFIX}.{agent}.member"),
        format!("{PREFIX}.{agent}.probe"),
    )
}

/// These names are never registered or looked up. The daemon asks Seatbelt
/// how a live process's profile would handle them.
pub fn profile_rules(agent: AgentExecutionId) -> String {
    let (member, probe) = service_names(agent);
    format!(
        "(deny mach-lookup (global-name \"{probe}\"))\n\
         (allow mach-lookup (global-name \"{member}\"))\n\
         (deny mach-register (global-name \"{member}\") (global-name \"{probe}\"))\n"
    )
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{
        collections::BTreeSet,
        ffi::{c_char, c_int, CString},
        sync::OnceLock,
    };

    type SandboxCheck = unsafe extern "C" fn(libc::pid_t, *const c_char, c_int, ...) -> c_int;
    const GLOBAL_NAME_WITHOUT_LOGGING: c_int = 0x4000_0002;
    const MAX_PIDS: usize = 32768;

    fn sandbox_check() -> Option<SandboxCheck> {
        static CHECK: OnceLock<Option<SandboxCheck>> = OnceLock::new();
        *CHECK.get_or_init(|| unsafe {
            // The desktop runtime retains this handle for its process lifetime.
            let library = libc::dlopen(
                c"/usr/lib/libsandbox.1.dylib".as_ptr(),
                libc::RTLD_LOCAL | libc::RTLD_LAZY,
            );
            if library.is_null() {
                return None;
            }
            let symbol = libc::dlsym(library, c"sandbox_check".as_ptr());
            (!symbol.is_null())
                .then(|| std::mem::transmute::<*mut libc::c_void, SandboxCheck>(symbol))
        })
    }

    fn lookup(check: SandboxCheck, pid: i32, name: &CString) -> Option<bool> {
        // The global-name variant accepts one NUL-terminated service name.
        match unsafe {
            check(
                pid,
                c"mach-lookup".as_ptr(),
                GLOBAL_NAME_WITHOUT_LOGGING,
                name.as_ptr(),
            )
        } {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }

    struct Label {
        probe: CString,
        member: CString,
        check: SandboxCheck,
    }

    impl Label {
        fn new(agent: AgentExecutionId) -> Option<Self> {
            let (member, probe) = service_names(agent);
            Some(Self {
                probe: CString::new(probe).ok()?,
                member: CString::new(member).ok()?,
                check: sandbox_check()?,
            })
        }

        fn matches(&self, pid: i32) -> Option<bool> {
            if lookup(self.check, pid, &self.probe)? {
                return Some(false);
            }
            lookup(self.check, pid, &self.member)
        }
    }

    pub fn observation_available() -> bool {
        static AVAILABLE: OnceLock<bool> = OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let agent = AgentExecutionId::new();
            let Some(label) = Label::new(agent) else {
                return false;
            };
            let pid = std::process::id() as i32;
            if lookup(label.check, pid, &label.probe) != Some(true)
                || lookup(label.check, pid, &label.member) != Some(true)
            {
                return false;
            }
            // The proof requires the inherited profile to survive a child
            // replacing its executable. Reject hosts which let a process
            // install a second profile to hide the original label.
            let first = format!("(version 1)(allow default){}", profile_rules(agent));
            let (member, _) = service_names(agent);
            let second =
                format!("(version 1)(allow default)(deny mach-lookup (global-name \"{member}\"))");
            let output = std::process::Command::new("/usr/bin/sandbox-exec")
                .args([
                    "-p",
                    &first,
                    "/usr/bin/sandbox-exec",
                    "-p",
                    &second,
                    "/usr/bin/true",
                ])
                .output();
            output.is_ok_and(|output| {
                output.status.code() == Some(71)
                    && String::from_utf8_lossy(&output.stderr)
                        .contains("sandbox_apply: Operation not permitted")
            })
        })
    }

    /// False while sandbox-exec is still initializing, true only once the
    /// process has the inherited label, None for unavailable observations.
    pub fn contains_process(agent: AgentExecutionId, pid: i32) -> Option<bool> {
        Label::new(agent)?.matches(pid)
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
    struct Lifetime {
        pid: i32,
        reserved: i32,
        seconds: u64,
        micros: u64,
    }

    extern "C" {
        fn chainworks_p114_process_snapshot(
            uid: u32,
            output: *mut Lifetime,
            capacity: usize,
            written: *mut usize,
        ) -> bool;
    }

    fn snapshot(uid: u32) -> Option<Vec<Lifetime>> {
        let mut processes = vec![Lifetime::default(); MAX_PIDS];
        let mut written = 0;
        // The helper copies only PIDs and timevals from the complete kernel
        // snapshot, including descendants whose credentials changed.
        let complete = unsafe {
            chainworks_p114_process_snapshot(
                uid,
                processes.as_mut_ptr(),
                processes.len(),
                &mut written,
            )
        };
        if !complete || written == 0 || written > processes.len() {
            return None;
        }
        processes.truncate(written);
        if !processes
            .iter()
            .any(|process| process.pid == std::process::id() as i32)
        {
            return None;
        }
        processes.sort_unstable_by_key(|process| process.pid);
        Some(processes)
    }

    /// Enumerate prospective label members. Signal delivery additionally requires
    /// checking the native audit token and label again for the selected lifetime.
    pub(crate) fn label_members(agent: AgentExecutionId, uid: u32) -> Option<Vec<i32>> {
        let label = Label::new(agent)?;
        Some(snapshot(uid)?.into_iter()
            .filter(|process| label.matches(process.pid) == Some(true))
            .map(|process| process.pid).collect())
    }

    /// Converge on an exact kernel inventory of live process identities
    /// without requiring unrelated activity to cease. A missed fork appears
    /// as an unclassified identity in the next inventory.
    pub fn tree_is_empty(agent: AgentExecutionId, uid: u32) -> bool {
        if uid != unsafe { libc::getuid() }
            || uid != unsafe { libc::geteuid() }
            || !observation_available()
        {
            return false;
        }
        let Some(label) = Label::new(agent) else {
            return false;
        };
        let Some(mut before) = snapshot(uid) else {
            return false;
        };
        let mut verified = BTreeSet::new();
        for _ in 0..8 {
            let mut observed = BTreeSet::new();
            for process in &before {
                if verified.contains(process) {
                    continue;
                }
                match label.matches(process.pid) {
                    Some(true) => return false,
                    Some(false) => {
                        observed.insert(*process);
                    }
                    None => {}
                }
            }
            let Some(after) = snapshot(uid) else {
                continue;
            };
            // Confirm the PID named the same lifetime throughout its lookup.
            // Same-lifetime unlabelled processes cannot become members of
            // this already-admitted provider's tree in a later scan.
            verified.retain(|process| after.binary_search(process).is_ok());
            verified.extend(after.iter().filter(|process| observed.contains(process)));
            if verified.len() == after.len() {
                return true;
            }
            before = after;
        }
        false
    }
}

#[cfg(target_os = "macos")]
pub use platform::{contains_process, observation_available, tree_is_empty};

#[cfg(not(target_os = "macos"))]
pub fn observation_available() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn contains_process(_: AgentExecutionId, _: i32) -> Option<bool> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn tree_is_empty(_: AgentExecutionId, _: u32) -> bool {
    false
}

#[cfg(target_os = "macos")]
pub(crate) use platform::label_members;
