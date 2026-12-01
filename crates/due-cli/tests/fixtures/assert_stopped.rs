use std::{fs, path::Path};

#[path = "assert_interrupt.rs"]
mod interrupt;
pub use interrupt::INTERRUPT_GRACE;
use interrupt::{assert_interrupt, process_is_gone};

pub fn assert_stopped(run: &Path) {
    let pids = fs::read_to_string(run.join("pids")).unwrap();
    let pids: Vec<_> = pids.lines().map(|pid| pid.parse().unwrap()).collect();
    assert_eq!(pids.len(), 2, "expected the provider and its child");
    assert_interrupt(run, &pids);
    for pid in pids {
        assert!(process_is_gone(pid), "process {pid} still exists");
    }
}
