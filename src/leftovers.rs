use std::collections::HashSet;
use std::path::Path;
#[cfg(not(target_os = "linux"))]
use std::process::{Command, Stdio};

use rustix::process::{Pid, Signal, getpgid, kill_process};

#[cfg(not(target_os = "linux"))]
use crate::child::spawn;

/// End the processes that have this directory for their temporary files: what a test left running, which
/// can go on for good with a change, also where it is in a group of its own.
pub fn end_with(temporary: &Path) {
    end_others_with(temporary, &HashSet::new());
}

/// The same, but for the processes of the groups that still run, such as a Vitest that stays.
pub fn end_others_with(temporary: &Path, running: &HashSet<u32>) {
    let wanted = format!("TMPDIR={}", temporary.display());
    let runs = |pid: &Pid| getpgid(Some(*pid)).is_ok_and(|group| running.contains(&group.as_raw_nonzero().get().cast_unsigned()));
    for pid in processes_with(&wanted).into_iter().filter_map(Pid::from_raw).filter(|pid| !runs(pid)) {
        let _ = kill_process(pid, Signal::KILL);
    }
}

#[cfg(target_os = "linux")]
fn processes_with(variable: &str) -> Vec<i32> {
    let has = |pid: &i32| {
        let environment = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        String::from_utf8_lossy(&environment).contains(variable)
    };
    let names = std::fs::read_dir("/proc").into_iter().flatten().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok());
    names.filter(has).collect()
}

/// It leaves out programs of the system, which do not show their environment.
#[cfg(not(target_os = "linux"))]
fn processes_with(variable: &str) -> Vec<i32> {
    let mut command = Command::new("ps");
    command.args(["-AEwwo", "pid=,command="]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let listed = spawn(&mut command).and_then(|listing| listing.wait_with_output());
    let listed = listed.map(|listed| String::from_utf8_lossy(&listed.stdout).into_owned()).unwrap_or_default();
    listed.lines().filter(|line| line.contains(variable)).filter_map(|line| line.split_whitespace().next()?.parse().ok()).collect()
}
