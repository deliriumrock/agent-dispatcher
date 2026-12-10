//! A fake `/proc` for tests: processes with a parent, a name, a start time, a command
//! line, a directory and an environment.

use std::fs;
use std::path::{Path, PathBuf};

/// A directory in the system temporary directory, laid out like `/proc`. Removed in `Drop`.
pub struct FakeProc {
    /// The root: what `/proc` is in a real system.
    pub root: PathBuf,
}

impl FakeProc {
    /// An empty `/proc`; the system boot time in `/proc/stat` is 1 000 000 seconds.
    pub fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("disp-proc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        assert!(fs::create_dir_all(&root).is_ok());
        assert!(fs::write(root.join("stat"), "cpu 1 2 3\nbtime 1000000\n").is_ok());
        FakeProc { root }
    }

    /// A process started at system boot.
    pub fn add(&self, pid: u32, parent: u32, args: &[&str], cwd: &str, env: &[&str]) {
        self.add_at(pid, parent, args, cwd, env, 0);
    }

    /// A process started `start` ticks after boot. The process name is the file name of
    /// the program cut to 15 bytes, as the kernel does.
    pub fn add_at(
        &self,
        pid: u32,
        parent: u32,
        args: &[&str],
        cwd: &str,
        env: &[&str],
        start: u64,
    ) {
        let dir = self.root.join(pid.to_string());
        assert!(fs::create_dir_all(&dir).is_ok());
        let program = args.first().copied().unwrap_or_default();
        let comm: String = Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .chars()
            .take(15)
            .collect();
        // Fields after the name: state, parent, 17 more fields and the start time (field 22).
        let middle = ["0"; 17].join(" ");
        let stat = format!("{pid} ({comm}) S {parent} {middle} {start} 0 0\n");
        assert!(fs::write(dir.join("stat"), stat).is_ok());
        assert!(fs::write(dir.join("cmdline"), args.join("\0") + "\0").is_ok());
        assert!(fs::write(dir.join("environ"), env.join("\0") + "\0").is_ok());
        assert!(std::os::unix::fs::symlink(cwd, dir.join("cwd")).is_ok());
    }

    /// Puts process `pid` into a container: its own file system namespace `mnt`
    /// (`mnt:[…]`), cgroup `cgroup`, number `ns_pid` inside the container and the root of
    /// its file system `fs_root`.
    pub fn contain(&self, pid: u32, mnt: &str, cgroup: &str, ns_pid: u32, fs_root: &Path) {
        let dir = self.root.join(pid.to_string());
        assert!(fs::create_dir_all(dir.join("ns")).is_ok());
        assert!(std::os::unix::fs::symlink(mnt, dir.join("ns/mnt")).is_ok());
        assert!(fs::write(dir.join("cgroup"), format!("0::{cgroup}\n")).is_ok());
        assert!(fs::write(dir.join("status"), format!("Name:\tx\nNSpid:\t{pid}\t{ns_pid}\n")).is_ok());
        assert!(std::os::unix::fs::symlink(fs_root, dir.join("root")).is_ok());
    }
}

impl Drop for FakeProc {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
