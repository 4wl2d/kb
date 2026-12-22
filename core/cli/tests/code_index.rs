//! How a lookup uses the live CodeGraph index: when it syncs first, when it may skip that,
//! what happens while another process holds the index, and what `kb tools` says about it.
//! A shell script stands in for CodeGraph and records its calls (synthetic answers,
//! labeled). It is a POSIX script, so these tests run on Unix only; the unit tests of the
//! adapter also run on Windows.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Sandbox, json, stderr, stdout, write};
use serde_json::Value;

/// `sync` appends to the database like a real one that found work, runs the hook of a test
/// and fails as long as `held` has lines. `status` runs `git status` like the real one, which
/// rewrites the Git index unless Git is told not to.
const FAKE_CODEGRAPH: &str = r#"#!/bin/sh
# SYNTHETIC stand-in for CodeGraph: prints labeled fixture JSON.
d=$(dirname "$0")
echo "$*" >> "$d/calls.log"
case "$1" in
  status)
    git -C "$2" status --porcelain > /dev/null 2>&1
    if [ -f "$d/status.json" ]; then cat "$d/status.json"
    elif [ -s "$2/.codegraph/codegraph.db" ]; then
      echo '{"initialized": true, "version": "1.6.2", "projectPath": "'"$2"'", "pendingChanges": {"added": 0, "modified": 0, "removed": 0}, "worktreeMismatch": null, "index": {"state": "complete", "pendingRefs": 0}}'
    else echo '{"initialized": false, "version": "1.6.2", "projectPath": "'"$2"'"}'
    fi ;;
  sync)
    if [ -s "$d/held" ]; then
      sed 1d "$d/held" > "$d/held.next"; mv "$d/held.next" "$d/held"
      echo "x Failed to sync: Sync could not acquire the file lock; retry when the index is available." >&2
      exit 1
    fi
    if [ -f "$d/sync-hook" ]; then . "$d/sync-hook"; fi
    echo synced >> "$2/.codegraph/codegraph.db" ;;
  query|callers|impact) cat "$d/$1.json" ;;
  *) echo "unexpected call" >&2; exit 2 ;;
esac
"#;

const QUERY: &str = r#"[{"node": {"name": "refresh", "qualifiedName": "Client::refresh", "kind": "method", "filePath": "src/client.rs", "startLine": 1, "endLine": 1}}]"#;

const TOOLS: &str = r#"schema = 1
[[tool]]
id = "codegraph"
adapter = "codegraph"
program = "{kb}/fake/codegraph"
[[tool]]
id = "git-grep"
adapter = "git-grep"
"#;

/// Maintenance capabilities of the same program, found through another path; the first two
/// keep an index of the KB itself.
const MAINTENANCE: &str = r#"[[tool]]
id = "kb-index-create"
adapter = "exec"
program = "{kb}/fake/link/codegraph"
args = ["init", "--yes", "{kb}"]
capabilities = ["kb-index-create"]
version_args = []
[[tool]]
id = "kb-index-refresh"
adapter = "exec"
program = "{kb}/fake/link/codegraph"
args = ["sync", "{kb}"]
capabilities = ["kb-index-refresh"]
version_args = []
[[tool]]
id = "index-create"
adapter = "exec"
program = "{kb}/fake/link/codegraph"
args = ["init", "--yes", "{root}"]
capabilities = ["index-create"]
version_args = []
[[tool]]
id = "index-refresh"
adapter = "exec"
program = "{kb}/fake/link/codegraph"
args = ["sync", "{root}"]
capabilities = ["index-refresh"]
version_args = []
[[tool]]
id = "other"
adapter = "exec"
program = "sh"
args = ["init"]
capabilities = ["other-init"]
version_args = []
"#;

const FULL: [&str; 3] = ["sync", "status", "query"];
const QUICK: [&str; 1] = ["query"];

/// A KB with the stand-in and an indexed host repository.
struct World {
    sb: Sandbox,
    kb: PathBuf,
    host: PathBuf,
}

