//! Facts about a work tree read from the repository's own files instead of from a `git`
//! process: where it starts, its Git directories and the commit `HEAD` names. Every kb
//! command needs them, and five short-lived Git processes cost more than the rest of a
//! `kb read`.
//!
//! Only the common layouts are answered: a `.git` directory, and a linked work tree. For
//! everything else ([`Found::Unsure`]: `core.worktree`, submodules, bare repositories,
//! config includes, unknown extensions, another owner, a mount point on the way up, any
//! file that does not read as expected, and every platform but Unix) the caller asks Git,
//! whose answer is the reference.

use std::path::{Path, PathBuf};

/// A work tree whose repository has nothing special about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkTree {
    /// Physical path of the work tree root.
    pub top: PathBuf,
    /// Git directory of this work tree (`.git/worktrees/<name>` of a linked one).
    pub git_dir: PathBuf,
    /// Git directory shared by all work trees of the repository.
    pub common_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    WorkTree(WorkTree),
    /// No directory from here upwards belongs to a repository.
    Outside,
    /// Ask Git.
    Unsure,
}

#[cfg(not(unix))]
pub fn discover(_path: &Path) -> Found {
    Found::Unsure
}

/// Find the work tree that holds the directory `path`, as `git -C <path> rev-parse` does.
#[cfg(unix)]
pub fn discover(path: &Path) -> Found {
    use std::os::unix::fs::MetadataExt;

    let Ok(start) = path.canonicalize() else {
        return Found::Unsure;
    };
    let Ok(meta) = start.metadata() else {
        return Found::Unsure;
    };
    if !meta.is_dir() {
        return Found::Unsure;
    }
    for dir in start.ancestors() {
        // Git does not cross a file system boundary unless told to.
        if dir.metadata().map(|m| m.dev()).ok() != Some(meta.dev()) {
            return Found::Unsure;
        }
        match dir.join(".git").symlink_metadata() {
            Ok(entry) => {
                return work_tree(dir, &entry).map_or(Found::Unsure, Found::WorkTree);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Found::Unsure,
        }
        // Inside a Git directory, or a bare repository.
        if dir.join("HEAD").exists() && dir.join("objects").is_dir() {
            return Found::Unsure;
        }
    }
    Found::Outside
}

#[cfg(unix)]
fn work_tree(top: &Path, entry: &std::fs::Metadata) -> Option<WorkTree> {
    use std::os::unix::fs::MetadataExt;

    let dot_git = top.join(".git");
    let git_dir = if entry.is_dir() {
        dot_git
    } else if entry.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        top.join(text.strip_prefix("gitdir: ")?.trim_end_matches('\n'))
            .canonicalize()
            .ok()?
    } else {
        return None;
    };
    let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => git_dir
            .join(text.trim_end_matches('\n'))
            .canonicalize()
            .ok()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
        Err(_) => return None,
    };
    // Git refuses a repository of another user unless `safe.directory` allows it.
    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    let owned = |path: &Path| path.metadata().is_ok_and(|m| m.uid() == user);
    if entry.uid() != user || !owned(top) || !owned(&git_dir) {
        return None;
    }
    if !common_dir.join("objects").is_dir() || !common_dir.join("refs").is_dir() {
        return None;
    }
    head_target(&git_dir)?;
    let worktree_config = plain_config(&common_dir.join("config"))?;
    if worktree_config && git_dir.join("config.worktree").exists() {
        plain_config(&git_dir.join("config.worktree"))?;
    }
    Some(WorkTree {
        top: top.to_path_buf(),
        git_dir,
        common_dir,
    })
}

