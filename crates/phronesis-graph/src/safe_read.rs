//! Root-contained, size-capped reads of tracked source files. Mirrors the
//! host's `resolve_safe_path` + `read_file_capped` pair.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MAX_FILE_BYTES_DEFAULT: u64 = 1024 * 1024;
const MAX_FILE_BYTES_CEILING: u64 = 64 * 1024 * 1024;

/// `PHRONESIS_MAX_FILE_BYTES` or the default, never above the ceiling.
fn max_file_bytes() -> u64 {
    std::env::var("PHRONESIS_MAX_FILE_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(MAX_FILE_BYTES_DEFAULT)
        .min(MAX_FILE_BYTES_CEILING)
}

/// Canonicalize `user_path`, refusing empty paths, `..` components and
/// anything that resolves outside `project_root`.
pub(crate) fn resolve_safe_path(user_path: &str, project_root: &Path) -> io::Result<PathBuf> {
    let refused = |why| io::Error::new(io::ErrorKind::PermissionDenied, why);
    if user_path.is_empty() {
        return Err(refused("path is empty"));
    }
    if user_path
        .split(['/', std::path::MAIN_SEPARATOR])
        .any(|component| component == "..")
    {
        return Err(refused("path contains '..' traversal"));
    }
    let canonical = project_root.join(user_path).canonicalize()?;
    // Fail closed: an uncanonicalized root is no containment boundary.
    let canonical_root = project_root.canonicalize()?;
    if !canonical.starts_with(&canonical_root) {
        return Err(refused("path is outside project root"));
    }
    Ok(canonical)
}

/// Read at most the configured cap from `path`.
pub(crate) fn read_file_capped(path: &Path) -> io::Result<String> {
    let mut content = String::new();
    std::fs::File::open(path)?
        .take(max_file_bytes())
        .read_to_string(&mut content)?;
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_refuses_traversal_and_escapes() {
        let outer = tempfile::tempdir().expect("tempdir");
        let root = outer.path().join("root");
        std::fs::create_dir(&root).expect("root");
        std::fs::write(root.join("in.rs"), "x").expect("inside");
        let outside = outer.path().join("out.rs");
        std::fs::write(&outside, "y").expect("outside");

        assert!(resolve_safe_path("in.rs", &root).is_ok());
        for bad in ["", "../out.rs", outside.to_str().expect("utf8")] {
            assert!(resolve_safe_path(bad, &root).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("link.rs")).expect("link");
            assert!(resolve_safe_path("link.rs", &root).is_err());
        }
    }

    #[test]
    fn resolve_fails_closed_when_the_root_cannot_be_canonicalized() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("in.rs");
        std::fs::write(&file, "x").expect("write");
        // An empty root cannot be canonicalized, and every path starts with it.
        let result = resolve_safe_path(file.to_str().expect("utf8"), Path::new(""));
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn read_is_capped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("big.txt");
        let cap = max_file_bytes();
        std::fs::write(&path, "a".repeat(cap as usize + 10)).expect("write");
        assert_eq!(read_file_capped(&path).expect("read").len() as u64, cap);
    }
}
