use crate::input_guard::store::GuardRecord;

/// A process is the recorded owner only while both its pid and OS start token
/// match. This makes pid reuse indistinguishable from process exit.
pub(crate) fn owner_alive(record: &GuardRecord) -> bool {
    crate::platform::process_matches_start_token(record.owner_pid, record.owner_start_time)
}

pub(crate) fn owner_start_time(owner_pid: u32) -> Option<u64> {
    crate::platform::process_start_token(owner_pid)
}

pub(crate) fn pid_in_pane(shell_pid: u32, owner_pid: u32, start_time: u64) -> bool {
    crate::platform::live_pane_process_group(shell_pid, owner_pid, start_time).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_reuse_is_death_when_start_token_changes() {
        let pid = std::process::id();
        let Some(token) = owner_start_time(pid) else {
            return;
        };
        let record = GuardRecord {
            owner_pid: pid,
            owner_start_time: token.wrapping_add(1),
            ..GuardRecord::default()
        };
        assert!(!owner_alive(&record));
    }

    #[cfg(unix)]
    #[test]
    fn zombie_owner_is_dead_even_before_reaping() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let token = owner_start_time(pid).unwrap();
        child.kill().unwrap();
        let record = GuardRecord {
            owner_pid: pid,
            owner_start_time: token,
            ..GuardRecord::default()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while owner_alive(&record) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!owner_alive(&record));
        child.wait().unwrap();
    }

    #[test]
    fn current_process_matches_its_os_token() {
        let pid = std::process::id();
        let Some(token) = owner_start_time(pid) else {
            return;
        };
        let record = GuardRecord {
            owner_pid: pid,
            owner_start_time: token,
            ..GuardRecord::default()
        };
        assert!(owner_alive(&record));
    }
}