fn executable(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    write(path, text);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl World {
    fn new(tools: &str) -> World {
        let sb = Sandbox::new();
        let kb = sb.path().join("kb");
        common::write_min_project(&kb);
        write(&kb.join("project/tools.toml"), tools);
        let fake = kb.join("fake");
        executable(&fake.join("codegraph"), FAKE_CODEGRAPH);
        std::os::unix::fs::symlink(".", fake.join("link")).unwrap();
        write(&fake.join("query.json"), QUERY);
        let host = sb.path().join("host");
        sb.init_repo(&host);
        write(&host.join("src/client.rs"), "fn refresh() {}\n");
        write(&host.join("src/other.rs"), "fn other() {}\n");
        write(&host.join(".codegraph/.gitignore"), "*\n!.gitignore\n");
        write(&host.join(".codegraph/codegraph.db"), "synthetic index\n");
        sb.commit_all(&host, "host");
        World { sb, kb, host }
    }

    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut all = vec![
            "--root",
            self.kb.to_str().unwrap(),
            "--host",
            self.host.to_str().unwrap(),
        ];
        all.extend_from_slice(args);
        self.sb.kb(&self.host, &all, envs)
    }

    fn result(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        json(&self.run(&all, &[]))["result"].take()
    }

    fn fake(&self, name: &str) -> PathBuf {
        self.kb.join("fake").join(name)
    }

    /// The command lines the stand-in got since the last call of this function.
    fn command_lines(&self) -> Vec<String> {
        let log = fs::read_to_string(self.fake("calls.log")).unwrap_or_default();
        let _ = fs::remove_file(self.fake("calls.log"));
        log.lines().map(String::from).collect()
    }

    /// Their first words.
    fn calls(&self) -> Vec<String> {
        self.command_lines()
            .iter()
            .map(|line| line.split(' ').next().unwrap().to_string())
            .collect()
    }

    /// Look the symbol up and return the calls that took.
    fn lookup(&self) -> Vec<String> {
        let answer = self.result(&["sym", "refresh"]);
        assert_eq!(answer["sources"][0]["id"], "codegraph", "{answer:#}");
        assert_eq!(answer["sources"][0]["version"], "codegraph 1.6.2");
        assert_eq!(
            answer["sources"][0]["state"], "index synced, complete",
            "{answer:#}"
        );
        self.calls()
    }

    /// Look the symbol up `count` times at once.
    fn parallel(&self, count: usize) -> Vec<Value> {
        std::thread::scope(|scope| {
            let lookups: Vec<_> = (0..count)
                .map(|_| scope.spawn(|| self.result(&["sym", "refresh"])))
                .collect();
            lookups.into_iter().map(|l| l.join().unwrap()).collect()
        })
    }

    fn git(&self, args: &[&str]) {
        self.sb.git(&self.host, args);
    }

    fn edit(&self, file: &str, text: &str) {
        write(&self.host.join(file), text);
    }
}

