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

fn child_exit_pending() -> io::Result<bool> {
    // WNOWAIT observes exits without consuming a Child handle owned by the backend.
    let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT | libc::__WNOTHREAD;
    if unsafe { libc::waitid(libc::P_ALL, 0, &mut status, options) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ECHILD) {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(unsafe { status.si_pid() } != 0)
}

impl WorkspaceChildren {
    pub(super) fn track() -> Result<Self> {
        // Session startup is complete. These Child handles belong to the
        // backend, which waits for them itself during shutdown.
        let mut session_processes = BTreeMap::new();
        for pid in direct_children()? {
            if let Some(start) = super::process_start_ticks(pid) {
                session_processes.insert(pid, start);
            } else {
                anyhow::bail!("could not identify session process {pid}");
            }
        }
        anyhow::ensure!(
            !child_exit_pending()?,
            "a session child exited during startup"
        );
        // The daemon now adopts orphans from its own descendant tree. Linux
        // reparents them before reporting their parent's exit to waitpid.
        if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error()).context("track orphaned workspace jobs");
        }
        Ok(Self { session_processes })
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
        for pid in direct_children()? {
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
        Ok(in_use || child_exit_pending()?)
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
