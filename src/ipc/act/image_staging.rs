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
//! the session ending, a held message discarded, device messages switched off,
//! the send failing before it queued, the daemon shutting down). It is kept
//! after delivery and on take-back (a sign-in resend re-reads it; a take-back
//! hands its path to the Mac's composer) and deleted by the sweep once it is
//! older than [`SWEEP_AGE`] (24 hours after it was staged, so within an hour
//! more of that: the sweep runs at start, whenever a picture is staged and
//! every [`SWEEP_EVERY`]). The directory is also capped at [`MAX_DIR_BYTES`]:
//! over it, the oldest DELIVERED files go first; a file a queued or held
//! message still needs is never deleted for the cap, and when only such files
//! remain a new picture send is refused ([`StagingFull`]). Only paths and
//! counts are ever logged.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use tracing::{info, warn};

use super::images::CheckedImage;

/// The test override of the staging directory.
pub const DIR_ENV: &str = "NOSTROMO_DEVICE_IMAGES_DIR";

/// Files older than this are deleted by the sweep.
pub const SWEEP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the daemon sweeps the directory.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// The most the staging directory may hold.
pub const MAX_DIR_BYTES: u64 = 256 * 1024 * 1024;

/// The directory is full of files messages still need: no new picture send
/// fits. The primary and device are told `rate_limited`.
#[derive(Debug)]
pub struct StagingFull;

impl std::fmt::Display for StagingFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the device picture directory is full of files still needed"
        )
    }
}

impl std::error::Error for StagingFull {}

/// Is `e` (from [`stage`], possibly wrapped) the directory being full?
pub fn is_staging_full(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .and_then(|io| io.get_ref())
        .is_some_and(|inner| inner.is::<StagingFull>())
}

/// Files a queued or held message has yet to deliver (or re-read), by path.
/// Filled by [`stage`], emptied by [`mark_delivered`], [`remove`] and the
/// sweep. In memory only: after a restart nothing is queued, so nothing is
/// needed.
static NEEDED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn with_needed<R>(f: impl FnOnce(&mut HashSet<String>) -> R) -> R {
    let mut g = NEEDED.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashSet::new))
}

/// The message these files belong to was delivered (and is not held for a
/// resend): they are now only kept for the age and the cap to remove.
pub fn mark_delivered(paths: &[String]) {
    with_needed(|n| {
        for p in paths {
            n.remove(p);
        }
    });
}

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
/// order. Nothing is left behind if one cannot be written. Also sweeps `dir`,
/// and fails with [`StagingFull`] (as an `io::Error`'s source) when the
/// pictures do not fit under the cap.
pub fn stage(dir: &Path, action_id: &str, images: &[CheckedImage]) -> std::io::Result<Vec<String>> {
    sweep(dir, SWEEP_AGE);
    ensure_dir(dir)?;
    let incoming: u64 = images.iter().map(|i| i.bytes.len() as u64).sum();
    if !enforce_cap(dir, incoming, MAX_DIR_BYTES) {
        warn!("device pictures refused: the staging directory is full of files still needed");
        return Err(std::io::Error::other(StagingFull));
    }
    let mut paths: Vec<String> = Vec::with_capacity(images.len());
    for (n, image) in images.iter().enumerate() {
        let name = format!("{action_id}-{n}.{}", image.media_type.extension());
        match write_private(dir, &name, &image.bytes) {
            Ok(path) => {
                let path = path.to_string_lossy().into_owned();
                with_needed(|n| n.insert(path.clone()));
                paths.push(path);
            }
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
    mark_delivered(paths);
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
    sweep_at(dir, age, SystemTime::now());
}

/// [`sweep`] at a given time.
pub fn sweep_at(dir: &Path, age: Duration, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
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
            match std::fs::remove_file(entry.path()) {
                Ok(()) => mark_delivered(&[entry.path().to_string_lossy().into_owned()]),
                Err(e) => {
                    warn!(path = %entry.path().display(), "an old device picture could not be swept: {e}");
                }
            }
        }
    }
}

