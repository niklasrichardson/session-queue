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

/// Every crate that a build of `cq` uses, on any system and with every
/// feature. `cq` has no network code and no TLS library (section 1), so
/// look at what a new crate does before you add it here.
const CQ: &[&str] = &[
    "anstream",
    "anstyle",
    "anstyle-parse",
    "anstyle-query",
    "anstyle-wincon",
    "bitflags",
    "block-buffer",
    "cc",
    "cfg-if",
    "clap",
    "clap_builder",
    "clap_derive",
    "clap_lex",
    "colorchoice",
    "cpufeatures",
    "cq",
    "crypto-common",
    "digest",
    "fallible-iterator",
    "fallible-streaming-iterator",
    "find-msvc-tools",
    "fsevent-sys",
    "generic-array",
    "getrandom",
    "heck",
    "inotify",
    "inotify-sys",
    "is_terminal_polyfill",
    "itoa",
    "jiff",
    "jiff-core",
    "jiff-static",
    "jiff-tzdb",
    "jiff-tzdb-platform",
    "kqueue",
    "kqueue-sys",
    "libc",
    "libsqlite3-sys",
    "log",
    "memchr",
    "mio",
    "notify",
    "notify-types",
    "once_cell_polyfill",
    "pkg-config",
    "portable-atomic",
    "portable-atomic-util",
    "proc-macro2",
    "quote",
    "r-efi",
    "rusqlite",
    "same-file",
    "serde",
    "serde_core",
    "serde_derive",
    "serde_json",
    "serde_spanned",
    "sha2",
    "shlex",
    "smallvec",
    "strsim",
    "syn",
    "toml",
    "toml_datetime",
    "toml_parser",
    "typenum",
    "unicode-ident",
    "utf8parse",
    "vcpkg",
    "version_check",
    "walkdir",
    "wasi",
    "winapi-util",
    "windows-link",
    "windows-sys",
    "windows-targets",
    "windows_aarch64_gnullvm",
    "windows_aarch64_msvc",
    "windows_i686_gnu",
    "windows_i686_gnullvm",
    "windows_i686_msvc",
    "windows_x86_64_gnu",
    "windows_x86_64_gnullvm",
    "windows_x86_64_msvc",
    "winnow",
    "zmij",
];

/// The crates that `args` lists, without those of `CQ`.
fn others(args: &[&str]) -> Vec<String> {
    let all = crates(&[args, &["--target", "all", "--edges", "normal,build"]].concat());
    let new = all.into_keys().filter(|n| !CQ.contains(&n.as_str()));
    new.collect()
}

#[test]
fn cq_has_only_the_crates_of_this_list() {
    let nothing: [&str; 0] = [];
    assert_eq!(others(&["-p", "cq", "--all-features"]), nothing);
    // The list has nothing that is gone.
    let all = crates(&["-p", "cq", "--all-features", "--target", "all"]);
    for name in CQ {
        assert!(all.contains_key(*name), "{name}");
    }
}

/// A plain `cargo build` or `cargo test` makes cq-top too, and tests.
#[test]
fn the_default_build_has_no_tls_library() {
    let all = crates(&["--target", "all"]);
    assert!(all.contains_key("cq-top"));
    for name in [
        "rustls",
        "rcgen",
        "aws-lc-rs",
        "aws-lc-sys",
        "ring",
        "socket2",
    ] {
        assert!(!all.contains_key(name), "{name}");
    }
}

/// What `cq-bridge` has more than `cq`: `rcgen`, which makes the
/// certificates, `rustls`, `socket2`, which opens the sockets, `toml_edit`,
/// which changes `bridge.toml`, and what these need.
const BRIDGE: &[&str] = &[
    "aws-lc-rs",
    "aws-lc-sys",
    "cmake",
    "cq-bridge",
    "deranged",
    "dunce",
    "equivalent",
    "hashbrown",
    "indexmap",
    "jobserver",
    "num-conv",
    "once_cell",
    "powerfmt",
    "rcgen",
    "rustls",
    "rustls-pki-types",
    "rustls-webpki",
    "socket2",
    "subtle",
    "time",
    "time-core",
    "toml_edit",
    "toml_writer",
    "untrusted",
    "yasna",
    "zeroize",
];

#[test]
fn the_program_itself_has_only_the_crates_of_this_list() {
    assert_eq!(others(&["-p", "cq-bridge"]), BRIDGE);
}

/// A build on Windows needs no NASM (section 5.7). `rustls` turns that on.
#[test]
fn the_program_itself_has_the_prebuilt_objects() {
    let all = crates(&["-p", "cq-bridge", "--edges", "normal,build"]);
    assert!(all["aws-lc-rs"].contains(&"prebuilt-nasm".to_owned()));
    assert_eq!(all["rcgen"], ["aws_lc_rs", "crypto"]);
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
