//! When a program crashes, Linux can write its whole memory to a file, or hand it to a service that
//! keeps it for a while. This one has keys and open messages in its memory.

/// A limit of one byte stops both: a file needs more than that, and to a service the kernel hands
/// nothing when the limit is exactly one (`do_coredump`). The page's own processes inherit it.
pub fn stays_here() {
    let one = libc::rlimit {
        rlim_cur: 1,
        rlim_max: 1,
    };
    // Safety: the call only reads the two numbers.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &one) } != 0 {
        tracing::warn!("A crash could leave a copy of this app's memory");
    }
}

#[cfg(test)]
mod tests {
    use std::{os::unix::process::ExitStatusExt, process::Command};

    /// Runs itself again, and that one crashes.
    #[test]
    fn a_crash_leaves_no_copy_of_the_memory() {
        if let Ok(limited) = std::env::var("NACRE_TEST_CRASH") {
            if limited == "yes" {
                super::stays_here();
            }
            std::process::abort();
        }
        let dir = std::env::temp_dir().join(format!("nacre-crash-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let crash = |limited: &str| {
            Command::new("sh")
                .args([
                    "-c",
                    "ulimit -c unlimited; exec \"$0\" --exact memory::tests::a_crash_leaves_no_copy_of_the_memory",
                ])
                .arg(std::env::current_exe().unwrap())
                .env("NACRE_TEST_CRASH", limited)
                .current_dir(&dir)
                .output()
                .unwrap()
                .status
        };
        // Whether there is a copy without it depends on the machine.
        eprintln!("without: {:?}", crash("no"));
        for file in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(file.unwrap().path()).unwrap();
        }
        let status = crash("yes");
        let left = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGABRT));
        assert!(!status.core_dumped(), "{status:?}");
        assert_eq!(left, 0);
    }
}
