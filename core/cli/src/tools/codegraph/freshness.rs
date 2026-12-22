//! Whether a lookup may query the index without `codegraph sync` before it.
//!
//! A sync lists the checkout with `git ls-files`, submodules included, compares the size and
//! time of every file with the index and starts a dozen Git processes, also when there is
//! nothing to do. After a sync that left the index complete, kb records a digest of the work
//! tree as Git sees it, together with the identity of the database file, and leaves the next
//! sync out while both are unchanged.
//!
//! The digest does not look at every file as the sync does; it relies on Git to name the
//! files that differ from the commit. It covers `HEAD`, the listing of `git status` and, for
//! every listed file, the metadata a write changes. What that listing hides is covered on its
//! own:
//! - the Git index: a sparse checkout that adds or removes files and the marks
//!   assume-unchanged and skip-worktree are written there;
//! - the submodules: `git status` says the same for one that is not checked out and one at
//!   the recorded commit. Of a checkout, its Git index and `info/exclude` count;
//! - `info/exclude` and `codegraph.json`, which can take tracked files out of the index.
//!
//! No digest exists, and every lookup syncs, where Git does not tell enough: embedded
//! repositories, changed submodules, submodules checked out inside a submodule (its
//! `submodule.<name>.ignore` can hide their changes), marked files, a `codegraph.json` that
//! includes ignored files, and wherever something cannot be read.
//!
//! What stays unseen until the next sync: a changed target of a symbolic link that leaves the
//! work tree, a new `core.excludesFile` that matches tracked files, a file that a sparse
//! checkout left out and that is put back by hand with the committed text, and a second write
//! of the same size within one tick of the file system's clock.

use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::git::{Git, local};
use crate::util::{FieldHasher, PathExt, atomic_write, sha256_hex};

/// Git output accepted for one listing; a longer one means a sync.
const LISTING_BYTES: usize = 64 * 1024 * 1024;

/// Digest of the work tree at `root`, of its [`submodules`] and of the tool `program`; `None`
/// when Git does not tell enough about them.
pub fn digest(root: &Path, program: &Path, submodules: &[String]) -> Option<String> {
    let (git_dir, common_dir) = git_dirs(root)?;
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
                // Unlike the options, these also reach the `git status` that Git starts
                // inside a submodule, whatever the user's configuration says.
                "-c",
                "status.showUntrackedFiles=all",
                "-c",
                "diff.ignoreSubmodules=none",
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
    hash.field(identity(&git_dir.join("index"))?);
    hash.field(identity(&common_dir.join("info/exclude"))?);
    for submodule in submodules {
        hash.field(submodule);
        match submodule_git_dir(&root.join(submodule))? {
            None => hash.field("not checked out"),
            Some(git_dir) => hash
                .field(identity(&git_dir.join("index"))?)
                .field(identity(&git_dir.join("info/exclude"))?),
        };
    }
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

/// The Git directory of the work tree that starts at `root`, and the one it shares with other
/// work trees of the repository.
fn git_dirs(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let root = root.canonical().ok()?;
    if let local::Found::WorkTree(tree) = local::discover(&root) {
        return (tree.top == root).then_some((tree.git_dir, tree.common_dir));
    }
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ];
    let out = Git::new(&root).run(&args).ok()?;
    let mut lines = out.lines().map(Path::new);
    let (top, git_dir, common_dir) = (lines.next()?, lines.next()?, lines.next()?);
    (top.canonical().ok()? == root).then(|| (git_dir.into(), common_dir.into()))
}

/// The Git directory of a submodule: its `.git`, or what that file names. `Some(None)` when
/// nothing is checked out there.
fn submodule_git_dir(checkout: &Path) -> Option<Option<PathBuf>> {
    let dot_git = checkout.join(".git");
    match dot_git.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(None),
        Ok(md) if md.is_dir() => return Some(Some(dot_git)),
        _ => {}
    }
    let text = fs::read_to_string(dot_git).ok()?;
    Some(Some(
        checkout.join(text.strip_prefix("gitdir: ")?.trim_end()),
    ))
}

