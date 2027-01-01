//! Chooses the web app that `src/assets.rs` embeds, and rebuilds the crate when it changes.
//!
//! `app/dist` is build output and not in git. `scripts/web_bundle.py` downloads or builds it.
//! Debug builds and tests work without it by embedding `web-placeholder`. A release build stops if
//! it is missing or belongs to another version, so that nobody installs a hub with the wrong one.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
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

    let present = dist.join("index.html").is_file();
    if env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        // A pull changes the checkout but not `app/dist`, so look again after each one.
        // Reflogs can be turned off, so `HEAD` and the branch it names are watched too.
        let branch = git(&root, &["symbolic-ref", "-q", "HEAD"]);
        for name in ["logs/HEAD", "HEAD"].into_iter().chain(branch.as_deref()) {
            if let Some(path) = git(&root, &["rev-parse", "--git-path", name]) {
                let path = root.join(path);
                // A missing one, such as a packed ref, would rebuild every time.
                if path.is_file() {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
        let problem = if !present {
            "The web app is missing, so this hub would have no pages."
        } else if is_outdated(&root, &dist) {
            "The web app in app/dist belongs to another version of Bridge."
        } else {
            ""
        };
        if !problem.is_empty() {
            eprintln!(
                "\n{problem}\nFrom the Bridge source folder, run:\n\n    \
                 python3 scripts/web_bundle.py\n\nThen build again.\n"
            );
            return ExitCode::FAILURE;
        }
    }
    stamp_source(&root);
    let web = if present { dist } else { placeholder };
    println!("cargo:rustc-env=BRIDGE_WEB_DIR={}", web.display());
    ExitCode::SUCCESS
}

/// Records which checkout and commit this build came from, so the hub can update itself.
fn stamp_source(root: &Path) {
    let source = root.join("../..");
    let source = source.canonicalize().unwrap_or(source);
    println!("cargo:rustc-env=BRIDGE_SOURCE_DIR={}", source.display());
    let sha = git(root, &["rev-parse", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=BRIDGE_BUILD_SHA={sha}");
}

/// Whether the web app is stamped as built from an `app` folder other than the one checked out.
/// One without a stamp was built by hand, and is taken as intended.
fn is_outdated(root: &Path, dist: &Path) -> bool {
    let Ok(stamp) = fs::read_to_string(dist.join("web-bundle.json")) else {
        return false;
    };
    git(root, &["rev-parse", "HEAD:app"]).is_some_and(|tree| !stamp.contains(&tree))
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_string())
}
