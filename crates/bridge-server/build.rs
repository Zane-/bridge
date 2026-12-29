//! Chooses the web app that `src/assets.rs` embeds, and rebuilds the crate when it changes.
//!
//! `app/dist` is build output and not in git. `scripts/web_bundle.py` downloads or builds it.
//! Debug builds and tests work without it by embedding `web-placeholder`. A release build stops,
//! so that nobody installs a hub without its web app.

use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fs};

fn main() -> ExitCode {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let dist = root.join("../../app/dist");
    let placeholder = root.join("web-placeholder");

    // Cargo rebuilds every time when a watched path is missing, so make sure there is a folder.
    // Failing is harmless: it only costs that extra rebuild.
    let _ = fs::create_dir_all(&dist);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed={}", placeholder.display());

    let web = if dist.join("index.html").is_file() {
        dist
    } else if env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        eprintln!(
            "\nThe web app is missing, so this hub would have no pages.\n\
             From the Bridge source folder, run:\n\n    python3 scripts/web_bundle.py\n\n\
             Then build again.\n"
        );
        return ExitCode::FAILURE;
    } else {
        placeholder
    };
    println!("cargo:rustc-env=BRIDGE_WEB_DIR={}", web.display());
    ExitCode::SUCCESS
}
