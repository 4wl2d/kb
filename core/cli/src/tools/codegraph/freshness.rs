//! Whether a lookup may query the index without `codegraph sync` before it.
//!
//! A sync lists the checkout, compares every file with the index and starts a dozen Git
//! processes, also when there is nothing to do. After a sync that left the index complete,
//! kb records a digest of what the next one would look at, together with the identity of
//! the database file. While both are unchanged that next sync would find nothing.
//!
//! CodeGraph itself takes the changed files from `HEAD` and `git status` and then hashes
//! them. The digest covers the same commit and listing and, for every listed file, the
//! metadata that a write changes, so it is at least as strict. It also covers what
//! `codegraph status` misses and a sync picks up: `codegraph.json`, `info/exclude` and
//! (through the listing) the ignore files. Embedded repositories, changed submodules and a
//! `codegraph.json` that includes ignored files are not visible in that listing: there, and
//! wherever something cannot be read, no digest exists and every lookup syncs.
//!
//! What `git status` cannot see stays unseen: a changed target of a symbolic link that
//! leaves the work tree, a new `core.excludesFile` that matches tracked files, a file
//! marked assume-unchanged or skip-worktree after the record was written, and a second
//! write of the same size within one tick of the file system's clock.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::git::{Git, local};
use crate::util::{FieldHasher, PathExt, atomic_write, sha256_hex};

/// Git output accepted for one listing; a longer one means a sync.
const LISTING_BYTES: usize = 64 * 1024 * 1024;

/// Digest of everything a sync would look at in the work tree at `root` with the tool
/// `program`; `None` when that cannot be established.
pub fn digest(root: &Path, program: &Path) -> Option<String> {
    let common_dir = common_dir(root)?;
    let config = root.join("codegraph.json");
    match fs::read(&config) {
        // `include` and `includeIgnored` index files that Git does not list.
        Ok(text) if String::from_utf8_lossy(&text).contains("include") => return None,
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    let status = Git::new(root)
        .run_bytes_limited(
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--no-ahead-behind",
                "-z",
                "--untracked-files=all",
                "--no-renames",
                "--ignore-submodules=none",
            ],
            LISTING_BYTES,
        )
        .ok()?;
    let mut hash = FieldHasher::new();
    hash.field("kb-codegraph-state 1");
    let program = program.canonicalize().ok()?;
    hash.field(program.as_os_str().as_encoded_bytes());
    hash.field(identity(&program)?);
    hash.field(identity(&config)?);
    hash.field(identity(&common_dir.join("info/exclude"))?);
    for (entry, path) in listing(&status)? {
        hash.field(entry);
        if let Some(path) = path {
            let path = root.join(os_path(path)?);
            if path.symlink_metadata().is_ok_and(|md| md.is_dir()) {
                return None;
            }
            hash.field(identity(&path)?);
        }
    }
    Some(hash.finish_hex())
}

/// The shared Git directory of the work tree that starts at `root`.
fn common_dir(root: &Path) -> Option<PathBuf> {
    let root = root.canonical().ok()?;
    if let local::Found::WorkTree(tree) = local::discover(&root) {
        return (tree.top == root).then_some(tree.common_dir);
    }
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
    ];
    let out = Git::new(&root).run(&args).ok()?;
    let (top, common) = out.split_once('\n')?;
    (Path::new(top).canonical().ok()? == root).then(|| PathBuf::from(common))
}

/// One record of `git status` and the path it names (none for the commit of `HEAD`).
type Entry<'a> = (&'a [u8], Option<&'a [u8]>);

/// The records of `git status --porcelain=v2 --branch -z --no-renames`; `None` when one of
/// them stands for contents the listing does not show (a submodule or an embedded
/// repository) or is not understood.
fn listing(status: &[u8]) -> Option<Vec<Entry<'_>>> {
    let mut entries = Vec::new();
    let mut commit = false;
    for entry in status.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        // `1 XY sub mH mI mW hH hI path`, `u XY sub m1 m2 m3 mW h1 h2 h3 path`, `? path`.
        let before_path = match entry[0] {
            b'#' => {
                if entry.starts_with(b"# branch.oid ") {
                    commit = true;
                    entries.push((entry, None));
                }
                continue;
            }
            b'1' => 8,
            b'u' => 10,
            b'?' => 1,
            _ => return None,
        };
        let fields: Vec<&[u8]> = entry.splitn(before_path + 1, |&b| b == b' ').collect();
        let path = *fields.get(before_path)?;
        let submodule = before_path > 1 && !fields[2].starts_with(b"N");
        if submodule || path.is_empty() || path.ends_with(b"/") {
            return None;
        }
        entries.push((entry, Some(path)));
    }
    commit.then_some(entries)
}