#[test]
fn an_unchanged_checkout_is_queried_without_another_sync() {
    let w = World::new(TOOLS);
    let first = w.run(&["sym", "refresh"], &[]);
    assert_eq!(w.calls(), FULL);
    let second = w.run(&["sym", "refresh"], &[]);
    assert_eq!(w.calls(), QUICK);
    assert_eq!(
        stdout(&first),
        stdout(&second),
        "equal inputs, equal answers"
    );
    assert!(
        stdout(&first).starts_with("kb sym refresh · codegraph 1.6.2 (index synced, complete)\n"),
        "{}",
        stdout(&first)
    );
    // Every lookup shares the record, wherever the cache is.
    write(&w.fake("callers.json"), r#"{"targets": []}"#);
    w.run(&["callers", "refresh"], &[]);
    assert_eq!(w.calls()[0], "callers");
    let cache = w.sb.path().join("elsewhere");
    let cache = [("KB_CACHE_DIR", cache.to_str().unwrap())];
    w.run(&["sym", "refresh"], &cache);
    assert_eq!(w.calls(), FULL);
    w.run(&["sym", "refresh"], &cache);
    assert_eq!(w.calls(), QUICK);
}

#[test]
fn every_change_a_sync_would_see_brings_one() {
    let w = World::new(TOOLS);
    assert_eq!(w.lookup(), FULL);
    let changes: [(&str, &dyn Fn()); 16] = [
        ("edit", &|| w.edit("src/client.rs", "fn refresh() { }\n")),
        ("second edit of the same size", &|| {
            w.edit("src/client.rs", "fn refresh() {  }\n");
            assert_eq!(w.lookup(), FULL);
            w.edit("src/client.rs", "fn refresh() { ; }\n");
        }),
        ("new file", &|| w.edit("src/new.rs", "fn fresh() {}\n")),
        ("deletion", &|| {
            fs::remove_file(w.host.join("src/other.rs")).unwrap();
        }),
        ("commit", &|| {
            w.sb.commit_all(&w.host, "change");
        }),
        ("branch switch", &|| {
            w.git(&["switch", "-q", "-c", "side", "HEAD~1"]);
        }),
        ("switch back", &|| w.git(&["switch", "-q", "main"])),
        ("new codegraph.json", &|| {
            w.edit("codegraph.json", r#"{"exclude": ["src/new.rs"]}"#);
        }),
        ("changed codegraph.json", &|| {
            w.edit("codegraph.json", r#"{"exclude": []}"#);
        }),
        ("ignore file", &|| w.edit(".gitignore", "*.tmp\n")),
        ("local ignore file", &|| {
            w.edit(".git/info/exclude", "*.local\n");
        }),
        ("replaced database", &|| {
            let db = w.host.join(".codegraph/codegraph.db");
            let copy = w.host.join(".codegraph/copy");
            fs::copy(&db, &copy).unwrap();
            fs::rename(copy, db).unwrap();
        }),
        ("staged file", &|| w.git(&["add", "codegraph.json"])),
        ("replaced program", &|| {
            executable(&w.fake("codegraph"), &format!("{FAKE_CODEGRAPH}\n"));
        }),
        ("lost record", &|| {
            let cache = w.kb.join(".cache/codegraph");
            for file in fs::read_dir(cache).unwrap() {
                write(&file.unwrap().path(), "{}");
            }
        }),
        ("rewritten commit", &|| {
            w.git(&["commit", "-q", "--amend", "-m", "another message"]);
        }),
    ];
    for (change, make) in changes {
        make();
        assert_eq!(w.lookup(), FULL, "{change}");
        assert_eq!(w.lookup(), QUICK, "after: {change}");
    }
}

#[test]
fn what_git_does_not_list_is_synced_every_time() {
    let w = World::new(TOOLS);
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), QUICK);
    // A repository inside the checkout: its contents are not in the listing.
    let inner = w.host.join("vendor/inner");
    w.sb.init_repo(&inner);
    write(&inner.join("lib.rs"), "fn inner() {}\n");
    w.sb.commit_all(&inner, "inner");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL);
    fs::rename(&inner, w.sb.path().join("moved")).unwrap();
    assert_eq!(w.lookup(), FULL, "the syncs in between changed the index");
    assert_eq!(w.lookup(), QUICK);
    // `include` indexes ignored files.
    w.edit("codegraph.json", r#"{"includeIgnored": ["build/"]}"#);
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL);
    fs::remove_file(w.host.join("codegraph.json")).unwrap();
    // A file Git was told not to look at.
    w.git(&["update-index", "--assume-unchanged", "src/other.rs"]);
    w.edit("src/other.rs", "fn unseen() {}\n");
    w.edit("src/new.rs", "fn fresh() {}\n");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL);
    // Entries that wait in the write-ahead log of the database.
    w.git(&["update-index", "--no-assume-unchanged", "src/other.rs"]);
    write(&w.host.join(".codegraph/codegraph.db-wal"), "pending");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL);
    fs::remove_file(w.host.join(".codegraph/codegraph.db-wal")).unwrap();
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), QUICK);
}

