//! The owner store is private by construction, not by the caller's umask.
//!
//! `owner.argon2` is created `0600` and the owner home `0700` even when the process runs under a
//! permissive `umask 0022`. This lives in its own integration-test binary: `umask` is process-wide,
//! so the test must not race the rest of the unit-test suite.

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use harness2::owner;

    unsafe extern "C" {
        fn umask(mask: u32) -> u32;
    }

    /// Restores the previous umask even when an assertion unwinds.
    struct Umask(u32);

    impl Drop for Umask {
        fn drop(&mut self) {
            unsafe { umask(self.0) };
        }
    }

    fn set_umask(mask: u32) -> Umask {
        Umask(unsafe { umask(mask) })
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "harness2-owner-umask-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                        .expect("mode");
                    return Scratch(path);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("scratch {}: {err}", path.display()),
            }
        }
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn the_owner_store_is_private_under_a_permissive_umask() {
        let root = scratch("store");
        let project = root.0.join("project");
        let home = root.0.join("home");
        std::fs::create_dir(&project).expect("project");

        let _umask = set_umask(0o022);
        owner::init_at(&home, &project, "correct horse battery staple", false).expect("init");

        assert_eq!(mode(&home), 0o700, "owner home");
        assert_eq!(
            mode(&home.join(owner::PASSWORD_FILE)),
            0o600,
            "owner.argon2"
        );
        assert_eq!(mode(&home.join(owner::AUDIT_FILE)), 0o600, "audit.jsonl");
        for entry in std::fs::read_dir(&home).expect("read_dir") {
            let name = entry.expect("entry").file_name();
            assert!(
                !name.to_string_lossy().starts_with(".tmp-"),
                "temporary file left behind: {name:?}"
            );
        }
    }
}
