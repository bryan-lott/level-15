//! Process-level tests: the real `l15-api` binary must only listen on loopback.
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run(bind: &str) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_l15-api"))
        .env("L15_STORE", "mem")
        .env("L15_BIND", bind)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn rejected(bind: &str) {
    let mut c = run(bind);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = c.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            c.kill().ok();
            panic!("{bind} was accepted (process still serving)");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success(), "{bind} should exit non-zero");
    let mut err = String::new();
    for l in BufReader::new(c.stderr.take().unwrap()).lines() {
        err.push_str(&l.unwrap());
    }
    assert!(err.contains("loopback"), "{bind}: unhelpful error: {err}");
}

#[test]
fn loopback_starts() {
    for bind in ["127.0.0.1:0", "[::1]:0", "localhost:0"] {
        let mut c = run(bind);
        let mut line = String::new();
        BufReader::new(c.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let alive = c.try_wait().unwrap().is_none();
        c.kill().ok();
        c.wait().ok();
        assert!(alive && line.contains("level-15 API on"), "{bind}: {line}");
    }
}

#[test]
fn wildcard_rejected() {
    for b in ["0.0.0.0:0", "[::]:0", "0.0.0.0:7415"] {
        rejected(b);
    }
}

#[test]
fn non_loopback_rejected() {
    for b in [
        "192.168.1.10:0",
        "10.0.0.1:7415",
        "[::ffff:127.0.0.1]:0",
        "[fe80::1]:0",
    ] {
        rejected(b);
    }
}

#[test]
fn hostname_resolving_off_loopback_rejected() {
    // Hostnames are resolved and every address validated.
    rejected("example.invalid:7415");
    rejected("0.0.0.0.nip.invalid:1");
}
