//! KB checkouts without engine sources (docs/architecture.md, section 9): only the project
//! layer, the engine manifest, `core/templates` and `core/skills`. The installed `kb` serves
//! them in-process and only the contract versions of the manifest must match.
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Sandbox, json, repo_root, stderr, stdout, write};
use serde_json::Value;

/// The engine release such a checkout names; another one than the `kb` under test.
const PINNED: &str = "0.0.9";

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &target);
        } else {
            fs::copy(e.path(), &target).unwrap();
        }
    }
}

/// The synthetic example as a KB checkout without engine sources, mounted as a submodule at
/// `.kb` of a mobile host repository; commands run in a directory of the host.
struct World {
    sb: Sandbox,
    host: PathBuf,
    kb: PathBuf,
}

impl World {
    fn new() -> World {
        let sb = Sandbox::new();
        let author = sb.path().join("author");
        for dir in ["core/templates", "core/skills"] {
            copy_tree(&repo_root().join(dir), &author.join(dir));
        }
        copy_tree(
            &repo_root().join("core/templates/examples/synthetic-multirepo/project"),
            &author.join("project"),
        );
        fs::copy(repo_root().join(".gitignore"), author.join(".gitignore")).unwrap();
        let manifest = fs::read_to_string(repo_root().join("core/release.toml")).unwrap();
        let own = format!("engine_version = \"{}\"", kb::versions::ENGINE_VERSION);
        assert!(manifest.contains(&own));
        write(
            &author.join("core/release.toml"),
            &manifest.replace(&own, &format!("engine_version = \"{PINNED}\"")),
        );
        // No code tool of the machine takes part in the test.
        write(
            &author.join("project/tools.toml"),
            "schema = 1\n[[tool]]\nid = \"git-grep\"\nadapter = \"git-grep\"\n",
        );
        sb.init_repo(&author);
        sb.commit_all(&author, "knowledge only");
        let remote = sb.path().join("kb.git");
        sb.init_bare(&remote);
        let url = remote.to_str().unwrap();
        sb.git(&author, &["push", "-q", url, "main"]);

        let host = sb.path().join("host");
        sb.init_repo(&host);
        let origin = "https://git.example.invalid/example/mobile.git";
        sb.git(&host, &["remote", "add", "origin", origin]);
        write(
            &host.join("app/auth/Login.kt"),
            "class Login {\n    fun signIn() {\n    }\n}\n",
        );
        sb.commit_all(&host, "app");
        sb.git(&host, &["submodule", "--quiet", "add", url, ".kb"]);
        sb.commit_all(&host, "mount the KB");
        let kb = host.join(".kb");
        World { sb, host, kb }
    }

    fn kb(&self, args: &[&str]) -> Output {
        self.sb.kb(&self.host.join("app"), args, &[])
    }

    fn run(&self, args: &[&str], code: i32) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let o = self.kb(&all);
        assert_eq!(
            o.status.code(),
            Some(code),
            "{args:?}\n{}\n{}",
            stdout(&o),
            stderr(&o)
        );
        json(&o)
    }
}

fn check<'a>(doctor: &'a Value, id: &str) -> &'a Value {
    let checks = doctor["result"]["checks"].as_array().unwrap();
    checks.iter().find(|c| c["id"] == id).unwrap()
}

fn hint(v: &Value) -> &str {
    v["error"]["hint"].as_str().unwrap()
}

#[test]
fn every_command_works_without_engine_sources() {
    let w = World::new();
    // The approved snapshot names the older engine too.
    let v = w.run(
        &[
            "context",
            "--intent",
            "implement",
            "--task",
            "refresh the session token",
            "--path",
            "app/auth/Login.kt",
        ],
        0,
    );
    assert_eq!(v["result"]["snapshot"]["freshness"], "verified", "{v:#}");
    w.run(&["validate"], 0);
    w.run(&["sym", "signIn"], 0);
    w.run(&["find", "signIn"], 0);
    w.run(&["read", "app/auth/Login.kt"], 0);
    w.run(&["doc", "app/auth/Login.kt"], 0);
    w.run(&["tools"], 0);
    w.run(&["check", "app/auth/Login.kt"], 0);
    w.run(&["schema", "--check"], 0);
    let base = w.sb.git(&w.host, &["rev-parse", "HEAD"]);
    write(&w.host.join("app/auth/New.kt"), "class New\n");
    let head = w.sb.commit_all(&w.host, "a change");
    let range = format!("{base}..{head}");
    let v = w.run(&["propose", "begin", "--from-change", &range], 0);
    assert_eq!(v["result"]["templates"].as_array().unwrap().len(), 7);

    // The bundle names the release the checkout pins, whichever kb generates it.
    w.run(&["integrate", "--generate", "--apply"], 0);
    let bundle =
        fs::read_to_string(w.kb.join("project/skill-config/generated/manifest.toml")).unwrap();
    assert!(
        bundle.contains(&format!("engine_version = \"{PINNED}\"")),
        "{bundle}"
    );

    let v = w.run(&["doctor"], 0);
    assert_eq!(v["result"]["summary"]["fail"], 0, "{v:#}");
    for id in ["runtime", "snapshot-engine", "bundle"] {
        assert_eq!(check(&v, id)["status"], "ok", "{:#}", check(&v, id));
    }
    assert_eq!(check(&v, "engine")["status"], "skip");
}

