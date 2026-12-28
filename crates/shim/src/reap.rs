/*
   Copyright The containerd Authors.

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
*/

use crate::error::Result;

#[cfg(target_os = "linux")]
/// Set current process as subreaper for child processes.
///
/// A subreaper fulfills the role of `init` for its descendant processes.  When a process becomes
/// orphaned (i.e., its immediate parent terminates), then that process will be reparented to the
/// nearest still living ancestor subreaper. Subsequently, calls to `getppid()` in the orphaned
/// process will now return the PID of the subreaper process, and when the orphan terminates,
/// it is the subreaper process that will receive a SIGCHLD signal and will be able to `wait()`
/// on the process to discover its termination status.
pub fn set_subreaper() -> Result<()> {
    use crate::error::Error;
    let ret = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    if ret < 0 {
        return Err(other!(
            "linux prctl returned: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn set_subreaper() -> Result<()> {
    Ok(())
}

/// Reaps a child that has terminated, if there is one, and returns its pid and
/// exit code: 128 plus the signal if one terminated it.
///
/// Not nix's `waitpid`, which reaps a child that a real-time signal terminated
/// but then returns an error without its pid, as `Signal` has no such signals.
#[cfg(unix)]
pub(crate) fn reap_child() -> nix::Result<Option<(i32, i32)>> {
    use nix::errno::Errno;

    let mut status = 0;
    loop {
        match Errno::result(unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) }) {
            Ok(0) | Err(Errno::ECHILD) => return Ok(None),
            Ok(pid) if libc::WIFEXITED(status) => {
                return Ok(Some((pid, libc::WEXITSTATUS(status))));
            }
            Ok(pid) if libc::WIFSIGNALED(status) => {
                let signal = libc::WTERMSIG(status);
                log::debug!("child {} terminated by signal {}", pid, signal);
                return Ok(Some((pid, 128 + signal)));
            }
            // It only stopped, which is reported for a child that has called
            // ptrace(PTRACE_TRACEME).
            Ok(_) => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// Shell scripts, and the exit code the shim must report for each.
    #[cfg(unix)]
    pub(crate) const EXITS: &[(&str, i32)] = &[
        ("exit 3", 3),
        ("kill -9 $$", 128 + 9),
        // Real-time signals.
        #[cfg(target_os = "linux")]
        ("kill -34 $$", 128 + 34),
        #[cfg(target_os = "linux")]
        ("kill -64 $$", 128 + 64),
    ];

    /// Tests that reap must not take the children of others. Runs the calling
    /// test again in a process of its own, where this returns true.
    #[cfg(unix)]
    pub(crate) fn in_own_process() -> bool {
        const CHILD: &str = "SHIM_TEST_OWN_PROCESS";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        false
    }

    /// A child that is traced and stops is not taken for one that exited.
    #[cfg(target_os = "linux")]
    #[test]
    #[allow(clippy::zombie_processes)] // reap_child reaps them.
    fn reap_traced_child() {
        use std::{os::unix::process::CommandExt, process::Command, time::Duration};

        if !in_own_process() {
            return;
        }
        let wait_for_state = |pid: u32, state: char| {
            for _ in 0..500 {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
                if stat.rsplit(") ").next().unwrap().starts_with(state) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("process {pid} never got into state {state}");
        };
        let reap_all = || {
            let next = || super::reap_child().unwrap();
            // Far more than there are.
            std::iter::from_fn(next).take(9).collect::<Vec<_>>()
        };

        let mut traced = Command::new("sleep");
        traced.arg("30");
        unsafe {
            traced.pre_exec(|| match libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            });
        }
        // It stops as soon as it executes sleep.
        let traced = traced.spawn().unwrap().id();
        wait_for_state(traced, 't');
        let exited = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        wait_for_state(exited.id(), 'Z');
        assert_eq!(reap_all(), [(exited.id() as i32, 3)]);

        assert_eq!(unsafe { libc::kill(traced as i32, libc::SIGKILL) }, 0);
        wait_for_state(traced, 'Z');
        assert_eq!(reap_all(), [(traced as i32, 128 + 9)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_set_subreaper() {
        super::set_subreaper().unwrap();
        let mut val: libc::c_int = 0;
        let ret = unsafe {
            libc::prctl(
                libc::PR_GET_CHILD_SUBREAPER,
                &mut val as *mut libc::c_int as libc::c_ulong,
                0,
                0,
                0,
            )
        };
        assert!(ret >= 0);
        assert!(val != 0);
    }
}