#[test]
fn what_git_status_does_not_tell_is_seen_in_the_git_index() {
    let w = World::new(TOOLS);
    w.edit("docs/guide.md", "synthetic\n");
    w.sb.commit_all(&w.host, "docs");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), QUICK);
    // Files leave the work tree and come back while `git status` stays empty.
    for (args, present) in [
        (vec!["set", "docs", ".codegraph"], false),
        (vec!["disable"], true),
    ] {
        w.git(&[vec!["sparse-checkout"], args.clone()].concat());
        assert_eq!(w.host.join("src").exists(), present);
        assert_eq!(w.lookup(), FULL, "sparse-checkout {args:?}");
        assert_eq!(w.lookup(), QUICK, "after sparse-checkout {args:?}");
    }
    // An edit of a marked file stays unseen, so nothing is skipped until the mark is gone. A
    // linked work tree has a Git index of its own.
    let linked = w.sb.path().join("linked");
    w.git(&["worktree", "add", "-q", linked.to_str().unwrap()]);
    write(&linked.join(".codegraph/codegraph.db"), "synthetic index\n");
    let main = w.host.clone();
    let mut w = w;
    for host in [main, linked] {
        w.host = host;
        w.lookup();
        for mark in ["assume-unchanged", "skip-worktree"] {
            assert_eq!(w.lookup(), QUICK, "before {mark}");
            w.git(&["update-index", &format!("--{mark}"), "src/other.rs"]);
            assert_eq!(w.lookup(), FULL, "{mark}");
            assert_eq!(w.lookup(), FULL, "{mark}");
            w.git(&["update-index", &format!("--no-{mark}"), "src/other.rs"]);
            assert_eq!(w.lookup(), FULL, "after {mark}");
        }
    }
}

#[test]
fn a_submodule_that_is_filled_emptied_or_changed_brings_a_sync() {
    let w = World::new(TOOLS);
    let library = |name: &str| {
        let dir = w.sb.path().join(name);
        w.sb.init_repo(&dir);
        write(&dir.join("lib.rs"), "fn library() {}\n");
        dir
    };
    let (inner, outer) = (library("inner"), library("outer"));
    w.sb.commit_all(&inner, "inner");
    let add = |dir: &Path, from: &Path, to: &str| {
        w.sb.git(dir, &["submodule", "add", "-q", from.to_str().unwrap(), to]);
        w.sb.commit_all(dir, "submodule");
    };
    add(&outer, &inner, "deep");
    add(&w.host, &outer, "lib");
    let checkout = w.host.join("lib");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), QUICK, "an unchanged submodule");
    for (args, present) in [
        (vec!["deinit", "-q", "-f", "lib"], false),
        (vec!["update", "-q", "--init"], true),
    ] {
        w.git(&[vec!["submodule"], args.clone()].concat());
        assert_eq!(checkout.join("lib.rs").exists(), present);
        assert_eq!(w.lookup(), FULL, "submodule {args:?}");
        assert_eq!(w.lookup(), QUICK, "after submodule {args:?}");
    }
    // The same rules hold inside it.
    let mark = |flag| w.sb.git(&checkout, &["update-index", flag, "lib.rs"]);
    mark("--assume-unchanged");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL);
    mark("--no-assume-unchanged");
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), QUICK);
    // A changed file in it, with a configuration of the user that hides such changes.
    let hide = |set: &[&str]| w.git(&[&["config"], set].concat());
    hide(&["status.showUntrackedFiles", "no"]);
    hide(&["diff.ignoreSubmodules", "all"]);
    assert_eq!(w.lookup(), QUICK);
    for file in ["lib.rs", "new.rs"] {
        write(&checkout.join(file), "fn changed() {}\n");
        assert_eq!(w.lookup(), FULL, "{file}");
        assert_eq!(w.lookup(), FULL, "{file}");
        w.sb.git(&checkout, &["stash", "-q", "--include-untracked"]);
        w.lookup();
        assert_eq!(w.lookup(), QUICK, "without the change of {file}");
    }
    // Its own configuration may hide what changes in a submodule of it.
    w.git(&["submodule", "update", "-q", "--init", "--recursive"]);
    assert!(checkout.join("deep/lib.rs").exists());
    w.sb.git(&checkout, &["config", "submodule.deep.ignore", "all"]);
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL);
}

#[test]
fn a_file_changed_while_the_sync_ran_leaves_no_record() {
    let w = World::new(TOOLS);
    write(
        &w.fake("sync-hook"),
        "echo '// late edit' >> \"$2/src/client.rs\"\nrm \"$d/sync-hook\"\n",
    );
    assert_eq!(w.lookup(), FULL);
    assert_eq!(w.lookup(), FULL, "the first sync may have missed the edit");
    assert_eq!(w.lookup(), QUICK);
}

