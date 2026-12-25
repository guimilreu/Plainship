//! Whether something fits on the disk where Docker keeps its data.

use std::path::Path;

use crate::{
    docker::Engine,
    error::{Error, Result},
    metrics::{bytes, disk_usage, parse_disk},
};

/// What has to stay free, because nothing on the server works without some.
const RESERVE: i64 = 512 * 1024 * 1024;

/// How many bytes are free. `inside` is a container and one of its folders,
/// for when the disk of Docker is not on this computer. `None` when nobody can
/// tell.
pub async fn free(engine: &Engine, inside: Option<(&str, &str)>) -> Option<i64> {
    if let Ok(Some(root)) = engine.root_dir().await
        && let Some((used, total)) = disk_usage(Path::new(&root)).await
    {
        return Some(total - used);
    }
    let (container, folder) = inside?;
    let (code, text) = engine.exec(container, &["df", "-Pk", folder]).await.ok()?;
    let (used, total) = parse_disk(&text).filter(|_| code == 0)?;
    Some(total - used)
}

/// Whether there is room for this many bytes, and for the rest of the server.
pub fn fits(needed: i64, free: i64) -> bool {
    needed.saturating_add(RESERVE) <= free
}

/// Refuses what would fill the disk, and says how much is missing. `what` is
/// like "This backup".
pub fn refuse_if_full(what: &str, needed: i64, free: i64) -> Result<()> {
    if fits(needed, free) {
        return Ok(());
    }
    let missing = needed.saturating_add(RESERVE) - free;
    Err(Error::Conflict(format!(
        "{what} needs about {} on the disk, and only {} is free. Some has to stay free for \
         everything else, so make {} of room first. Nothing was changed.",
        bytes(needed),
        bytes(free),
        bytes(missing),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: i64 = 1024 * 1024 * 1024;

    #[test]
    fn what_does_not_fit_is_refused() {
        assert!(refuse_if_full("This backup", GB, 2 * GB).is_ok());
        assert!(!fits(GB, GB + RESERVE - 1));
        assert!(!fits(i64::MAX, 2 * GB));
        let refused = refuse_if_full("This backup", 3 * GB, GB).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "This backup needs about 3.0 GB on the disk, and only 1.0 GB is free. Some has to \
             stay free for everything else, so make 2.5 GB of room first. Nothing was changed."
        );
    }
}