/// `Some(<extensions.worktreeConfig is present>)` when the configuration file holds nothing
/// that moves the work tree or changes how the repository is stored.
#[cfg(unix)]
fn plain_config(path: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut section = String::new();
    let mut worktree_config = false;
    for line in text.lines() {
        let mut line = line.trim();
        if line.ends_with('\\') {
            return None;
        }
        if let Some(rest) = line.strip_prefix('[') {
            // A `]` inside a quoted subsection name is not worth a parser.
            let (name, after) = rest.split_once(']')?;
            if after.contains(']') && name.contains('"') {
                return None;
            }
            section = name
                .split([' ', '\t', '.', '"'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(section.as_str(), "include" | "includeif") {
                return None;
            }
            line = after.trim();
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => (line, "true"),
        };
        match (section.as_str(), key.to_ascii_lowercase().as_str()) {
            ("core", "worktree") => return None,
            ("core", "bare") if !value.eq_ignore_ascii_case("false") => return None,
            ("core", "repositoryformatversion") if !matches!(value, "0" | "1") => return None,
            ("extensions", "worktreeconfig") => worktree_config = true,
            ("extensions", "objectformat" | "partialclone" | "preciousobjects" | "noop") => {}
            ("extensions", _) => return None,
            _ => {}
        }
    }
    Some(worktree_config)
}

/// What `HEAD` holds.
#[cfg(unix)]
enum Head {
    Commit(String),
    Branch(String),
}

#[cfg(unix)]
fn head_target(git_dir: &Path) -> Option<Head> {
    let text = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let text = text.trim_end();
    if is_oid(text) {
        return Some(Head::Commit(text.to_string()));
    }
    let name = text.strip_prefix("ref:")?.trim_start();
    // Other refs may belong to one work tree only.
    (name.starts_with("refs/heads/") && !name.split('/').any(|s| s.is_empty() || s == ".."))
        .then(|| Head::Branch(name.to_string()))
}

#[cfg(unix)]
fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl WorkTree {
    /// The commit `HEAD` names; `Some(None)` on a branch without commits, `None` to ask Git.
    #[cfg(unix)]
    pub fn head(&self) -> Option<Option<String>> {
        let name = match head_target(&self.git_dir)? {
            Head::Commit(oid) => return Some(Some(oid)),
            Head::Branch(name) => name,
        };
        // A ref being packed is written to `packed-refs` before its own file goes away.
        if let Ok(text) = std::fs::read_to_string(self.common_dir.join(&name)) {
            let oid = text.trim_end();
            return is_oid(oid).then(|| Some(oid.to_string()));
        }
        match std::fs::read_to_string(self.common_dir.join("packed-refs")) {
            Ok(packed) => Some(packed.lines().find_map(|line| {
                let (oid, packed_name) = line.split_once(' ')?;
                (packed_name == name && is_oid(oid)).then(|| oid.to_string())
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        }
    }

    #[cfg(not(unix))]
    pub fn head(&self) -> Option<Option<String>> {
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .env("HOME", "/nonexistent")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Git's own answer for `dir`, in the shape of a [`WorkTree`].
    fn reference(dir: &Path) -> (WorkTree, Option<String>) {
        let out = git(
            dir,
            &[
                "rev-parse",
                "--show-toplevel",
                "--absolute-git-dir",
                "--path-format=absolute",
                "--git-common-dir",
            ],
        );
        let path = |line: &str| Path::new(line).canonicalize().unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let head = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
            .output()
            .unwrap();
        let head = String::from_utf8(head.stdout).unwrap().trim().to_string();
        (
            WorkTree {
                top: path(lines[0]),
                git_dir: path(lines[1]),
                common_dir: path(lines[2]),
            },
            (!head.is_empty()).then_some(head),
        )
    }

    fn agrees(dir: &Path) {
        let Found::WorkTree(found) = discover(dir) else {
            panic!("{} was not answered: {:?}", dir.display(), discover(dir));
        };
        let (expected, head) = reference(dir);
        assert_eq!(found, expected);
        assert_eq!(found.head(), Some(head));
    }

    fn repository(dir: &Path) {
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a/f"), "x").unwrap();
    }

    #[test]
    fn agrees_with_git_on_ordinary_and_linked_work_trees() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        repository(&repo);
        agrees(&repo); // no commit yet
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        agrees(&repo);
        agrees(&repo.join("a/b"));
        let linked = t.path().join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "topic/x",
                linked.to_str().unwrap(),
            ],
        );
        agrees(&linked.join("a"));
        git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        git(
            &linked,
            &["config", "--worktree", "core.sparseCheckout", "false"],
        );
        agrees(&linked);
        git(&repo, &["pack-refs", "--all"]);
        assert!(!repo.join(".git/refs/heads/main").exists());
        agrees(&repo);
        agrees(&linked);
        git(&repo, &["checkout", "-q", "--detach"]);
        agrees(&repo);
        // A link to the work tree is answered with its physical path, as Git does.
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        agrees(&link);
    }

    #[test]
    fn leaves_unusual_repositories_to_git() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        repository(&repo);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        assert_eq!(discover(&repo.join(".git")), Found::Unsure);
        assert_eq!(discover(&repo.join(".git/refs")), Found::Unsure);
        assert_eq!(discover(&repo.join("missing")), Found::Unsure);
        let bare = t.path().join("bare");
        git(
            t.path(),
            &[
                "clone",
                "-q",
                "--bare",
                repo.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        assert_eq!(discover(&bare), Found::Unsure);

        let host = t.path().join("host");
        repository(&host);
        git(
            &host,
            &["submodule", "add", "-q", repo.to_str().unwrap(), "sub"],
        );
        assert_eq!(discover(&host.join("sub")), Found::Unsure);
        agrees(&host);

        for text in [
            "[core]\n\tworktree = ../a\n",
            "[core] bare = true\n",
            "[core]\n\tbare\n",
            "[include]\n\tpath = x\n",
            "[includeIf \"gitdir:/x\"]\n\tpath = x\n",
            "[extensions]\n\trefStorage = reftable\n",
            "[core]\n\trepositoryFormatVersion = 2\n",
        ] {
            std::fs::write(repo.join(".git/config"), text).unwrap();
            assert_eq!(discover(&repo), Found::Unsure, "{text}");
        }
        // An empty `.git` is not a repository: Git looks further up.
        let empty = host.join("a/empty");
        std::fs::create_dir_all(empty.join(".git")).unwrap();
        assert_eq!(discover(&empty), Found::Unsure);
    }

    #[test]
    fn no_repository_up_to_the_root_is_outside() {
        let t = tempfile::tempdir().unwrap();
        // The temporary directory itself may lie on another file system than `/`.
        assert!(matches!(
            discover(t.path()),
            Found::Outside | Found::Unsure
        ));
    }
}
