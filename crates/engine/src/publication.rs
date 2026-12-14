//! One output boundary for the independent research builders.
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

/// Resolve existing parents (including symlinks) before writing. The
/// destination itself may be an existing snapshot for an idempotent check.
/// Builds use private directories with no concurrent renames.
pub(crate) fn destination(root: &Path) -> io::Result<PathBuf> {
    let path = if root.try_exists()? {
        root.canonicalize()?
    } else {
        let parent = root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        parent.canonicalize()?.join(
            root.file_name()
                .ok_or_else(|| io::Error::other("invalid output path"))?,
        )
    };
    for dir in path.ancestors().skip(1) {
        if dir.join("manifest.json").try_exists()? {
            return Err(io::Error::other(format!(
                "choose an output outside the published directory {}",
                dir.display()
            )));
        }
    }
    Ok(path)
}

/// Publish a synced marker in the same directory as its temporary name.
/// No existing name, including a dangling link, can be replaced.
pub(crate) fn publish(partial: &Path, path: &Path) -> io::Result<()> {
    let dir = File::open(path.parent().unwrap_or(Path::new(".")))?;
    dir.sync_all()?;
    fs::hard_link(partial, path)?;
    fs::remove_file(partial)?;
    dir.sync_all()
}
