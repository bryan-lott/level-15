//! `scripts/dev-db.sh` writes L15_DEV_PORT into a file it then sources, so it must refuse
//! anything that isn't a port number before writing or running anything.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// Run a copy of the script in a scratch tree, with a fake `docker` that records calls.
fn run(port: &str) -> (Output, Scratch) {
    let root = std::env::temp_dir().join(format!("l15-devdb-{}", uuid::Uuid::new_v4()));
    let dir = Scratch(root.clone());
    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev-db.sh");
    fs::copy(src, root.join("scripts/dev-db.sh")).unwrap();
    let docker = root.join("bin/docker");
    fs::write(
        &docker,
        "#!/bin/sh\ntouch \"$(dirname \"$0\")/../docker-called\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new("bash")
        .arg(root.join("scripts/dev-db.sh"))
        .env("PATH", path)
        .env("L15_DEV_PORT", port)
        .output()
        .unwrap();
    (out, dir)
}

#[test]
fn non_numeric_port_is_refused_before_anything_runs() {
    for bad in [
        "8000; touch pwned",
        "$(touch pwned)",
        "`touch pwned`",
        "80 00",
        "abc",
        "0",
        "65536",
        "-1",
        "99999999999999999999",
    ] {
        let (out, dir) = run(bad);
        let root = &dir.0;
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{bad:?} accepted");
        assert!(
            err.contains("L15_DEV_PORT"),
            "{bad:?}: unhelpful error: {err}"
        );
        assert!(!root.join("pwned").exists(), "{bad:?} executed");
        assert!(!root.join(".env.dev").exists(), "{bad:?} wrote .env.dev");
        assert!(
            !root.join("docker-called").exists(),
            "{bad:?} reached docker"
        );
    }
}

#[test]
fn valid_port_is_written_and_reaches_docker() {
    for good in ["8000", "1", "65535"] {
        let (_, dir) = run(good);
        let env = fs::read_to_string(dir.0.join(".env.dev")).unwrap();
        assert!(env.contains(&format!("L15_DEV_PORT={good}\n")), "{env}");
        assert!(dir.0.join("docker-called").exists());
    }
}