#[test]
fn engine_commands_explain_a_checkout_without_engine_sources() {
    let w = World::new();
    let v = w.run(&["engine", "info"], 0);
    let co = &v["result"]["checkout"];
    assert_eq!(co["found_by"], "mount", "{co:#}");
    assert_eq!(co["engine_version"], PINNED);
    assert_eq!(co["fingerprint"], Value::Null);
    assert_eq!(co["pinned_by"], "manifest");
    assert_eq!(co["runtime"]["status"], "this-binary", "{co:#}");
    let text = stdout(&w.kb(&["engine", "info"]));
    assert!(
        text.contains("pinned by manifest versions, served by this kb"),
        "{text}"
    );
    for command in ["fingerprint", "bootstrap", "install"] {
        let v = w.run(&["engine", command], 11);
        assert_eq!(v["error"]["code"], "CONFIG_INVALID", "{v:#}");
        let message = v["error"]["message"].as_str().unwrap();
        assert!(message.contains("no engine sources"), "{message}");
        assert!(hint(&v).contains("kb engine info"), "{v:#}");
    }

    // Another contract version: the installed kb is the wrong one.
    let manifest = w.kb.join("core/release.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    let schema = format!("index_schema = {}", kb::versions::INDEX_SCHEMA);
    write(&manifest, &text.replace(&schema, "index_schema = 99"));
    let v = w.run(&["tools"], 50);
    assert_eq!(v["error"]["code"], "RUNTIME_INCOMPATIBLE");
    assert_eq!(
        v["error"]["details"]["mismatches"],
        serde_json::json!([{"field": "index_schema", "manifest": "99",
            "runtime": kb::versions::INDEX_SCHEMA.to_string()}])
    );
    assert!(hint(&v).contains("kb self update"), "{v:#}");
    let v = w.run(&["engine", "info"], 0);
    let runtime = &v["result"]["checkout"]["runtime"];
    assert_eq!(runtime["status"], "incompatible", "{v:#}");
    assert_eq!(runtime["mismatches"][0]["field"], "index_schema");
    // A manifest of a later format says the same.
    write(&manifest, &format!("{text}\nlater = true\n"));
    let v = w.run(&["tools"], 50);
    assert!(hint(&v).contains("kb self update"), "{v:#}");
    let v = w.run(&["engine", "info"], 0);
    assert_eq!(v["result"]["checkout"]["runtime"]["status"], "incompatible");
}

/// What is left of the engine decides, not an empty directory; some of its sources without
/// the rest cannot be built, and the hint says how to get out of that.
#[test]
fn leftovers_are_no_engine_sources_and_partial_ones_are_explained() {
    let w = World::new();
    write(&w.kb.join("core/cli/src/.DS_Store"), "ignored\n");
    w.run(&["tools"], 0);
    let v = w.run(&["engine", "info"], 0);
    assert_eq!(v["result"]["checkout"]["pinned_by"], "manifest", "{v:#}");

    write(&w.kb.join("core/cli/src/lib.rs"), "// engine\n");
    let v = w.run(&["tools"], 50);
    assert_eq!(v["error"]["code"], "RUNTIME_INCOMPATIBLE");
    assert!(hint(&v).contains("remove them all"), "{v:#}");
    for command in ["info", "bootstrap"] {
        let v = w.run(&["engine", command], 11);
        assert_eq!(v["error"]["code"], "CONFIG_INVALID");
        assert!(hint(&v).contains("remove them all"), "{v:#}");
    }
}

#[test]
fn missing_templates_and_skills_are_named_with_a_way_to_get_them() {
    let w = World::new();
    fs::remove_dir_all(w.kb.join("core/templates")).unwrap();
    fs::remove_dir_all(w.kb.join("core/skills")).unwrap();
    let begin = w.run(&["propose", "begin", "--from-change", "HEAD~1..HEAD"], 16);
    let generate = w.run(&["integrate", "--generate"], 16);
    for v in [begin, generate] {
        assert_eq!(v["error"]["code"], "NOT_FOUND", "{v:#}");
        assert!(hint(&v).contains("core/release.toml names"), "{v:#}");
    }
    let v = w.run(&["doctor"], 0);
    assert_eq!(check(&v, "bundle")["status"], "skip", "{v:#}");
}