/// The submodules that the Git index of `root` lists, and theirs, as far as they are checked
/// out. `None` when Git may not report every change to a tracked file: assume-unchanged
/// files, skip-worktree files that exist, and a submodule checked out inside another.
pub fn submodules(root: &Path) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut checkouts = vec![String::new()];
    while let Some(prefix) = checkouts.pop() {
        let dir = root.join(&prefix);
        let files = Git::new(&dir)
            .run_bytes_limited(&["ls-files", "-v", "-s", "-z"], LISTING_BYTES)
            .ok()?;
        for entry in files.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            // `<tag> <mode> <object> <stage>\t<path>`: a lower-case tag is assume-unchanged,
            // `S` is skip-worktree.
            let path = &entry[entry.iter().position(|&b| b == b'\t')? + 1..];
            let marked = match entry[0] {
                b'S' => dir.join(os_path(path)?).symlink_metadata().is_ok(),
                tag => !tag.is_ascii_uppercase(),
            };
            if marked {
                return None;
            }
            if entry[1..].starts_with(b" 160000 ") {
                let path = format!("{prefix}{}", std::str::from_utf8(path).ok()?);
                if submodule_git_dir(&root.join(&path))?.is_some() {
                    if !prefix.is_empty() {
                        return None;
                    }
                    checkouts.push(format!("{path}/"));
                }
                found.push(path);
            }
        }
    }
    Some(found)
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

/// The last complete sync of one code root.
#[derive(Serialize, Deserialize)]
struct Record {
    root: String,
    digest: String,
    submodules: Vec<String>,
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

    /// The tool version of the last complete sync when neither the index database nor the
    /// `digest` for the submodules of that time changed since then.
    pub fn synced(
        &self,
        database: Option<&str>,
        digest: impl Fn(&[String]) -> Option<String>,
    ) -> Option<Option<String>> {
        let record: Record = serde_json::from_slice(&fs::read(&self.record).ok()?).ok()?;
        (record.root == self.root
            && Some(record.database.as_str()) == database
            && digest(&record.submodules).as_ref() == Some(&record.digest))
        .then_some(record.version)
    }

    pub fn record(
        &self,
        digest: String,
        submodules: Vec<String>,
        database: String,
        version: Option<String>,
    ) {
        let record = Record {
            root: self.root.clone(),
            digest,
            submodules,
            database,
            version,
        };
        if let Ok(text) = serde_json::to_vec(&record) {
            let _ = atomic_write(&self.record, &text);
        }
    }

    /// Wait until `deadline` for the advisory lock that lets one kb process at a time sync
    /// this index: CodeGraph's own lock fails at once. Where no lock can be taken, the sync
    /// is tried without it.
    pub fn turn(&self, deadline: Instant) -> Turn {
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
                    Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                        waited = true;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => return false,
                }
            }
        });
        Turn { lock, waited }
    }
}

/// The right to sync, held until dropped. The lock file tells the next holder how the last
/// sync ended.
pub struct Turn {
    lock: Option<fs::File>,
    /// Another kb process had it first, so the work tree and the index may have changed.
    pub waited: bool,
}

/// A finished sync.
#[derive(Serialize, Deserialize)]
struct Ended {
    began: SystemTime,
    ended: SystemTime,
    outcome: Outcome,
}

/// Why a sync failed, if it did.
pub type Outcome = std::result::Result<(), String>;

impl Turn {
    /// The other process kept the lock until the deadline.
    pub fn gave_up(&self) -> bool {
        self.waited && self.lock.is_none()
    }

    /// The outcome of another process's sync that also answers a lookup `asked` at that
    /// time: a success that began later saw the same files, and after a failure that came
    /// later another try would only repeat the wait. One from the future was written before
    /// the clock was set back and says nothing.
    pub fn outcome_since(&self, asked: SystemTime) -> Option<Outcome> {
        let mut text = String::new();
        self.lock.as_ref()?.read_to_string(&mut text).ok()?;
        let last: Ended = serde_json::from_str(&text).ok()?;
        let seen = if last.outcome.is_ok() {
            last.began
        } else {
            last.ended
        };
        (seen >= asked && last.ended <= SystemTime::now()).then_some(last.outcome)
    }