#[test]
fn an_index_held_by_another_process_is_waited_for() {
    let w = World::new(TOOLS);
    write(&w.fake("held"), "1\n2\n");
    let answer = w.result(&["sym", "refresh"]);
    assert_eq!(answer["sources"][0]["id"], "codegraph", "{answer:#}");
    assert_eq!(answer["notes"], serde_json::json!([]));
    assert_eq!(w.calls(), ["sync", "sync", "sync", "status", "query"]);
    assert_eq!(w.lookup(), QUICK);
}

#[test]
fn parallel_lookups_share_one_sync() {
    let w = World::new(TOOLS);
    write(&w.fake("sync-hook"), "sleep 1\n");
    for answer in w.parallel(4) {
        assert_eq!(answer["sources"][0]["id"], "codegraph", "{answer:#}");
    }
    let calls = w.calls();
    let counts = (count(&calls, "sync"), count(&calls, "query"));
    assert_eq!(counts, (1, 4), "{calls:?}");
}

/// How many of the `calls` are `name`.
fn count(calls: &[String], name: &str) -> usize {
    calls.iter().filter(|call| *call == name).count()
}

#[test]
fn parallel_lookups_share_a_sync_that_leaves_no_record() {
    let w = World::new(TOOLS);
    // With an embedded repository nothing is known without a sync.
    w.sb.init_repo(&w.host.join("vendor/inner"));
    write(&w.fake("sync-hook"), "sleep 2\n");
    for answer in w.parallel(5) {
        assert_eq!(
            answer["sources"][0]["state"], "index synced, complete",
            "{answer:#}"
        );
    }
    // Those who asked while the first sync ran need another one, and one is enough for all.
    let calls = w.calls();
    assert_eq!(count(&calls, "query"), 5, "{calls:?}");
    assert!(count(&calls, "sync") <= 2, "{calls:?}");
}

#[test]
fn parallel_lookups_share_a_failed_sync() {
    // A sync that fails, one that does not end, and an index that stays held: that one is
    // asked for after 0, 0.1, 0.3, 0.7, 1.5 and 2.5 s.
    let failure = "sleep 2\necho 'x Failed to sync: disk full' >&2\nexit 1\n";
    for (hook, held, syncs) in [(failure, 0, 1), ("sleep 30\n", 0, 1), ("", 100, 6)] {
        let tools = TOOLS.replace("/codegraph\"\n", "/codegraph\"\ntimeout_seconds = 3\n");
        let w = World::new(&tools);
        write(&w.fake("sync-hook"), hook);
        write(&w.fake("held"), &"held\n".repeat(held));
        write(
            &w.fake("status.json"),
            r#"{"initialized": true, "pendingChanges": {"modified": 1}, "index": {"state": "complete"}}"#,
        );
        for answer in w.parallel(4) {
            assert_eq!(answer["sources"][0]["id"], "git-grep", "{answer:#}");
            let notes = answer["notes"].to_string();
            assert!(
                notes.contains("codegraph failed: codegraph sync "),
                "{notes}"
            );
        }
        let calls = w.calls();
        assert!(count(&calls, "sync") <= syncs, "{hook}: {calls:?}");
        assert_eq!(count(&calls, "status"), 4, "{hook}: {calls:?}");
    }
}

#[test]
fn a_failed_sync_is_explained_and_a_current_index_still_answers() {
    let w = World::new(TOOLS);
    write(
        &w.fake("sync-hook"),
        "echo 'x Failed to sync: disk full at https://user:secret@example.invalid/x' >&2\nexit 1\n",
    );
    let answer = w.result(&["sym", "refresh"]);
    assert_eq!(answer["sources"][0]["id"], "codegraph", "{answer:#}");
    assert_eq!(answer["sources"][0]["state"], "index as is, complete");
    let notes = answer["notes"].to_string();
    assert!(notes.contains("Failed to sync: disk full"), "{notes}");
    assert!(notes.contains("queried as it is"), "{notes}");
    assert!(!notes.contains("secret"), "{notes}");
    assert_eq!(w.calls(), FULL);

    // With changes left to index the next tool answers.
    write(
        &w.fake("status.json"),
        r#"{"initialized": true, "pendingChanges": {"modified": 1}, "index": {"state": "complete"}}"#,
    );
    let answer = w.result(&["sym", "refresh"]);
    assert_eq!(answer["sources"][0]["id"], "git-grep", "{answer:#}");
    let notes = answer["notes"].to_string();
    assert!(
        notes.contains("codegraph failed: codegraph sync exited 1: x Failed to sync: disk full"),
        "{notes}"
    );
}