/// Make room for `incoming` bytes under `cap`: delete the oldest DELIVERED
/// files first, never one a message still needs. False when it cannot fit.
pub fn enforce_cap(dir: &Path, incoming: u64, cap: u64) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return incoming <= cap;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
            files.push((
                meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                meta.len(),
                entry.path(),
            ));
        }
    }
    if total.saturating_add(incoming) <= cap {
        return true;
    }
    files.sort();
    for (_, len, path) in files {
        if total.saturating_add(incoming) <= cap {
            break;
        }
        let key = path.to_string_lossy().into_owned();
        if with_needed(|n| n.contains(&key)) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    total.saturating_add(incoming) <= cap
}

/// Sweep `dir` every `every`, on `now`'s clock (an injected one in tests):
/// the old files, then the cap. Runs until its task is dropped.
pub async fn sweep_loop(dir: PathBuf, every: Duration, now: impl Fn() -> SystemTime) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        sweep_at(&dir, SWEEP_AGE, now());
        enforce_cap(&dir, 0, MAX_DIR_BYTES);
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

    // ── the hourly sweep ────────────────────────────────────────────────────

    fn age(path: impl AsRef<Path>, by: Duration, now: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(now - by)
            .unwrap();
    }

    fn hours(n: u64) -> Duration {
        Duration::from_secs(n * 3600)
    }

    #[test]
    fn sweep_at_judges_a_files_age_by_the_time_it_is_given() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a.png");
        std::fs::write(&file, b"x").unwrap();
        let now = SystemTime::now();
        sweep_at(root.path(), SWEEP_AGE, now + hours(23));
        assert!(file.exists(), "23 hours old is not old enough");
        sweep_at(root.path(), SWEEP_AGE, now + hours(25));
        assert!(!file.exists(), "25 hours old is");
    }

    #[tokio::test(start_paused = true)]
    async fn the_hourly_sweep_deletes_a_day_old_file_on_its_own_and_keeps_a_younger_one() {
        let root = tempfile::tempdir().unwrap();
        let almost_a_day = root.path().join("almost.png");
        let young = root.path().join("young.png");
        std::fs::write(&almost_a_day, b"a").unwrap();
        std::fs::write(&young, b"y").unwrap();
        let start = SystemTime::now();
        age(
            &almost_a_day,
            hours(23) + Duration::from_secs(30 * 60),
            start,
        );
        age(&young, hours(1), start);

        // The loop's clock is injected; no `stage` call is ever made.
        let clock = std::sync::Arc::new(Mutex::new(start));
        let task = tokio::spawn(sweep_loop(root.path().to_path_buf(), SWEEP_EVERY, {
            let clock = std::sync::Arc::clone(&clock);
            move || *clock.lock().unwrap()
        }));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(almost_a_day.exists(), "23.5 hours old at the first look");

        // An hour later: the same file is 24.5 hours old, the other 2.
        *clock.lock().unwrap() = start + SWEEP_EVERY;
        tokio::time::advance(SWEEP_EVERY).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!almost_a_day.exists(), "the hourly sweep deleted it");
        assert!(young.exists(), "and kept the young one");
        task.abort();
    }

    // ── the size cap ────────────────────────────────────────────────────────

    /// Stage `n` bytes as action `name`; the file's path.
    fn staged_file(dir: &Path, name: &str, n: usize) -> String {
        stage(dir, name, &[image(&vec![7u8; n], ImageMediaType::Png)])
            .unwrap()
            .remove(0)
    }

    fn exists(p: &str) -> bool {
        Path::new(p).exists()
    }

    #[test]
    fn the_cap_deletes_the_oldest_delivered_files_first() {
        let root = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let files: Vec<String> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let p = staged_file(root.path(), name, 100);
                age(&p, hours(3 - i as u64), now);
                p
            })
            .collect();
        mark_delivered(&files);

        assert!(enforce_cap(root.path(), 100, 300), "room was made");

        assert!(!exists(&files[0]), "the oldest went");
        assert!(
            exists(&files[1]) && exists(&files[2]),
            "no more than needed"
        );
    }

    #[test]
    fn the_cap_deletes_as_many_delivered_files_as_the_incoming_pictures_need() {
        let root = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let files: Vec<String> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let p = staged_file(root.path(), name, 100);
                age(&p, hours(3 - i as u64), now);
                p
            })
            .collect();
        mark_delivered(&files);

        assert!(enforce_cap(root.path(), 250, 300));

        assert!(
            files.iter().all(|f| !exists(f)),
            "50 bytes is all that may stay"
        );
    }

    #[test]
    fn the_cap_never_deletes_a_file_a_message_still_needs() {
        let root = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        // The OLDEST file is still needed; a newer one was delivered.
        let needed = staged_file(root.path(), "needed", 100);
        let delivered = staged_file(root.path(), "delivered", 100);
        age(&needed, hours(5), now);
        age(&delivered, hours(1), now);
        mark_delivered(std::slice::from_ref(&delivered));

        assert!(enforce_cap(root.path(), 100, 250));

        assert!(exists(&needed), "kept, though oldest");
        assert!(!exists(&delivered), "the delivered one made the room");
    }

    #[test]
    fn the_cap_says_no_when_only_needed_files_remain_and_deletes_none_of_them() {
        let root = tempfile::tempdir().unwrap();
        let a = staged_file(root.path(), "a", 100);
        let b = staged_file(root.path(), "b", 100);

        assert!(!enforce_cap(root.path(), 100, 250));

        assert!(exists(&a) && exists(&b));
    }

    #[test]
    fn a_file_is_needed_only_until_its_message_is_delivered() {
        let root = tempfile::tempdir().unwrap();
        let a = staged_file(root.path(), "a", 100);
        let b = staged_file(root.path(), "b", 100);
        assert!(!enforce_cap(root.path(), 100, 250));

        mark_delivered(std::slice::from_ref(&a));

        assert!(enforce_cap(root.path(), 100, 250));
        assert!(!exists(&a), "now it may go");
        assert!(exists(&b), "this one is still needed");
    }

    #[test]
    fn staging_makes_room_by_deleting_a_delivered_file_under_the_cap() {
        let root = tempfile::tempdir().unwrap();
        // A delivered file that fills the directory: sparse, so no disk is used.
        let big = root.path().join("delivered-big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_DIR_BYTES - 1024)
            .unwrap();

        let paths = stage(
            root.path(),
            "new",
            &[image(&[1u8; 4096], ImageMediaType::Png)],
        )
        .unwrap();

        assert!(!big.exists(), "the delivered file made room");
        assert!(exists(&paths[0]));
    }

    #[test]
    fn staging_that_cannot_fit_under_the_cap_is_refused_as_full_and_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        // More than the whole cap: refused before anything is written.
        let too_big = CheckedImage {
            media_type: ImageMediaType::Png,
            source: ImageSource::Photo,
            bytes: vec![0u8; MAX_DIR_BYTES as usize + 1],
            width: 1,
            height: 1,
            sha256: [0; 32],
        };

        let err = stage(root.path(), "full", &[too_big]).unwrap_err();

        assert!(is_staging_full(&anyhow::Error::from(err)));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_full_directory_is_recognised_as_such_and_other_errors_are_not() {
        use anyhow::Context;
        let full = std::io::Error::other(StagingFull);
        assert!(is_staging_full(&anyhow::Error::from(full)));

        let full: anyhow::Result<()> = Err(std::io::Error::other(StagingFull).into());
        let wrapped = full.context("staging the pictures").unwrap_err();
        assert!(is_staging_full(&wrapped), "still recognised under context");

        let other = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert!(!is_staging_full(&anyhow::Error::from(other)));
        assert!(!is_staging_full(&anyhow::anyhow!("session gone")));
    }
}
