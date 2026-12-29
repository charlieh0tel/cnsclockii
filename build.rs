//! Stamps the build with the commit it came from, for `--version` and
//! the Debian package's version.
//!
//! A build standing exactly on its release tag `vx.y.z`, from a clean
//! tree, is `x.y.z`.  Any other is a snapshot,
//! `x.y.z-0~git<commits>.g<commit>[+dirty]`: the `~` sorts it below the
//! release's `x.y.z-1`, so a local build never outranks the release apt
//! offers.  Where git cannot answer, as in a source tarball, it is the
//! crate's version alone.

use std::env;
use std::process::Command;

/// The variable `--version` reads.
const VERSION_VARIABLE: &str = "CNSCLOCKII_VERSION";
/// What a release tag puts before the version.
const TAG_PREFIX: char = 'v';
const DIRTY: &str = "+dirty";

/// What `git args` prints, trimmed; `None` if it fails or prints nothing.
fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn main() {
    let package = env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    // Rerun when the commit checked out changes.  In a worktree `.git`
    // is a file, so the paths are git's own.
    for path in ["HEAD", "refs/heads"] {
        if let Some(found) = git(&["rev-parse", "--path-format=absolute", "--git-path", path]) {
            println!("cargo::rerun-if-changed={found}");
        }
    }
    let dirty = if git(&["status", "--porcelain"]).is_some() { DIRTY } else { "" };
    let tagged = git(&["describe", "--exact-match", "--tags", "HEAD"])
        .filter(|tag| tag.trim_start_matches(TAG_PREFIX) == package && dirty.is_empty());
    let version =
        match (tagged, git(&["rev-list", "--count", "HEAD"]), git(&["rev-parse", "--short", "HEAD"])) {
            (Some(_), _, _) | (None, None, _) | (None, _, None) => package,
            (None, Some(count), Some(commit)) => format!("{package}-0~git{count}.g{commit}{dirty}"),
        };
    println!("cargo::rustc-env={VERSION_VARIABLE}={version}");
}
