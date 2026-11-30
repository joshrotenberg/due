use std::{fs, io, path::Path};

pub fn assert_stopped(run: &Path) {
    assert_eq!(
        fs::read_to_string(run.join("interrupt")).unwrap(),
        "SIGINT\n"
    );
    let pids = fs::read_to_string(run.join("pids")).unwrap();
    assert_eq!(
        pids.lines().count(),
        2,
        "expected the provider and its child"
    );
    for pid in pids.lines() {
        let pid = pid.parse::<libc::pid_t>().unwrap();
        assert!(pid > 0);
        // Signal zero checks existence without sending a signal.
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "process {pid} is still alive"
        );
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
}
