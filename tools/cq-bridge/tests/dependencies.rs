//! What is really built: `cq` has no TLS library, and the TLS library of
//! `cq-bridge` has only the features of `docs/BRIDGE.md`, section 5.7.
//! Another crate of the workspace could turn one on, and the tests of the
//! handshake would not show it. `cargo tree` resolves the features for the
//! system that the test runs on, so CI checks each one.

use std::collections::BTreeMap;
use std::process::Command;

/// Every crate that `cargo tree` lists with `args`, with its features.
fn crates(args: &[&str]) -> BTreeMap<String, Vec<String>> {
    let out = Command::new(env!("CARGO"))
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .args(["tree", "--locked", "--prefix", "none"])
        .args(["--format", "{p}|{f}"])
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{error}");
    let text = String::from_utf8(out.stdout).unwrap();
    let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let (package, features) = line.split_once('|').unwrap();
        let name = package.split(' ').next().unwrap();
        // A crate that was listed before ends with " (*)".
        let features = features.trim_end_matches(" (*)").split(',');
        let entry = all.entry(name.to_owned()).or_default();
        entry.extend(features.filter(|f| !f.is_empty()).map(str::to_owned));
        entry.sort();
        entry.dedup();
    }
    all
}

/// A crate for TLS, for its cryptography or for a network protocol.
/// `mio` is not one: `notify`, which watches the queue, uses it on macOS.
fn is_network(name: &str) -> bool {
    [
        "tls", "webpki", "aws-lc", "openssl", "schannel", "quic", "quinn", "x509",
    ]
    .iter()
    .any(|part| name.contains(part))
        || [
            "ring",
            "rcgen",
            "security-framework",
            "security-framework-sys",
            "tokio",
            "async-std",
            "smol",
            "hyper",
            "reqwest",
            "ureq",
            "curl",
            "h2",
            "socket2",
        ]
        .contains(&name)
}

#[test]
fn cq_and_the_default_build_have_no_tls_or_network_library() {
    for args in [&["-p", "cq"][..], &["-p", "cq", "--all-features"], &[]] {
        let all = crates(args);
        assert!(all.contains_key("cq") && all.contains_key("notify"));
        let network: Vec<&String> = all.keys().filter(|n| is_network(n)).collect();
        assert!(network.is_empty(), "{args:?}: {network:?}");
    }
    // The list finds them where they are.
    let all = crates(&["-p", "cq-bridge"]);
    for name in ["rustls", "aws-lc-rs", "rcgen"] {
        assert!(all.contains_key(name) && is_network(name), "{name}");
    }
}

/// `cq-bridge` has no network code before slice 9. When it gets it, this
/// test goes, and the libraries move to `[dependencies]`.
#[test]
fn the_program_itself_has_no_tls_library_yet() {
    let all = crates(&["-p", "cq-bridge", "--edges", "normal,build"]);
    let network: Vec<&String> = all.keys().filter(|n| is_network(n)).collect();
    assert!(network.is_empty(), "{network:?}");
}

#[test]
fn the_tls_library_has_only_the_agreed_features() {
    for args in [&["-p", "cq-bridge"][..], &["--workspace"]] {
        let all = crates(args);
        // `aws-lc-rs` is another name of the feature `aws_lc_rs`.
        assert_eq!(all["rustls"], ["aws-lc-rs", "aws_lc_rs", "std"]);
        // `crypto` is a part of `aws_lc_rs`.
        assert_eq!(all["rcgen"], ["aws_lc_rs", "crypto"]);
        assert!(!all.contains_key("ring"));
        assert!(!all["aws-lc-rs"].iter().any(|f| f.contains("fips")));
        for compression in ["brotli", "zlib-rs"] {
            assert!(!all.contains_key(compression), "{compression}");
        }
    }
}