#[test]
fn a_sync_past_its_deadline_names_the_command_that_finishes_it() {
    let tools = TOOLS.replace("/codegraph\"\n", "/codegraph\"\ntimeout_seconds = 1\n");
    let w = World::new(&(tools + MAINTENANCE));
    write(&w.fake("sync-hook"), "sleep 30\n");
    write(
        &w.fake("status.json"),
        r#"{"initialized": true, "index": {"state": "partial"}}"#,
    );
    let answer = w.result(&["sym", "refresh"]);
    let notes = answer["notes"].to_string();
    assert!(
        notes.contains("codegraph sync did not finish in 1 s; run `kb run index-refresh` once"),
        "{notes}"
    );
}

#[test]
fn an_index_that_is_never_synced_is_read_as_it_is() {
    let tools = TOOLS.replace("/codegraph\"\n", "/codegraph\"\nsync = \"never\"\n");
    let w = World::new(&tools);
    for _ in 0..2 {
        let answer = w.result(&["sym", "refresh"]);
        assert_eq!(answer["sources"][0]["state"], "index as is, complete");
        assert_eq!(w.calls(), ["status", "query"]);
    }
    assert!(!w.kb.join(".cache/codegraph").exists());
}

#[test]
fn an_unwritable_cache_only_costs_the_sync() {
    let w = World::new(TOOLS);
    let file = w.sb.path().join("file");
    write(&file, "not a directory");
    for _ in 0..2 {
        let o = w.run(
            &["sym", "refresh"],
            &[("KB_CACHE_DIR", file.to_str().unwrap())],
        );
        assert!(o.status.success(), "{}", stderr(&o));
        assert_eq!(w.calls(), FULL);
    }
}

#[test]
fn a_missing_index_names_the_command_that_creates_it() {
    let w = World::new(TOOLS);
    fs::remove_dir_all(w.host.join(".codegraph")).unwrap();
    let own = format!(
        "no CodeGraph index in {0}; create it with `codegraph init --yes {0}`",
        w.host.display()
    );
    let answer = w.result(&["sym", "refresh"]);
    assert_eq!(answer["sources"][0]["id"], "git-grep");
    assert!(answer["notes"].to_string().contains(&own), "{answer:#}");
    assert_eq!(w.calls(), ["status"], "nothing is synced or created");

    write(
        &w.kb.join("project/tools.toml"),
        &format!("{TOOLS}{MAINTENANCE}"),
    );
    let answer = w.result(&["sym", "refresh"]);
    let notes = answer["notes"].to_string();
    assert!(
        notes.contains("create it with `kb run index-create`"),
        "{notes}"
    );
    let tools = stdout(&w.run(&["tools"], &[]));
    assert!(
        tools.contains("create the index with `kb run index-create`"),
        "{tools}"
    );
    let doctor = json(&w.run(&["--json", "doctor"], &[]));
    let check = doctor["result"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "code-index")
        .unwrap();
    assert_eq!(check["hint"], "create it once with `kb run index-create`");
}

#[test]
fn the_index_of_another_tree_does_not_answer() {
    let w = World::new(TOOLS);
    let parent = w.sb.path();
    for status in [
        format!(
            r#"{{"initialized": true, "projectPath": "{}", "index": {{"state": "complete"}}}}"#,
            parent.display()
        ),
        format!(
            r#"{{"initialized": true, "projectPath": "{0}", "worktreeMismatch": {{"worktreeRoot": "{0}", "indexRoot": "{1}"}}, "index": {{"state": "complete"}}}}"#,
            w.host.display(),
            parent.display()
        ),
    ] {
        // Without a database of its own the tool walks up to the index of another tree.
        let _ = fs::remove_dir_all(w.host.join(".codegraph"));
        write(&w.fake("status.json"), &status);
        let answer = w.result(&["sym", "refresh"]);
        assert_eq!(answer["sources"][0]["id"], "git-grep", "{answer:#}");
        let notes = answer["notes"].to_string();
        assert!(
            notes.contains(&format!(
                "; the index in {} describes another tree",
                parent.display()
            )),
            "{notes}"
        );
        assert_eq!(w.calls(), ["status"]);
    }
}

