//! Bounded snapshots of kernel process metadata.

use std::io;

#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_PROCESSES: usize = 16_384;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Identity {
    pub pid: u32,
    pub start: (u64, u64),
}

pub(super) struct Process {
    pub identity: Identity,
    pub ppid: u32,
    pub pgid: u32,
    pub session: Option<u32>,
    pub alive: bool,
    pub name: String,
}

pub(super) struct Snapshot {
    pub processes: Vec<Process>,
    pub truncated: bool,
}

pub(super) fn list() -> io::Result<Snapshot> {
    #[cfg(feature = "cli-test-fixture")]
    if std::env::var_os("DUE_TEST_PROCESS_LIST_UNAVAILABLE").is_some() {
        return Err(io::Error::other("injected process listing failure"));
    }
    platform::list()
}

pub(super) use platform::inspect;

pub(super) enum Probe {
    Read(Process),
    Unreadable,
    Gone,
}

pub(super) fn probe(pid: u32) -> Probe {
    if let Ok(process) = inspect(pid) {
        return Probe::Read(process);
    }
    if exists(pid) {
        Probe::Unreadable
    } else {
        Probe::Gone
    }
}

pub(super) fn exited(identity: Identity) -> bool {
    match inspect(identity.pid) {
        Ok(process) => process.identity != identity || !process.alive,
        Err(_error) => {
            // macOS returns ESRCH for an unreaped provider whose pipes are
            // still held open by descendants. Signal zero can still see it.
            #[cfg(target_os = "macos")]
            if _error.raw_os_error() == Some(libc::ESRCH) {
                return true;
            }
            !exists(identity.pid)
        }
    }
}

fn exists(_pid: u32) -> bool {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(_pid)
        && pid > 0
    {
        // SAFETY: A positive PID and signal zero only check existence.
        return unsafe { libc::kill(pid, 0) } == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_stat(pid: u32, bytes: &[u8]) -> Option<Process> {
    // The comm field can include whitespace, newlines and parentheses.
    let open = bytes.iter().position(|&byte| byte == b'(')?;
    let close = bytes.iter().rposition(|&byte| byte == b')')?;
    let mut fields = std::str::from_utf8(bytes.get(close + 1..)?)
        .ok()?
        .split_ascii_whitespace();
    let state = fields.next()?;
    let ppid = fields.next()?.parse().ok()?;
    let pgid = fields.next()?.parse().ok()?;
    let session = fields.next()?.parse().ok()?;
    // num_threads is field 20, between session (6) and starttime (22).
    let threads: u32 = fields.nth(13)?.parse().ok()?;
    let start = fields.nth(1)?.parse().ok()?;
    let alive = match state {
        "Z" => threads > 1,
        "X" | "x" => false,
        _ => true,
    };
    Some(Process {
        identity: Identity {
            pid,
            start: (start, 0),
        },
        ppid,
        pgid,
        session: Some(session),
        alive,
        name: String::from_utf8_lossy(bytes.get(open + 1..close)?).into_owned(),
    })
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::{fs, io::Read};

    pub fn inspect(pid: u32) -> io::Result<Process> {
        let mut bytes = Vec::new();
        fs::File::open(format!("/proc/{pid}/stat"))?
            .take(4096)
            .read_to_end(&mut bytes)?;
        parse_linux_stat(pid, &bytes).ok_or_else(|| io::Error::other("invalid /proc stat"))
    }

    pub fn list() -> io::Result<Snapshot> {
        // Check that procfs is readable even if individual processes disappear
        // or are hidden from us while enumerating the table.
        inspect(std::process::id())?;
        let mut entries = fs::read_dir("/proc")?;
        let mut processes = Vec::new();
        for entry in entries.by_ref().take(MAX_PROCESSES) {
            let entry = entry?;
            if let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                && let Ok(process) = inspect(pid)
            {
                processes.push(process);
            }
        }
        let truncated = entries.next().transpose()?.is_some();
        processes.sort_unstable_by_key(|process| process.identity.pid);
        Ok(Snapshot {
            processes,
            truncated,
        })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{mem::MaybeUninit, ptr};

    pub fn inspect(pid: u32) -> io::Result<Process> {
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: The kernel receives a writable buffer of the advertised size.
        let read = unsafe {
            libc::proc_pidinfo(
                pid as libc::pid_t,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if read != size {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: A full proc_bsdinfo was written on success.
        let info = unsafe { info.assume_init() };
        if info.pbi_pid != pid {
            return Err(io::Error::other("unexpected process ID from proc_pidinfo"));
        }
        // SAFETY: getsid takes a process ID and does not dereference pointers.
        let session = unsafe { libc::getsid(pid as libc::pid_t) };
        let name: Vec<_> = info
            .pbi_comm
            .into_iter()
            .take_while(|&byte| byte != 0)
            .map(|byte| byte as u8)
            .collect();
        Ok(Process {
            identity: Identity {
                pid,
                start: (info.pbi_start_tvsec, info.pbi_start_tvusec),
            },
            ppid: info.pbi_ppid,
            pgid: info.pbi_pgid,
            session: u32::try_from(session).ok(),
            alive: info.pbi_status != libc::SZOMB,
            name: String::from_utf8_lossy(&name).into_owned(),
        })
    }

    pub fn list() -> io::Result<Snapshot> {
        inspect(std::process::id())?;
        // SAFETY: A null buffer with size zero queries the estimated PID count.
        let estimate = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
        if estimate <= 0 {
            return Err(io::Error::last_os_error());
        }
        let capacity = (estimate as usize + 128).min(MAX_PROCESSES);
        let mut pids = vec![0 as libc::pid_t; capacity];
        let bytes = (capacity * size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: The PID buffer is writable for the advertised number of bytes.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if count <= 0 {
            return Err(io::Error::last_os_error());
        }
        let truncated = count as usize >= capacity;
        pids.truncate(count as usize);
        pids.sort_unstable();
        pids.dedup();
        let processes = pids
            .into_iter()
            .filter(|&pid| pid > 0)
            .filter_map(|pid| inspect(pid as u32).ok())
            .collect();
        Ok(Snapshot {
            processes,
            truncated,
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use super::*;

    pub fn inspect(_pid: u32) -> io::Result<Process> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn list() -> io::Result<Snapshot> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn lists_this_process_with_a_stable_start_time() {
        let pid = std::process::id();
        let identity = inspect(pid).unwrap().identity;
        assert_ne!(identity.start, (0, 0));
        for _ in 0..2 {
            let process = list()
                .unwrap()
                .processes
                .into_iter()
                .find(|process| process.identity.pid == pid)
                .expect("test process in listing");
            assert_eq!(process.identity, identity);
            assert!(process.alive);
            assert_ne!(process.ppid, 0);
            assert_ne!(process.pgid, 0);
            assert!(!process.name.is_empty());
        }
    }

    #[test]
    fn linux_zombie_leader_is_alive_while_other_threads_remain() {
        for (threads, alive) in [(1, false), (2, true)] {
            let stat = format!(
                "15 (name with ) paren) Z 3 15 3 0 -1 0 0 0 0 0 0 0 0 0 20 0 {threads} 0 12345"
            );
            let process = parse_linux_stat(15, stat.as_bytes()).unwrap();
            assert_eq!(process.name, "name with ) paren");
            assert_eq!(process.identity.start, (12345, 0));
            assert_eq!(process.alive, alive);
        }
    }
}