    /// Leave the outcome of a sync that began at `began` for those who wait.
    pub fn ended(&self, began: SystemTime, outcome: &Outcome) {
        let last = Ended {
            began,
            ended: SystemTime::now(),
            outcome: outcome.clone(),
        };
        if let (Some(mut file), Ok(text)) = (self.lock.as_ref(), serde_json::to_vec(&last)) {
            // Text that is not complete is not read as an outcome.
            let _ = file
                .set_len(0)
                .and_then(|()| file.rewind())
                .and_then(|()| file.write_all(&text));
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

    /// Runs on every platform, unlike the tests with a stand-in for CodeGraph.
    #[test]
    fn the_digest_follows_the_files_and_the_git_index() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .env("HOME", root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        let program = std::env::current_exe().unwrap();
        let digest = || digest(root, &program, &submodules(root)?);
        assert_eq!(digest(), None, "no repository");
        git(&["init", "-q"]);
        fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "a.rs"]);
        git(&["commit", "-q", "-m", "one"]);
        let committed = digest().unwrap();
        assert_eq!(digest(), Some(committed.clone()));
        fs::write(root.join("a.rs"), "fn b() {}\n").unwrap();
        let edited = digest().unwrap();
        assert_ne!(edited, committed);
        git(&["update-index", "--assume-unchanged", "a.rs"]);
        assert_eq!(digest(), None, "a marked file");
        assert_ne!(super::digest(root, &program, &[]), Some(committed));
        git(&["update-index", "--no-assume-unchanged", "a.rs"]);
        assert!(digest().is_some());
        fs::write(root.join("codegraph.json"), r#"{"include": ["x"]}"#).unwrap();
        assert_eq!(digest(), None);
    }

    #[test]
    fn a_record_serves_only_the_state_it_was_written_for() {
        let t = tempfile::tempdir().unwrap();
        let cache = Cache::new(t.path(), Path::new("/code"));
        let synced = |cache: &Cache, digest: Option<&str>, database: Option<&str>| {
            cache.synced(database, |submodules| {
                assert_eq!(submodules, ["lib"]);
                digest.map(String::from)
            })
        };
        assert_eq!(synced(&cache, Some("d"), Some("b")), None);
        let version = Some("codegraph 1.0".to_string());
        cache.record("d".into(), vec!["lib".into()], "b".into(), version.clone());
        assert_eq!(synced(&cache, Some("d"), Some("b")), Some(version));
        for (digest, database) in [
            (Some("x"), Some("b")),
            (Some("d"), Some("x")),
            (None, Some("b")),
            (Some("d"), None),
        ] {
            assert_eq!(synced(&cache, digest, database), None);
        }
        // Another root has another record, and never reads this one.
        let other = Cache::new(t.path(), Path::new("/other"));
        fs::copy(&cache.record, &other.record).unwrap();
        assert_eq!(synced(&other, Some("d"), Some("b")), None);
        fs::write(&cache.record, "{").unwrap();
        assert_eq!(synced(&cache, Some("d"), Some("b")), None);
    }

    fn within(milliseconds: u64) -> Instant {
        Instant::now() + Duration::from_millis(milliseconds)
    }

    #[test]
    fn an_unwritable_cache_and_a_taken_lock_do_not_stop_a_sync() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("file"), "x").unwrap();
        let blocked = Cache::new(&t.path().join("file"), Path::new("/code"));
        blocked.record("d".into(), Vec::new(), "b".into(), None);
        let turn = blocked.turn(within(5000));
        assert!(!turn.waited && !turn.gave_up());
        turn.ended(SystemTime::now(), &Ok(()));
        assert_eq!(turn.outcome_since(SystemTime::UNIX_EPOCH), None);

        let cache = Cache::new(t.path(), Path::new("/code"));
        let first = cache.turn(within(0));
        assert!(first.lock.is_some());
        let second = cache.turn(within(120));
        assert!(second.waited && second.gave_up());
        drop(first);
        // A process another test starts at this moment holds a copy of the file until it
        // runs its program, so the lock may be free only a little later.
        assert!(!cache.turn(within(60_000)).gave_up());
    }

    #[test]
    fn those_who_waited_take_the_outcome_that_answers_them() {
        let t = tempfile::tempdir().unwrap();
        let cache = Cache::new(t.path(), Path::new("/code"));
        let last = || cache.turn(within(60_000));
        assert_eq!(last().outcome_since(SystemTime::UNIX_EPOCH), None);
        let second = Duration::from_secs(1);
        let now = SystemTime::now();
        let (before, later) = (now - second, now + 3600 * second);
        last().ended(now, &Ok(()));
        assert_eq!(last().outcome_since(before), Some(Ok(())));
        // Files changed after the sync began may be missing from it.
        assert_eq!(last().outcome_since(now + second / 1000), None);
        let failure = Err("a synthetic reason, longer than the text it replaces".to_string());
        last().ended(before, &failure);
        assert_eq!(last().outcome_since(now), Some(failure));
        assert_eq!(last().outcome_since(later), None, "an old failure");
        // Written before the clock was set back.
        let ahead = serde_json::json!({"began": later, "ended": later, "outcome": {"Ok": null}});
        fs::write(&cache.lock, ahead.to_string()).unwrap();
        assert_eq!(last().outcome_since(now), None, "{ahead}");
        last().ended(now, &Ok(()));
        assert_eq!(last().outcome_since(before), Some(Ok(())));
        fs::write(&cache.lock, "{").unwrap();
        assert_eq!(last().outcome_since(before), None);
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
