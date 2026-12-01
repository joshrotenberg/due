use std::{fs, io, path::Path, time::Duration};

pub const INTERRUPT_GRACE: Duration = Duration::from_secs(6);

pub fn assert_interrupt(run: &Path, pids: &[libc::pid_t]) {
    let marker = run.join("interrupt");
    match fs::read_to_string(&marker) {
        Ok(value) => assert_eq!(
            value,
            "SIGINT\n",
            "unexpected marker at {}",
            marker.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let [provider, child] = *pids else {
                panic!("expected the provider and its child, got {pids:?}");
            };
            let grace = INTERRUPT_GRACE.as_secs();
            panic!(
                "SIGINT not handled within {grace} s ({}): provider {provider} gone: {}, child {child} gone: {}",
                run.display(),
                process_is_gone(provider),
                process_is_gone(child)
            );
        }
        Err(error) => panic!("could not read {}: {error}", marker.display()),
    }
}

pub fn process_is_gone(pid: libc::pid_t) -> bool {
    assert!(pid > 0);
    // Signal zero checks existence without sending a signal.
    (unsafe { libc::kill(pid, 0) }) == -1
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}
