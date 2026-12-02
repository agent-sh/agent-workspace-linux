use super::{process_start_ticks_from_proc_stat, process_state_from_proc_stat, DaemonState};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
};

// Session servers and desktop helpers inherit this from the daemon. Only app
// launches remove it. An adopted app can therefore clear its environment,
// create a new process group or call setsid and still count as work.
pub(super) const HELPER_SESSION: &str = "_AGENT_WORKSPACE_HELPER_SESSION";

pub(super) struct WorkspaceChildren {
    session_processes: BTreeMap<u32, u64>,
}

fn direct_children() -> Result<Vec<u32>> {
    fs::read_to_string("/proc/thread-self/children")?
        .split_whitespace()
        .map(|value| value.parse().context("invalid workspace child PID"))
        .collect()
}

fn inspect_child(kind: libc::idtype_t, pid: u32) -> io::Result<Option<libc::siginfo_t>> {
    // WNOWAIT observes exits without consuming a Child handle owned by the backend.
    let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT | libc::__WNOTHREAD;
    if unsafe { libc::waitid(kind, pid, &mut status, options) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ECHILD) {
            return Ok(None);
        }
        return Err(error);
    }
    Ok(Some(status))
}

impl WorkspaceChildren {
    pub(super) fn track() -> Result<Self> {
        // Session startup is complete. These Child handles belong to the
        // backend, which waits for them itself during shutdown.
        let mut session_processes = BTreeMap::new();
        let seen = direct_children()?.into_iter().collect();
        for &pid in &seen {
            if let Some(start) = super::process_start_ticks(pid) {
                session_processes.insert(pid, start);
            } else {
                anyhow::bail!("could not identify session process {pid}");
            }
        }
        let children = Self { session_processes };
        anyhow::ensure!(
            !children.exit_needs_recheck(&seen)?,
            "session children changed during startup"
        );
        // The daemon now adopts orphans from its own descendant tree. Linux
        // reparents them before reporting their parent's exit to waitpid.
        if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error()).context("track orphaned workspace jobs");
        }
        Ok(children)
    }

    pub(super) fn has_adopted_work(&self, state: &DaemonState) -> Result<bool> {
        let helper_tag = format!("{HELPER_SESSION}={}", state.status.session_id);
        let launchers: BTreeSet<_> = state
            .apps
            .iter()
            .filter(|app| app.info.running)
            .map(|app| app.info.pid)
            .collect();
        let mut in_use = false;
        let seen = direct_children()?.into_iter().collect();
        for &pid in &seen {
            if launchers.contains(&pid) {
                continue;
            }
            // An unreadable child keeps the workspace alive. Still visit the
            // rest so a long-lived child cannot prevent us from reaping zombies.
            in_use |= self
                .child_is_work(pid, helper_tag.as_bytes())
                .unwrap_or(true);
        }
        // procfs can omit a child when another exits during enumeration. This
        // thread owns the waits. An exit we consumed above already requests a
        // recheck; an exit we missed is still waitable.
        Ok(in_use || (launchers.is_empty() && self.exit_needs_recheck(&seen)?))
    }

    fn exit_needs_recheck(&self, seen: &BTreeSet<u32>) -> Result<bool> {
        let pending = inspect_child(libc::P_ALL, 0)?
            .map(|status| unsafe { status.si_pid() })
            .unwrap_or(0);
        if pending == 0 {
            return Ok(false);
        }
        let pid = u32::try_from(pending)?;
        let known = self.session_processes.get(&pid).copied();
        if !seen.contains(&pid) || known.is_none() || known != super::process_start_ticks(pid) {
            return Ok(true);
        }
        // P_ALL keeps returning this backend-owned zombie until shutdown. It
        // can mask a newly adopted child. Only in this case, verify the census
        // with PID-specific kernel waits; ECHILD excludes unrelated processes.
        // WNOWAIT preserves the backend's exit status.
        for entry in fs::read_dir("/proc")? {
            let name = entry?.file_name();
            let Some(pid) = name.to_str().and_then(|value| value.parse().ok()) else {
                continue;
            };
            if !seen.contains(&pid) && inspect_child(libc::P_PID, pid)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn child_is_work(&self, pid: u32, helper_tag: &[u8]) -> Result<bool> {
        let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
        let stat = fs::read_to_string(proc.join("stat"))?;
        let start =
            process_start_ticks_from_proc_stat(&stat).context("invalid child start time")?;
        if self.session_processes.get(&pid) == Some(&start) {
            return Ok(false);
        }
        if matches!(process_state_from_proc_stat(&stat), Some('Z' | 'X')) {
            // Never wait on the backend or a managed launcher. Recheck after
            // an orphan exits in case its own child was just adopted.
            if unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) } < 0 {
                return Err(io::Error::last_os_error()).context("reap workspace descendant");
            }
            return Ok(true);
        }
        let environment = fs::read(proc.join("environ"))?;
        Ok(!environment
            .split(|byte| *byte == 0)
            .any(|entry| entry == helper_tag))
    }
}
