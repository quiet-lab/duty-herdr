use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use super::item::OutboxItem;

pub(crate) fn path(directory: &Path, item: &OutboxItem) -> PathBuf {
    directory.join(format!("{}.json", item.file_stem()))
}

/// Atomically replaces one queue item without rewriting the compact guard index.
pub(crate) fn write(directory: &Path, item: &OutboxItem) -> io::Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    let destination = path(directory, item);
    let temporary = directory.join(format!(".{}.{}.tmp", item.file_stem(), std::process::id()));
    let bytes = serde_json::to_vec_pretty(item).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    crate::platform::replace_file(&temporary, &destination)?;
    sync_parent_directory(directory);
    Ok(destination)
}

pub(crate) fn remove(directory: &Path, item: &OutboxItem) -> io::Result<()> {
    match std::fs::remove_file(path(directory, item)) {
        Ok(()) => {
            sync_parent_directory(directory);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn sync_parent_directory(path: &Path) {
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_path: &Path) {}
