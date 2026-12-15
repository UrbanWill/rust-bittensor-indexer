//! Sets `BT_GIT_COMMIT` to the commit the binary is built from.
//!
//! The builder's own `BT_GIT_COMMIT` wins, for a build with no git checkout such as the image.
//! Without it the commit comes from git, and outside git it is `unknown`.

use std::env;
use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_owned())
}

fn main() {
    // A new commit moves the branch's ref, or `HEAD` itself when no branch is checked out.
    let mut watched = vec!["HEAD".to_owned(), "packed-refs".to_owned()];
    watched.extend(git(&["symbolic-ref", "-q", "HEAD"]));
    for name in &watched {
        // Cargo runs the script again on every build while a watched path does not exist.
        if let Some(path) = git(&["rev-parse", "--git-path", name])
            && Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    println!("cargo:rerun-if-env-changed=BT_GIT_COMMIT");
    let commit = env::var("BT_GIT_COMMIT")
        .ok()
        .filter(|commit| !commit.is_empty())
        .or_else(|| git(&["rev-parse", "--short=12", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=BT_GIT_COMMIT={commit}");
}