#[test]
fn a_member_is_found_by_its_dotted_name() {
    let w = World::new(TOOLS);
    let answer = w.result(&["sym", "Client.refresh"]);
    assert_eq!(answer["sources"][0]["id"], "codegraph", "{answer:#}");
    assert_eq!(answer["items"][0]["name"], "Client::refresh");
    assert_eq!(answer["items"][0]["kind"], "definition");
}

#[test]
fn a_full_page_of_hits_is_asked_for_again_with_a_wider_limit() {
    let w = World::new(TOOLS);
    let hits = |count: usize| {
        let hits: Vec<String> = (0..count)
            .map(|n| {
                format!(
                    r#"{{"node": {{"name": "refresh", "kind": "function", "filePath": "src/f{n}.rs", "startLine": 1}}}}"#
                )
            })
            .collect();
        write(&w.fake("query.json"), &format!("[{}]", hits.join(",")));
    };
    let limits = || -> Vec<String> {
        w.command_lines()
            .iter()
            .filter(|line| line.starts_with("query"))
            .map(|line| line.split(' ').nth(3).unwrap().to_string())
            .collect()
    };
    hits(30);
    let answer = w.result(&["sym", "refresh", "--lines", "10"]);
    assert_eq!(answer["total"], 30);
    assert_eq!(limits(), ["30", "1000"]);
    assert!(!answer["notes"].to_string().contains("first"), "{answer:#}");
    // The tool does not filter by file, so there kb asks for the wide list at once.
    let answer = w.result(&["sym", "refresh", "--file", "f29.rs"]);
    assert_eq!(answer["items"][0]["path"], "src/f29.rs", "{answer:#}");
    assert_eq!(limits(), ["1000"]);
    hits(1000);
    let answer = w.result(&["sym", "refresh"]);
    let notes = answer["notes"].to_string();
    assert!(notes.contains("only the first 1000 matches"), "{notes}");
}

#[test]
fn a_cut_caller_list_says_how_many_there_are() {
    let w = World::new(TOOLS);
    write(
        &w.fake("callers.json"),
        r#"{"targets": [{"name": "refresh", "filePath": "src/client.rs", "startLine": 1}],
            "definitions": [{"callers": [{"id": "a", "name": "other", "kind": "function", "filePath": "src/other.rs", "startLine": 1}],
                             "edges": [], "total": 41, "truncated": true}],
            "total": 41, "truncated": true}"#,
    );
    let text = stdout(&w.run(&["callers", "refresh"], &[]));
    assert!(text.contains("\n-- 1 of 41 (truncated"), "{text}");
    assert!(!text.contains("--file"), "one definition: {text}");
}

#[test]
fn json_of_another_shape_is_not_an_unknown_symbol() {
    let w = World::new(TOOLS);
    for response in [
        r#"{"targets": [{"name": "refresh", "filePath": "src/client.rs", "startLine": -1}]}"#,
        r#"{"targets": [{"name": "refresh""#,
    ] {
        write(&w.fake("impact.json"), response);
        let o = w.run(&["impact", "refresh"], &[]);
        let text = stdout(&o);
        assert!(
            text.contains(
                "note: codegraph failed: codegraph impact printed JSON kb does not understand: "
            ),
            "{text}{}",
            stderr(&o)
        );
        assert!(!text.contains("codegraph did not find"), "{text}");
    }
}

