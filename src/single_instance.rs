use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::{PCWSTR, Result};

/// A session-local kernel handle keeps the UI exclusive across concurrent launches.
/// Windows releases it even if the process crashes, so there is no stale lock file.
pub struct InstanceGuard(HANDLE);

impl InstanceGuard {
    pub fn acquire() -> Result<Option<Self>> {
        Self::acquire_named(r"Local\Qu4nh.DynamicTaskbar.SingleInstance")
    }

    fn acquire_named(name: &str) -> Result<Option<Self>> {
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // No ownership or waiting is needed: the object's existence is the lock.
        // Read last-error immediately after CreateMutexW, before another OS call.
        let (handle, already_exists) = unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr()))?;
            (handle, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        let guard = Self(handle);
        if already_exists {
            Ok(None)
        } else {
            Ok(Some(guard))
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    static NEXT_NAME: AtomicUsize = AtomicUsize::new(0);

    fn unique_name() -> String {
        format!(
            r"Local\DynamicTaskbar.InstanceTest.{}.{}",
            std::process::id(),
            NEXT_NAME.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn duplicate_is_rejected_and_normal_shutdown_releases_lock() {
        let name = unique_name();
        let first = InstanceGuard::acquire_named(&name).unwrap().unwrap();
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_none());
        drop(first);
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_some());
    }

    #[test]
    fn simultaneous_launches_have_exactly_one_winner() {
        const CONTENDERS: usize = 12;
        let name = unique_name();
        let start = Arc::new(Barrier::new(CONTENDERS));
        let finish = Arc::new(Barrier::new(CONTENDERS));
        let winners = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..CONTENDERS)
            .map(|_| {
                let name = name.clone();
                let start = Arc::clone(&start);
                let finish = Arc::clone(&finish);
                let winners = Arc::clone(&winners);
                std::thread::spawn(move || {
                    start.wait();
                    let guard = InstanceGuard::acquire_named(&name).unwrap();
                    if guard.is_some() {
                        winners.fetch_add(1, Ordering::Relaxed);
                    }
                    finish.wait();
                    drop(guard);
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::Relaxed), 1);
    }

    struct TestChild {
        process: Child,
        ready: PathBuf,
    }

    impl Drop for TestChild {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
            let _ = std::fs::remove_file(&self.ready);
        }
    }

    #[test]
    fn another_process_is_rejected_and_crash_releases_lock() {
        let name = unique_name();
        let ready = std::env::temp_dir().join(format!(
            "dynamic-taskbar-instance-test-{}-{}.ready",
            std::process::id(),
            NEXT_NAME.fetch_add(1, Ordering::Relaxed)
        ));
        let process = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "single_instance::tests::child_process_holds_lock",
                "--ignored",
                "--nocapture",
            ])
            .env("DYNAMIC_TASKBAR_TEST_MUTEX", &name)
            .env("DYNAMIC_TASKBAR_TEST_READY", &ready)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut child = TestChild { process, ready };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !child.ready.exists() {
            assert!(
                child.process.try_wait().unwrap().is_none(),
                "child exited before acquiring its lock"
            );
            assert!(
                Instant::now() < deadline,
                "child did not acquire its lock in time"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_none());
        child.process.kill().unwrap();
        child.process.wait().unwrap();
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_some());
    }

    #[test]
    #[ignore = "subprocess helper invoked by the cross-process test"]
    fn child_process_holds_lock() {
        let name = std::env::var("DYNAMIC_TASKBAR_TEST_MUTEX").unwrap();
        let ready = std::env::var_os("DYNAMIC_TASKBAR_TEST_READY").unwrap();
        let _guard = InstanceGuard::acquire_named(&name).unwrap().unwrap();
        std::fs::write(ready, b"ready").unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }
}
