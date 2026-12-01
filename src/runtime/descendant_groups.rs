//! Process groups of a worker's descendants that live outside the worker's own group.
//!
//! The shell tool starts every command in its own process group, so a `killpg`
//! of a session worker's group never reaches those commands: they are
//! reparented to init and keep running. The killer takes a snapshot of the
//! worker's process tree before it signals the worker (afterwards the parent
//! links are gone) and signals every group found in it. Nothing here depends on
//! the worker running code after `SIGKILL`.

use std::collections::{HashMap, HashSet};

/// One row of the process table.
#[cfg(unix)]
struct ProcessRow {
    ppid: i32,
    pgid: i32,
    /// The process has exited and waits to be reaped by its parent.
    zombie: bool,
}

/// Group ids of all live descendants of `root_pid` that are not in `root_pgid`
/// and are neither init nor this process's own group.
#[cfg(unix)]
pub(crate) fn foreign_groups_of(root_pid: i32, root_pgid: i32) -> Vec<i32> {
    // SAFETY: `getpgrp` takes no arguments, cannot fail and touches no memory.
    #[allow(unsafe_code)]
    let own_pgid = unsafe { libc::getpgrp() };
    let table = process_table().unwrap_or_default();
    let mut seen: HashSet<i32> = HashSet::from([root_pid]);
    let mut frontier = vec![root_pid];
    let mut groups: Vec<i32> = Vec::new();
    while let Some(parent) = frontier.pop() {
        for (pid, row) in &table {
            if row.ppid == parent && seen.insert(*pid) {
                frontier.push(*pid);
                if row.pgid > 1 && row.pgid != root_pgid && row.pgid != own_pgid && !groups.contains(&row.pgid) {
                    groups.push(row.pgid);
                }
            }
        }
    }
    groups
}

/// Whether process group `pgid` still has a member that runs code, that is a
/// member that is not a zombie. `None` when the process table cannot be read,
/// so a caller cannot tell.
///
/// Darwin's `killpg` answers `EPERM` for a group whose only members are
/// zombies (an exited leader its parent has not reaped yet), where Linux
/// delivers the signal. A caller uses this check to tell that answer from a
/// real refusal.
#[cfg(unix)]
pub(crate) fn group_has_live_member(pgid: i32) -> Option<bool> {
    let table = process_table()?;
    Some(table.values().any(|row| row.pgid == pgid && !row.zombie))
}

/// `SIGKILL` each group; errors (group already gone) are ignored.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn kill_groups(groups: &[i32]) {
    for pgid in groups.iter().copied().filter(|pgid| *pgid > 1) {
        // SAFETY: `pgid` is a positive group id read from the process table;
        // `killpg` only delivers a signal and dereferences no pointer.
        unsafe { libc::killpg(pgid, libc::SIGKILL) };
    }
}

/// pid -> row for every visible process; `None` when `/proc` cannot be listed.
#[cfg(target_os = "linux")]
fn process_table() -> Option<HashMap<i32, ProcessRow>> {
    let mut table = HashMap::new();
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // The command name is parenthesised and may contain spaces or parens;
        // the fields after the last `)` are: state ppid pgrp ...
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let zombie = fields.next().is_some_and(|state| state == "Z");
        let ppid = fields.next().and_then(|field| field.parse::<i32>().ok());
        let pgid = fields.next().and_then(|field| field.parse::<i32>().ok());
        if let (Some(ppid), Some(pgid)) = (ppid, pgid) {
            table.insert(pid, ProcessRow { ppid, pgid, zombie });
        }
    }
    Some(table)
}

/// pid -> row for every visible process, read through `ps`; `None` when `ps`
/// cannot be run or fails.
#[cfg(all(unix, not(target_os = "linux")))]
fn process_table() -> Option<HashMap<i32, ProcessRow>> {
    let mut table = HashMap::new();
    let Ok(output) = std::process::Command::new("ps")
        .args(["-ax", "-o", "pid=,ppid=,pgid=,stat="])
        .output()
    else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let pid = fields.next().and_then(|field| field.parse::<i32>().ok());
        let ppid = fields.next().and_then(|field| field.parse::<i32>().ok());
        let pgid = fields.next().and_then(|field| field.parse::<i32>().ok());
        let zombie = fields.next().is_some_and(|state| state.starts_with('Z'));
        if let (Some(pid), Some(ppid), Some(pgid)) = (pid, ppid, pgid) {
            table.insert(pid, ProcessRow { ppid, pgid, zombie });
        }
    }
    Some(table)
}