#[test]
fn the_brief_view_names_every_capability_on_a_few_lines() {
    let mut tools = String::from(TOOLS);
    let mut add = |name: &str, program: &str, description: &str| {
        tools.push_str(&format!(
            "[[tool]]\nid = \"{name}\"\nadapter = \"exec\"\nprogram = \"{program}\"\ncapabilities = [\"{name}\"]\nversion_args = []\ndescription = \"{description}\"\n"
        ));
    };
    let names: Vec<String> = (0..300).map(|n| format!("capability-{n}")).collect();
    for name in &names {
        add(name, "sh", "synthetic capability of a release");
    }
    add("device-test", "sh", "synthetic test on a registered device");
    add("gone", "kb-no-such-program", "synthetic missing tool");
    let w = World::new(&tools);
    let o = w.run(&["tools", "--brief"], &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    let text = stdout(&o);
    let words: Vec<&str> = text.split_whitespace().collect();
    for name in names
        .iter()
        .map(String::as_str)
        .chain(["device-test", "gone"])
    {
        assert!(words.contains(&name), "{name}: {text}");
    }
    for line in [
        "sym  codegraph (route: codegraph → git-grep)",
        "find  git-grep (route: git-grep)",
        "device-test  synthetic test on a registered device",
        "gone  unavailable: `kb-no-such-program` is not an executable file on this machine",
        "kb run <capability> -- <args>",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}: {text}");
    }
    assert_eq!(text.matches("gone").count(), 1, "{text}");
    assert!(!text.contains("of a release"), "{text}");
    assert!(text.lines().all(|l| l.chars().count() <= 200), "{text}");
    assert_eq!(
        text.lines().last(),
        Some("For descriptions use kb tools --lines 200. Preview checks with kb check --plan.")
    );
    // JSON stays the answer envelope, with every row.
    let answer = w.result(&["tools", "--brief"]);
    assert_eq!(answer["answer"], "kb.answer.v1");
    assert_eq!(answer["truncated"], false);
    assert_eq!(answer["shown"], answer["total"]);
    assert!(answer["shown"].as_u64().unwrap() > 600, "{answer:#}");
}

#[test]
fn versions_of_many_tools_are_asked_once_per_program_and_kept_in_order() {
    let mut tools = String::from("schema = 1\n");
    for n in 0..24 {
        let program = if n % 2 == 0 { "even" } else { "odd" };
        let args = if n == 23 { "[\"bad\"]" } else { "[\"-V\"]" };
        tools.push_str(&format!(
            "[[tool]]\nid = \"t{n}\"\nadapter = \"exec\"\nprogram = \"{{kb}}/fake/{program}\"\ncapabilities = [\"c{n}\"]\nversion_args = {args}\n"
        ));
    }
    let w = World::new(&tools);
    for program in ["even", "odd"] {
        executable(
            &w.fake(program),
            &format!(
                "#!/bin/sh\n# SYNTHETIC tool with a version.\necho {program} >> \"$(dirname \"$0\")/calls.log\"\n[ \"$1\" = -V ] || exit 3\necho {program} 2.0\n"
            ),
        );
    }
    let answer = w.result(&["tools", "--lines", "200"]);
    let rows: Vec<(&str, &str)> = answer["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "tool")
        .map(|item| {
            (
                item["name"].as_str().unwrap(),
                item["detail"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(rows.len(), 24);
    for (n, (id, detail)) in rows.iter().enumerate() {
        assert_eq!(*id, format!("t{n}"));
        if n == 23 {
            assert!(
                detail.contains("unavailable: `{kb}/fake/odd bad` failed: exit 3"),
                "{detail}"
            );
        } else {
            let program = if n % 2 == 0 { "even" } else { "odd" };
            assert!(detail.starts_with(&format!("{program} 2.0 · ")), "{detail}");
        }
    }
    assert_eq!(w.calls().len(), 3, "two versions and the broken one");
}

#[test]
fn an_empty_knowledge_base_is_named_by_the_doc_route() {
    let w = World::new(TOOLS);
    let doc = |w: &World| {
        let answer = w.result(&["tools"]);
        let rows = answer["items"].as_array().unwrap().clone();
        let row = rows.iter().find(|row| row["name"] == "doc").unwrap();
        row["detail"].as_str().unwrap().to_string()
    };
    assert!(!doc(&w).contains("0 records"), "{}", doc(&w));
    fs::remove_dir_all(w.kb.join("project/knowledge")).unwrap();
    write(&w.kb.join("project/knowledge/README.md"), "# Records\n");
    assert!(doc(&w).ends_with("; 0 records)"), "{}", doc(&w));
}
