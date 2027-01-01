//! Putting the new binary where the hub runs from.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const CHUNK: usize = 64 * 1024;

/// Puts `built` where the hub runs from, keeping the old binary as `<name>.previous`. Reads and
/// writes whole binaries, so call it off the async runtime.
pub fn replace_binary(built: &Path, binary: &Path) -> Result<(), String> {
    let shown = binary.display();
    let failed = |e: io::Error| format!("could not install to {shown}: {e}");
    // A hub started through a link runs the file it points at: replace that and keep the link.
    let target = std::fs::canonicalize(binary).unwrap_or_else(|_| binary.to_path_buf());
    if std::fs::canonicalize(built).is_ok_and(|built| built == target) {
        return Ok(());
    }
    if target.is_file() {
        // Installing the same build twice must not replace the older one worth going back to.
        if same_contents(built, &target).map_err(failed)? {
            return Ok(());
        }
        place(&target, &sibling(&target, ".previous")).map_err(failed)?;
    }
    place(built, &target).map_err(failed)
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Copies `from` over `to` by way of a new file. Writing into a file that has run before leaves
/// macOS with a stale code signature for it, and it is killed the next time it starts.
fn place(from: &Path, to: &Path) -> io::Result<()> {
    let staged = sibling(to, &format!(".{}.tmp", uuid::Uuid::new_v4()));
    let placed = std::fs::copy(from, &staged).and_then(|_| std::fs::rename(&staged, to));
    if placed.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    placed
}

fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; CHUNK], vec![0; CHUNK]);
    loop {
        let read = a.read(&mut left)?;
        if read == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("bridge-update-bin-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap_or_default();
            Self(dir)
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap_or_default();
            path
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
        }

        fn files(&self) -> usize {
            std::fs::read_dir(&self.0).map_or(0, Iterator::count)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_old_binary_is_kept_and_reinstalling_the_same_build_keeps_it() {
        let dir = Scratch::new();
        let (built, binary) = (dir.write("built", "new"), dir.write("bridge", "old"));
        for _ in 0..2 {
            assert_eq!(replace_binary(&built, &binary), Ok(()));
        }
        assert_eq!(dir.read("bridge"), "new");
        assert_eq!(dir.read("bridge.previous"), "old");
        assert_eq!(dir.files(), 3, "no staging files are left");
    }

    #[test]
    fn a_missing_build_changes_nothing() {
        let dir = Scratch::new();
        let binary = dir.write("bridge", "old");
        assert!(replace_binary(&dir.0.join("built"), &binary).is_err());
        assert_eq!(dir.read("bridge"), "old");
        assert_eq!(dir.files(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_binary_keeps_its_link_and_old_copies_get_new_files() {
        use std::os::unix::fs::MetadataExt;

        let dir = Scratch::new();
        let built = dir.write("built", "new");
        dir.write("real", "old");
        let link = dir.0.join("bridge");
        std::os::unix::fs::symlink(dir.0.join("real"), &link).unwrap_or_default();
        let earlier = dir.write("real.previous", "older");
        // Held open under another name, so its inode can't be handed out again.
        std::fs::hard_link(&earlier, dir.0.join("kept")).unwrap_or_default();

        assert_eq!(replace_binary(&built, &link), Ok(()));
        assert!(link.is_symlink());
        assert_eq!(dir.read("real"), "new");
        assert_eq!(dir.read("real.previous"), "old");
        assert_eq!(dir.read("kept"), "older", "not overwritten in place");
        let inode = |name: &str| std::fs::metadata(dir.0.join(name)).map_or(0, |m| m.ino());
        assert_ne!(inode("real.previous"), inode("kept"));
    }
}
