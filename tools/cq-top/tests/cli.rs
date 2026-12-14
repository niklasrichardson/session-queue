//! cq-top's command line, run as a program.

use std::process::Command;

fn cq_top(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cq-top"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn version_prints_the_version_and_exits_0() {
    let want = format!("cq-top {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let out = cq_top(&[flag]);
        assert!(out.status.success(), "{flag}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
            want,
            "{flag}"
        );
        assert!(out.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn help_names_the_version_flag() {
    let out = cq_top(&["--help"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--version"));
}
