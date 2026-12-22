//! The full output of a project command (`kb run`, `kb check`) in a local file, so that a
//! bounded answer can leave lines out without the command having to run again. The files
//! are private to the user, never part of review, and only the newest are kept. A log that
//! cannot be written never fails the command: [`RunLog::problem`] says what went wrong.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Directory of the logs below the cache directory.
pub const DIR: &str = "runs";
/// Logs that stay after a new one is created, itself included, and besides those of kb
/// processes that still run.
const KEEP: usize = 30;
/// Bytes one log may take.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes of an unfinished line held back so that lines of the two streams do not mix.
const PARTIAL: usize = 64 * 1024;

/// One log, created with its first byte.
#[derive(Debug)]
pub struct RunLog {
    dir: PathBuf,
    name: String,
    file: Option<File>,
    path: Option<PathBuf>,
    problem: Option<String>,
    written: u64,
    max: u64,
    partial: [Vec<u8>; 2],
}

impl RunLog {
    /// A log named after `name` (a registry tool id) in `<cache_dir>/runs`.
    pub fn new(cache_dir: &Path, name: &str) -> RunLog {
        RunLog {
            dir: cache_dir.join(DIR),
            name: name.to_string(),
            file: None,
            path: None,
            problem: None,
            written: 0,
            max: MAX_BYTES,
            partial: [Vec::new(), Vec::new()],
        }
    }

    /// The file, once something was written to it.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Why the log does not hold the whole output.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Append what `stream` (0: stdout, 1: stderr) printed. Whole lines are written as they
    /// arrive.
    pub fn write(&mut self, stream: usize, bytes: &[u8]) {
        let partial = &mut self.partial[stream];
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        partial.extend_from_slice(&bytes[..whole]);
        if whole > 0 || partial.len() + bytes.len() > PARTIAL {
            let lines = std::mem::take(partial);
            self.append(&lines);
        }
        self.partial[stream].extend_from_slice(&bytes[whole..]);
    }

