//! Embed build provenance (git revision, dirty flag, build time) into the
//! binary so agents and operators can align the running CLI with a source
//! tree before reproducing behaviour.

use std::{
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/heads");
    println!("cargo:rerun-if-changed=.git/index");

    let sha = git_output(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=MEMROUTE_GIT_SHA={sha}");

    let dirty = git_output(&["status", "--porcelain"]).is_some_and(|status| !status.is_empty());
    println!(
        "cargo:rustc-env=MEMROUTE_GIT_DIRTY={}",
        if dirty { "1" } else { "0" }
    );
    println!(
        "cargo:rustc-env=MEMROUTE_VERSION_SUFFIX={}",
        if dirty { "-dirty" } else { "" }
    );

    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    println!("cargo:rustc-env=MEMROUTE_BUILD_EPOCH={epoch}");
}
