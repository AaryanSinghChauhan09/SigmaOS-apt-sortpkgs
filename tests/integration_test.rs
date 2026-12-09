//! Integration tests for SigmaOS-apt-sortpkgs (AAA + FIRST).

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "sigmaos_apt_sortpkgs_{}_{}_{}",
            prefix,
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path.join(name);
        fs::write(&p, bytes).expect("write temp file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_bin(args: &[&str], env_overrides: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_apt-sortpkgs"));
    cmd.args(args);
    cmd.env_remove("APT_CONFIG");
    for (k, v) in env_overrides {
        cmd.env(k, v);
    }
    cmd.output().expect("execute apt-sortpkgs")
}

#[test]
fn sorts_binary_packages_and_reorders_fields() {
    // Arrange
    let dir = TempDir::new("binary");
    let file = dir.write(
        "Packages",
        b"Version: 1.0\nPackage: zebra\nArchitecture: amd64\nDescription: last\n\n\
          Architecture: all\nPackage: Alpha\nVersion: 2.0\nCustom-Field: hi\n\n\
          Package: alpha\nVersion: 1.0\nArchitecture: amd64\n",
    );

    // Act
    let out = run_bin(&[file.to_str().unwrap()], &[]);

    // Assert
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        stdout,
        "Package: alpha\nArchitecture: amd64\nVersion: 1.0\n\n\
         Package: Alpha\nArchitecture: all\nVersion: 2.0\nCustom-Field: hi\n\n\
         Package: zebra\nArchitecture: amd64\nVersion: 1.0\nDescription: last\n\n"
    );
}

#[test]
fn sorts_source_packages_with_s_flag_and_negation() {
    // Arrange
    let dir = TempDir::new("source");
    let file = dir.write(
        "Sources",
        b"Version: 1.2\nPackage: foo\nFormat: 3.0\nBinary: foo-bin\n\n\
          Package: bar\nVersion: 0.9\nArchitecture: any\n",
    );

    // Act
    let out_src = run_bin(&["-s", file.to_str().unwrap()], &[]);
    let out_neg = run_bin(&["-s", "--no-s", file.to_str().unwrap()], &[]);

    // Assert
    assert!(out_src.status.success());
    assert_eq!(
        String::from_utf8(out_src.stdout).unwrap(),
        "Package: bar\nArchitecture: any\nVersion: 0.9\n\n\
         Package: foo\nFormat: 3.0\nBinary: foo-bin\nVersion: 1.2\n\n"
    );
    assert!(out_neg.status.success());
    assert_eq!(
        String::from_utf8(out_neg.stdout).unwrap(),
        "Package: bar\nArchitecture: any\nVersion: 0.9\n\n\
         Package: foo\nVersion: 1.2\nFormat: 3.0\nBinary: foo-bin\n\n"
    );
}

#[test]
fn duplicate_tags_last_wins_and_empty_or_spaced_values() {
    // Arrange
    let dir = TempDir::new("dup");
    let file = dir.write(
        "Packages",
        b"Package: first\nPackage: second\nVersion: 1.0\nVersion: 2.0\nEmpty-Val:\nSpaced:   indented\n",
    );

    // Act
    let out = run_bin(&[file.to_str().unwrap()], &[]);

    // Assert
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "Package: second\nVersion: 2.0\nEmpty-Val:\nSpaced:   indented\n\n"
    );
}

#[test]
fn config_file_blocks_include_and_clear() {
    // Arrange
    let dir = TempDir::new("conf");
    let inc = dir.write("inc.conf", b"APT::SortPkgs::Source \"yes\";\n");
    let main_conf = dir.write(
        "main.conf",
        format!("#include \"{}\";\n", inc.to_str().unwrap()).as_bytes(),
    );
    let clear_conf = dir.write(
        "clear.conf",
        b"APT { SortPkgs { Source \"true\"; }; };\n#clear APT::SortPkgs::Source;\n",
    );
    let src = dir.write("Sources", b"Version: 1.0\nPackage: z\nFormat: 3.0\n");

    // Act
    let out_inc = run_bin(
        &["-c", main_conf.to_str().unwrap(), src.to_str().unwrap()],
        &[],
    );
    let out_clr = run_bin(
        &["-c", clear_conf.to_str().unwrap(), src.to_str().unwrap()],
        &[],
    );

    // Assert
    assert!(out_inc.status.success());
    assert_eq!(
        String::from_utf8(out_inc.stdout).unwrap(),
        "Package: z\nFormat: 3.0\nVersion: 1.0\n\n"
    );
    assert!(out_clr.status.success());
    assert_eq!(
        String::from_utf8(out_clr.stdout).unwrap(),
        "Package: z\nVersion: 1.0\nFormat: 3.0\n\n"
    );
}

#[test]
fn help_version_and_no_args_exit_codes() {
    // Arrange / Act
    let out_h = run_bin(&["-h"], &[]);
    let out_v = run_bin(&["-v"], &[]);
    let out_none = run_bin(&[], &[]);

    // Assert
    assert_eq!(out_h.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out_h.stdout).contains("Usage: apt-sortpkgs"));
    assert_eq!(out_v.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out_v.stdout),
        "apt 2.8.4 (amd64)\n"
    );
    assert_eq!(out_none.status.code(), Some(1));
}

#[test]
fn failure_paths_return_100_and_abort_subsequent_files() {
    // Arrange
    let dir = TempDir::new("fail");
    let missing_pkg = dir.write("bad.pkgs", b"Version: 1.0\nArchitecture: all\n");
    let valid_pkg = dir.write("good.pkgs", b"Package: ok\nVersion: 1.0\n");
    let nope = dir.path.join("nonexistent.pkgs");

    // Act
    let out_missing_pkg = run_bin(
        &[missing_pkg.to_str().unwrap(), valid_pkg.to_str().unwrap()],
        &[],
    );
    let out_nope = run_bin(&[nope.to_str().unwrap()], &[]);
    let out_bad_o = run_bin(&["-o", "badsyntax", valid_pkg.to_str().unwrap()], &[]);
    let out_bad_q = run_bin(&["-q=abc", valid_pkg.to_str().unwrap()], &[]);
    let out_bad_flag = run_bin(&["--no-such-flag"], &[]);

    // Assert
    assert_eq!(out_missing_pkg.status.code(), Some(100));
    assert!(out_missing_pkg.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out_missing_pkg.stderr).contains("Unknown package record!"));

    assert_eq!(out_nope.status.code(), Some(100));
    assert!(String::from_utf8_lossy(&out_nope.stderr).contains("Could not open file"));

    assert_eq!(out_bad_o.status.code(), Some(100));
    assert!(String::from_utf8_lossy(&out_bad_o.stderr).contains("Option badsyntax:"));

    assert_eq!(out_bad_q.status.code(), Some(100));
    assert_eq!(out_bad_flag.status.code(), Some(100));
}