    /// Write the unfinished last lines of both streams. A log that somebody deleted in the
    /// meantime is a problem and no longer has a path.
    pub fn finish(&mut self) {
        for stream in 0..2 {
            let mut rest = std::mem::take(&mut self.partial[stream]);
            if !rest.is_empty() {
                rest.push(b'\n');
                self.append(&rest);
            }
        }
        if self.path.as_ref().is_some_and(|path| !path.exists()) {
            self.path = None;
            self.problem =
                Some("the full output is not saved: its log was deleted meanwhile".into());
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        if self.problem.is_some() || bytes.is_empty() {
            return;
        }
        let room = usize::try_from(self.max - self.written).unwrap_or(usize::MAX);
        let kept = &bytes[..bytes.len().min(room)];
        if let Err(e) = self.open().and_then(|mut file| file.write_all(kept)) {
            self.problem = Some(format!("the full output is not saved: {e}"));
            return;
        }
        self.written += kept.len() as u64;
        if kept.len() < bytes.len() {
            self.problem = Some(format!(
                "the log holds the first {} MiB of the output",
                self.max.div_ceil(1024 * 1024)
            ));
        }
    }

    fn open(&mut self) -> std::io::Result<&File> {
        if self.file.is_none() {
            create_private_dir(&self.dir)?;
            static FIRST: OnceLock<u128> = OnceLock::new();
            remove_old(&self.dir, *FIRST.get_or_init(milliseconds));
            let (file, path) = create(&self.dir, &self.name)?;
            self.file = Some(file);
            self.path = Some(path);
        }
        Ok(self.file.as_ref().expect("opened above"))
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(cache) = dir.parent() {
        fs::create_dir_all(cache)?;
    }
    let mut builder = fs::DirBuilder::new();
    // Another run may create it first.
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Create a file no other run has: its name starts with the time, then the process id.
fn create(dir: &Path, name: &str) -> std::io::Result<(File, PathBuf)> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let started = milliseconds();
    let mut attempt = 0;
    loop {
        let path = dir.join(format!(
            "{started:013}-{}-{attempt}-{name}.log",
            std::process::id()
        ));
        match options.open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 1000 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Make room for a new log: remove those written to longest ago, but none of a kb process
/// that still runs. A command can be silent for long, and the answer that names the log is
/// printed last. `first` is the time of this process's first log: an older one with its id
/// is of a former process, as in a container that gives every kb the same id.
fn remove_old(dir: &Path, first: u128) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    logs.sort();
    for (_, path) in logs.iter().take((logs.len() + 1).saturating_sub(KEEP)) {
        let in_use = |(time, id)| {
            (id != std::process::id() || time >= first) && crate::process::is_running(id)
        };
        if !writer(path).is_some_and(in_use) {
            let _ = fs::remove_file(path);
        }
    }
}

/// When the log was started and the id of the kb process that wrote it, from the name
/// [`create`] gave it.
fn writer(path: &Path) -> Option<(u128, u32)> {
    let mut name = path.file_name()?.to_str()?.split('-');
    Some((name.next()?.parse().ok()?, name.next()?.parse().ok()?))
}

/// The time as log names have it.
fn milliseconds() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_lines_of_both_streams_share_one_private_file() {
        let cache = tempfile::tempdir().unwrap();
        let mut log = RunLog::new(cache.path(), "build");
        assert_eq!(log.path(), None, "nothing printed, no file");
        log.write(0, b"out one\nout ");
        log.write(1, b"err one\n");
        log.write(0, b"two\nunfinished");
        log.write(1, b"last");
        log.finish();
        let path = log.path().unwrap().to_path_buf();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "out one\nerr one\nout two\nunfinished\nlast\n"
        );
        assert_eq!(log.problem(), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
    }

    fn logs(cache: &Path) -> Vec<PathBuf> {
        let entries = fs::read_dir(cache.join(DIR)).unwrap();
        let mut paths: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
        paths.sort();
        paths
    }

    #[test]
    fn only_the_newest_logs_of_ended_processes_stay() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join(DIR);
        create_private_dir(&dir).unwrap();
        // No process has the first id; the second is that of this process, but the time in
        // the name is long before its start.
        let ids = [u32::MAX, std::process::id()];
        let ended = |i: usize| dir.join(format!("{i:013}-{}-0-build.log", ids[i % 2]));
        for i in 0..KEEP + 5 {
            fs::write(ended(i), "").unwrap();
        }
        let mut log = RunLog::new(cache.path(), "build");
        log.write(0, b"line\n");
        let left = logs(cache.path());
        assert_eq!(left.len(), KEEP);
        assert!(!left.contains(&ended(5)) && left.contains(&ended(6)));
        assert!(left.contains(&log.path().unwrap().to_path_buf()));
    }

    #[test]
    fn a_running_process_keeps_all_its_logs_under_names_of_their_own() {
        let cache = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..KEEP + 5 {
            let mut log = RunLog::new(cache.path(), "build");
            log.write(0, format!("{i}\n").as_bytes());
            log.finish();
            paths.push(log.path().unwrap().to_path_buf());
        }
        paths.sort();
        assert_eq!(paths, logs(cache.path()));
        paths.dedup();
        assert_eq!(paths.len(), KEEP + 5);
    }

    // On Windows an open file may keep its name until it is closed.
    #[cfg(unix)]
    #[test]
    fn a_log_that_was_deleted_has_no_path() {
        let cache = tempfile::tempdir().unwrap();
        let mut log = RunLog::new(cache.path(), "build");
        log.write(0, b"line\n");
        fs::remove_file(log.path().unwrap()).unwrap();
        log.finish();
        assert_eq!(log.path(), None);
        assert!(log.problem().unwrap().contains("deleted meanwhile"));
    }

    #[test]
    fn a_full_or_unwritable_log_is_reported_and_harmless() {
        let cache = tempfile::tempdir().unwrap();
        let mut log = RunLog::new(cache.path(), "build");
        log.max = 10;
        log.write(0, b"12345\n");
        log.write(0, b"6789012345\n");
        log.write(0, b"more\n");
        log.finish();
        assert_eq!(
            fs::read_to_string(log.path().unwrap()).unwrap(),
            "12345\n6789"
        );
        assert!(log.problem().unwrap().contains("the first 1 MiB"));

        let blocked = cache.path().join("file");
        fs::write(&blocked, "not a directory").unwrap();
        let mut log = RunLog::new(&blocked, "build");
        log.write(0, b"line\n");
        log.finish();
        assert_eq!(log.path(), None);
        assert!(log.problem().unwrap().contains("not saved"));
    }
}
