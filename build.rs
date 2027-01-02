//! Tells the program which commit it was built from (`env!("GIT_COMMIT")`),
//! for the deal recordings: bots change over time.

use std::path::Path;
use std::process::Command;

fn main() {
    // This log gets a line for every commit, pull and checkout.
    for path in ["build.rs", ".git/logs/HEAD"] {
        if Path::new(path).exists() {
            println!("cargo::rerun-if-changed={path}");
        }
    }
    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map_or("unknown".to_string(), |text| text.trim().to_string());
    println!("cargo::rustc-env=GIT_COMMIT={commit}");
}
