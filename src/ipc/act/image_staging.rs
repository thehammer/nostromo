//! Where a device's checked pictures wait for the session to read them.
//!
//! A send's pictures are written as files in `device-images/` beside the
//! Device activity log (`~/.nostromo/device-images/`, or
//! `NOSTROMO_DEVICE_IMAGES_DIR`), the directory 0700 and each file 0600,
//! written whole (a temp file, then a rename). From there the existing queue
//! and `encode_images` path do the rest, exactly as for a picture pasted on
//! the Mac.
//!
//! A file is deleted at once when its message is dropped for good (a Stop,
//! the session ending, device messages switched off, the send failing before it
//! queued). It is kept after delivery and on take-back (a sign-in resend
//! re-reads it; a take-back hands its path to the Mac's composer) and swept
//! when it is older than [`SWEEP_AGE`]. Only paths and counts are ever logged.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tracing::{info, warn};

use super::images::CheckedImage;

/// The test override of the staging directory.
pub const DIR_ENV: &str = "NOSTROMO_DEVICE_IMAGES_DIR";

/// Files older than this are deleted by the sweep.
pub const SWEEP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// The staging directory for a Device activity log at `log_path`.
pub fn dir_beside(log_path: &Path) -> PathBuf {
    if let Some(d) = std::env::var_os(DIR_ENV) {
        return PathBuf::from(d);
    }
    log_path
        .parent()
        .map(|d| d.join("device-images"))
        .unwrap_or_else(|| PathBuf::from("device-images"))
}

/// Write each picture as `<action_id>-<n>.jpg|png` in `dir`; the paths, in
/// order. Nothing is left behind if one cannot be written. Also sweeps `dir`.
pub fn stage(dir: &Path, action_id: &str, images: &[CheckedImage]) -> std::io::Result<Vec<String>> {
    sweep(dir, SWEEP_AGE);
    ensure_dir(dir)?;
    let mut paths: Vec<String> = Vec::with_capacity(images.len());
    for (n, image) in images.iter().enumerate() {
        let name = format!("{action_id}-{n}.{}", image.media_type.extension());
        match write_private(dir, &name, &image.bytes) {
            Ok(path) => paths.push(path.to_string_lossy().into_owned()),
            Err(e) => {
                remove(&paths);
                return Err(e);
            }
        }
    }
    info!(count = paths.len(), "device pictures staged");
    Ok(paths)
}

/// Delete staged files (a message dropped for good). A missing one is fine.
pub fn remove(paths: &[String]) {
    for p in paths {
        match std::fs::remove_file(p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!(path = %p, "a staged device picture could not be deleted: {e}"),
        }
    }
}

/// Delete every file in `dir` last modified more than `age` ago.
pub fn sweep(dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|d| d > age);
        if old {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                warn!(path = %entry.path().display(), "an old device picture could not be swept: {e}");
            }
        }
    }
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let tmp = dir.join(format!(".{name}.tmp"));
    let dest = dir.join(name);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::act::images::{ImageMediaType, ImageSource};

    fn image(bytes: &[u8], media_type: ImageMediaType) -> CheckedImage {
        CheckedImage {
            media_type,
            source: ImageSource::Photo,
            bytes: bytes.to_vec(),
            width: 1,
            height: 1,
            sha256: [0; 32],
        }
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private_in_a_private_directory_and_named_for_the_action() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("device-images");
        let paths = stage(
            &dir,
            "00000000-0000-4000-8000-000000000001",
            &[
                image(b"one", ImageMediaType::Jpeg),
                image(b"two", ImageMediaType::Png),
            ],
        )
        .unwrap();
        assert!(paths[0].ends_with("00000000-0000-4000-8000-000000000001-0.jpg"));
        assert!(paths[1].ends_with("00000000-0000-4000-8000-000000000001-1.png"));
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"one");
        for p in &paths {
            let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{p}");
        }
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // No temp file is left.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[test]
    fn remove_deletes_files_and_forgives_a_missing_one() {
        let root = tempfile::tempdir().unwrap();
        let paths = stage(root.path(), "a", &[image(b"x", ImageMediaType::Png)]).unwrap();
        remove(&paths);
        remove(&paths);
        assert!(!Path::new(&paths[0]).exists());
    }

    #[test]
    fn the_sweep_deletes_only_what_is_older_than_the_age() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old.png");
        let new = root.path().join("new.png");
        std::fs::write(&old, b"o").unwrap();
        std::fs::write(&new, b"n").unwrap();
        let two_days = SystemTime::now() - Duration::from_secs(48 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(two_days)
            .unwrap();
        sweep(root.path(), SWEEP_AGE);
        assert!(!old.exists());
        assert!(new.exists());
    }

    #[test]
    fn the_directory_sits_beside_the_log() {
        if std::env::var_os(DIR_ENV).is_none() {
            assert_eq!(
                dir_beside(Path::new("/home/x/.nostromo/device-activity.jsonl")),
                Path::new("/home/x/.nostromo/device-images")
            );
        }
    }
}