#[cfg(unix)]
fn os_path(bytes: &[u8]) -> Option<&Path> {
    use std::os::unix::ffi::OsStrExt;
    Some(Path::new(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn os_path(bytes: &[u8]) -> Option<&Path> {
    std::str::from_utf8(bytes).ok().map(Path::new)
}

/// What a write to the file `path` changes, taken from the file itself and not from what a
/// link points at; `None` when it cannot be read.
fn identity(path: &Path) -> Option<String> {
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some("absent".into()),
        Err(_) => return None,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!(
            "{} {}.{} {}.{} {} {:o}",
            md.len(),
            md.mtime(),
            md.mtime_nsec(),
            md.ctime(),
            md.ctime_nsec(),
            md.ino(),
            md.mode()
        ))
    }
    // The standard library offers no change time or file id here; the time a file was
    // created tells a replaced file from an edited one.
    #[cfg(not(unix))]
    Some(format!(
        "{} {:?} {:?}",
        md.len(),
        md.modified().ok()?,
        md.created().ok()?
    ))
}

/// Identity of the index database: a query leaves it alone, a sync or a rebuild does not.
/// `None` while changes wait in its write-ahead log. The change time is left out, because
/// reading the database moves it.
pub fn database(file: &Path) -> Option<String> {
    let mut log = file.as_os_str().to_owned();
    log.push("-wal");
    match fs::metadata(log) {
        Ok(md) if md.len() > 0 => return None,
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    let md = fs::metadata(file).ok()?;
    let modified = md
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&md);
    #[cfg(not(unix))]
    let inode = 0;
    Some(format!("{} {modified} {inode}", md.len()))
}

/// Does `git status` report every change to a tracked file? Not for the ones the user told
/// Git to leave alone: assume-unchanged files, and skip-worktree files that exist.
pub fn git_reports_every_change(root: &Path) -> bool {
    let Ok(files) = Git::new(root).run_bytes_limited(&["ls-files", "-v", "-z"], LISTING_BYTES)
    else {
        return false;
    };
    // `<tag> <path>`: a lower-case tag is assume-unchanged, `S` is skip-worktree.
    files
        .split(|&b| b == 0)
        .filter(|entry| entry.len() > 2)
        .all(|entry| match entry[0] {
            b'S' => os_path(&entry[2..])
                .is_some_and(|path| fs::symlink_metadata(root.join(path)).is_err()),
            tag => tag.is_ascii_uppercase(),
        })
}

/// The last complete sync of one code root.
#[derive(Serialize, Deserialize)]
struct Record {
    root: String,
    digest: String,
    database: String,
    /// The tool as answers name it, e.g. `codegraph 1.6.2`.
    version: Option<String>,
}

/// The record and the lock of one code root in the KB's cache. The cache is derived data: a
/// missing, unreadable or foreign record means a sync, and one that cannot be written is
/// left out.
pub struct Cache {
    record: PathBuf,
    lock: PathBuf,
    root: String,
}

/// The right to sync, held until dropped.
pub struct Turn {
    _lock: Option<fs::File>,
    /// Another kb process had it first, so the work tree and the index may have changed.
    pub waited: bool,
}

impl Cache {
    pub fn new(cache_dir: &Path, root: &Path) -> Cache {
        let name = &sha256_hex(root.as_os_str().as_encoded_bytes())[..16];
        let dir = cache_dir.join("codegraph");
        Cache {
            record: dir.join(format!("{name}.json")),
            lock: dir.join(format!("{name}.lock")),
            root: root.display().to_string(),
        }
    }

    /// The tool version of the last complete sync when nothing changed since then.
    pub fn synced(&self, digest: Option<&str>, database: Option<&str>) -> Option<Option<String>> {
        let record: Record = serde_json::from_slice(&fs::read(&self.record).ok()?).ok()?;
        (record.root == self.root
            && Some(record.digest.as_str()) == digest
            && Some(record.database.as_str()) == database)
            .then_some(record.version)
    }

    pub fn record(&self, digest: String, database: String, version: Option<String>) {
        let record = Record {
            root: self.root.clone(),
            digest,
            database,
            version,
        };
        if let Ok(text) = serde_json::to_vec(&record) {
            let _ = atomic_write(&self.record, &text);
        }
    }

    /// Wait at most `patience` for the advisory lock that lets one kb process at a time sync
    /// this index: CodeGraph's own lock fails at once. Where no lock can be taken, the sync
    /// is tried without it.
    pub fn turn(&self, patience: Duration) -> Turn {
        let started = Instant::now();
        let mut waited = false;
        let file = self
            .lock
            .parent()
            .and_then(|dir| fs::create_dir_all(dir).ok())
            .and_then(|()| {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&self.lock)
                    .ok()
            });
        let lock = file.filter(|file| {
            loop {
                match file.try_lock() {
                    Ok(()) => return true,
                    Err(fs::TryLockError::WouldBlock) if started.elapsed() < patience => {
                        waited = true;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => return false,
                }
            }
        });
        Turn {
            _lock: lock,
            waited,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(status: &str) -> Option<Vec<String>> {
        let entries = listing(status.as_bytes())?;
        Some(
            entries
                .into_iter()
                .filter_map(|(_, path)| path)
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect(),
        )
    }

    #[test]
    fn the_listing_names_every_changed_path() {
        let commit = "# branch.oid (initial)\0# branch.head main\0";
        assert_eq!(paths(commit).unwrap(), Vec::<String>::new());
        let changed = "1 .M N... 100644 100644 100644 0a 0b a b.rs\0\
                       u UU N... 100644 100644 100644 100644 01 02 03 merged file\0\
                       ? new file.rs\0";
        assert_eq!(
            paths(&format!("{commit}{changed}")).unwrap(),
            ["a b.rs", "merged file", "new file.rs"]
        );
        // Only the commit counts among the headers: it alone decides what is checked out.
        let entries = listing(commit.as_bytes()).unwrap();
        assert_eq!(entries, [(b"# branch.oid (initial)".as_slice(), None)]);
    }

    #[test]
    fn contents_the_listing_does_not_show_have_no_digest() {
        let commit = "# branch.oid 0a\0";
        for entry in [
            "? embedded/\0",
            "1 .M S..U 160000 160000 160000 0a 0a sub\0",
            "2 R. N... 100644 100644 100644 0a 0a R100 new\0old\0",
            "! ignored\0",
            "1 .M N... 100644\0",
        ] {
            assert_eq!(paths(&format!("{commit}{entry}")), None, "{entry:?}");
        }
        assert_eq!(paths("? file\0"), None, "a listing without a commit");
    }

    #[test]
    fn a_record_serves_only_the_state_it_was_written_for() {
        let t = tempfile::tempdir().unwrap();
        let cache = Cache::new(t.path(), Path::new("/code"));
        assert_eq!(cache.synced(Some("d"), Some("b")), None);
        cache.record("d".into(), "b".into(), Some("codegraph 1.0".into()));
        assert_eq!(
            cache.synced(Some("d"), Some("b")),
            Some(Some("codegraph 1.0".into()))
        );
        for (digest, database) in [
            (Some("x"), Some("b")),
            (Some("d"), Some("x")),
            (None, Some("b")),
            (Some("d"), None),
        ] {
            assert_eq!(cache.synced(digest, database), None);
        }
        // Another root has another record, and never reads this one.
        let other = Cache::new(t.path(), Path::new("/other"));
        fs::copy(&cache.record, &other.record).unwrap();
        assert_eq!(other.synced(Some("d"), Some("b")), None);
        fs::write(&cache.record, "{").unwrap();
        assert_eq!(cache.synced(Some("d"), Some("b")), None);
    }

    #[test]
    fn an_unwritable_cache_and_a_taken_lock_do_not_stop_a_sync() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("file"), "x").unwrap();
        let blocked = Cache::new(&t.path().join("file"), Path::new("/code"));
        blocked.record("d".into(), "b".into(), None);
        assert!(!blocked.turn(Duration::from_secs(5)).waited);

        let cache = Cache::new(t.path(), Path::new("/code"));
        let first = cache.turn(Duration::ZERO);
        assert!(first._lock.is_some());
        let second = cache.turn(Duration::from_millis(120));
        assert!(second.waited && second._lock.is_none());
        drop(first);
        // A process another test starts at this moment holds a copy of the file until it
        // runs its program, so the lock may be free only a little later.
        assert!(cache.turn(Duration::from_secs(60))._lock.is_some());
    }

    #[test]
    fn pending_log_entries_leave_the_database_without_identity() {
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("codegraph.db");
        assert_eq!(database(&db), None);
        fs::write(&db, "x").unwrap();
        let first = database(&db).unwrap();
        fs::write(t.path().join("codegraph.db-wal"), "").unwrap();
        assert_eq!(database(&db), Some(first.clone()));
        fs::write(t.path().join("codegraph.db-wal"), "x").unwrap();
        assert_eq!(database(&db), None);
        fs::remove_file(t.path().join("codegraph.db-wal")).unwrap();
        fs::write(&db, "xy").unwrap();
        assert_ne!(database(&db), Some(first));
    }
}
