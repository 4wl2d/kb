//! Which KB checkout an invocation belongs to.
//!
//! `--root <dir>`, else `$KB_ROOT`, else the nearest directory from the current directory
//! upwards (then from `--host <dir>` upwards) that either is a KB checkout (has
//! `core/release.toml`) or mounts one at `.kb` (has `.kb/core/release.toml`, the
//! conventional submodule path). A linked work tree that lies inside another checkout ends
//! the search: it is a checkout of its own, whose `.kb` may be at another revision or not
//! be there at all, so the KB of the enclosing checkout is never used for it silently.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::{ErrorCode, KbError};
use crate::git::local::{self, Found};
use crate::versions::MANIFEST_PATH;

/// Conventional host-relative path of a mounted KB checkout.
pub const MOUNT: &str = ".kb";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootSource {
    /// `--root`.
    Flag,
    /// `$KB_ROOT`.
    Env,
    /// A directory at or above the start that is a KB checkout.
    Checkout,
    /// `.kb` in a directory at or above the start.
    Mount,
}

impl RootSource {
    pub fn as_str(self) -> &'static str {
        match self {
            RootSource::Flag => "--root",
            RootSource::Env => "KB_ROOT",
            RootSource::Checkout => "checkout",
            RootSource::Mount => "mount",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Root {
    /// Absolute, not canonicalized.
    pub dir: PathBuf,
    pub source: RootSource,
}

impl Root {
    /// Whether the directory holds an engine manifest.
    pub fn has_manifest(&self) -> bool {
        self.dir.join(MANIFEST_PATH).is_file()
    }
}

/// `$KB_ROOT` when set and non-empty.
pub fn env_root() -> Option<OsString> {
    std::env::var_os("KB_ROOT").filter(|v| !v.is_empty())
}

/// Find the KB root. `flag` is `--root`, `env` is [`env_root`], `start` is `--host`, searched
/// when nothing is found from the current directory.
pub fn find(
    cwd: &Path,
    flag: Option<&Path>,
    env: Option<&Path>,
    start: Option<&Path>,
) -> Option<Root> {
    if let Some(dir) = flag {
        return Some(Root {
            dir: absolutize(cwd, dir),
            source: RootSource::Flag,
        });
    }
    if let Some(dir) = env {
        return Some(Root {
            dir: absolutize(cwd, dir),
            source: RootSource::Env,
        });
    }
    let host = start.map(|s| absolutize(cwd, s));
    [Some(cwd), host.as_deref()]
        .into_iter()
        .flatten()
        .find_map(|start| nearest(start).ok().flatten())
}

/// The error for an invocation without a KB checkout ([`find`] returned `None`).
pub fn not_found(cwd: &Path, start: Option<&Path>) -> KbError {
    let host = start.map(|s| absolutize(cwd, s));
    let outside = [Some(cwd), host.as_deref()]
        .into_iter()
        .flatten()
        .find_map(|start| nearest(start).err());
    if let Some(o) = outside {
        return KbError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "the linked work tree {} has no KB checkout of its own; the one of the enclosing checkout, {}, is not used for it",
                o.work_tree.display(),
                o.enclosing.display()
            ),
        )
        .with_hint(format!(
            "mount the KB in the work tree as well (a submodule: `git -C {} submodule update --init -- {MOUNT}`), or name a KB checkout with --root <dir> or KB_ROOT",
            o.work_tree.display()
        ));
    }
    KbError::new(
        ErrorCode::ConfigInvalid,
        format!(
            "no KB checkout here: neither {} nor a directory above it has {MANIFEST_PATH} or {MOUNT}/{MANIFEST_PATH}",
            cwd.display()
        ),
    )
    .with_hint("run kb inside a KB checkout or a host repository that mounts one at .kb, or pass --root <dir>")
}

/// A KB checkout above the linked work tree the search started in.
#[derive(Debug)]
struct Outside {
    work_tree: PathBuf,
    enclosing: PathBuf,
}

/// The nearest directory at or above `start` that is a KB checkout or mounts one at `.kb`,
/// but not beyond a linked work tree nested in another checkout.
fn nearest(start: &Path) -> Result<Option<Root>, Outside> {
    for dir in start.ancestors() {
        let (root, source) = if dir.join(MANIFEST_PATH).is_file() {
            (dir.to_path_buf(), RootSource::Checkout)
        } else if dir.join(MOUNT).join(MANIFEST_PATH).is_file() {
            (dir.join(MOUNT), RootSource::Mount)
        } else {
            continue;
        };
        if dir != start
            && let Some(work_tree) = nested_work_tree(start)
            && crate::util::canonicalize(dir)
                .is_ok_and(|d| d != work_tree && work_tree.starts_with(d))
        {
            return Err(Outside {
                work_tree,
                enclosing: root,
            });
        }
        return Ok(Some(Root { dir: root, source }));
    }
    Ok(None)
}

/// The top of the linked work tree (`git worktree add`) that holds `start`, when it lies
/// inside another work tree. `None` also when that takes a Git process to tell.
fn nested_work_tree(start: &Path) -> Option<PathBuf> {
    let Found::WorkTree(tree) = local::discover(start) else {
        return None;
    };
    (tree.git_dir != tree.common_dir
        && matches!(local::discover(tree.top.parent()?), Found::WorkTree(_)))
    .then_some(tree.top)
}

pub fn absolutize(cwd: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(dir: &Path) {
        std::fs::create_dir_all(dir.join("core")).unwrap();
        std::fs::write(dir.join(MANIFEST_PATH), "manifest = 1\n").unwrap();
    }

    #[test]
    fn nearest_checkout_or_mount_wins() {
        let t = tempfile::tempdir().unwrap();
        let host = t.path().join("host");
        let deep = host.join("app/src");
        std::fs::create_dir_all(&deep).unwrap();
        assert!(find(&deep, None, None, None).is_none_or(|r| !r.dir.starts_with(&host)));
        checkout(&host.join(".kb"));
        let r = find(&deep, None, None, None).unwrap();
        assert_eq!(r.dir, host.join(".kb"));
        assert_eq!(r.source, RootSource::Mount);
        // Inside the mounted checkout, the checkout itself is nearest.
        let inside = host.join(".kb/core");
        let r = find(&inside, None, None, None).unwrap();
        assert_eq!(r.dir, host.join(".kb"));
        assert_eq!(r.source, RootSource::Checkout);
        // Without a checkout above the current directory, --host is searched; --root wins.
        let other = t.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(
            find(&other, None, None, Some(&deep)).unwrap().dir,
            host.join(".kb")
        );
        let r = find(&deep, Some(Path::new("rel")), Some(Path::new("env")), None).unwrap();
        assert_eq!((r.dir, r.source), (deep.join("rel"), RootSource::Flag));
    }
}
