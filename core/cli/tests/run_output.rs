//! What `kb run` and `kb check` keep of the commands they run: the lines that locate a
//! failure, the end of a long output, the log with all of it, the exit status, and what
//! happens to a command when kb is told to stop. All commands are synthetic scripts that
//! print labeled imitations of common tools; none of the tools has to be installed.

mod common;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Sandbox, json, stderr, stdout, write};
use serde_json::Value;

/// File name extension of a script this platform can start.
const SCRIPT: &str = if cfg!(windows) { ".cmd" } else { "" };

/// A KB without records and a mobile host repository with one committed source file.
struct World {
    sb: Sandbox,
    kb: PathBuf,
    host: PathBuf,
}

/// One `[[tool]]` entry whose program is the script `id`.
fn tool(id: &str, adapter: &str, rest: &str) -> String {
    let own = match adapter {
        "exec" => format!("capabilities = [\"{id}\"]\nargs = [\"{{args}}\"]\nversion_args = []\n"),
        _ => String::new(),
    };
    let own = if rest.contains("capabilities") {
        ""
    } else {
        &own
    };
    format!(
        "[[tool]]\nid = \"{id}\"\nadapter = \"{adapter}\"\nprogram = \"{{kb}}/fake/{id}{SCRIPT}\"\n{own}{rest}\n"
    )
}

impl World {
    fn new(tools: &[String]) -> World {
        let sb = Sandbox::new();
        let kb = sb.path().join("kb");
        common::write_min_project(&kb);
        fs::remove_dir_all(kb.join("project/knowledge")).unwrap();
        write(
            &kb.join("project/tools.toml"),
            &format!("schema = 1\n{}", tools.concat()),
        );
        write(&kb.join(".gitignore"), "/.cache/\n");
        sb.init_repo(&kb);
        sb.commit_all(&kb, "kb");
        let host = sb.path().join("host");
        sb.init_repo(&host);
        let remote = "https://example.invalid/acme/mobile.git";
        sb.git(&host, &["remote", "add", "origin", remote]);
        write(&host.join("app/Main.kt"), "class Main\n");
        write(&host.join("app/Old.kt"), "class Old\n");
        sb.commit_all(&host, "host");
        World { sb, kb, host }
    }

    /// A script `name` that prints the two texts and exits with `code`.
    fn prints(&self, name: &str, stdout: &str, stderr: &str, code: i32) {
        let dir = self.kb.join("fake");
        write(&dir.join(format!("{name}.out")), stdout);
        write(&dir.join(format!("{name}.err")), stderr);
        let script = if cfg!(windows) {
            format!(
                "@type \"%~dp0{name}.out\"\r\n@type \"%~dp0{name}.err\" 1>&2\r\n@exit /b {code}\r\n"
            )
        } else {
            format!(
                "#!/bin/sh\nd=$(dirname \"$0\")\ncat \"$d/{name}.out\"\ncat \"$d/{name}.err\" >&2\nexit {code}\n"
            )
        };
        self.script(name, &script);
    }

    fn script(&self, name: &str, text: &str) {
        let path = self.kb.join(format!("fake/{name}{SCRIPT}"));
        write(&path, text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        let mut all = vec!["--root", self.kb.to_str().unwrap()];
        all.extend(["--host", self.host.to_str().unwrap()]);
        all.extend(args);
        all
    }

    fn kb(&self, args: &[&str]) -> Output {
        self.sb.kb(&self.host, &self.args(args), &[])
    }

    /// Logs in the KB checkout's cache.
    fn logs(&self) -> Vec<PathBuf> {
        fs::read_dir(self.kb.join(".cache/runs")).map_or(Vec::new(), |entries| {
            entries.map(|e| e.unwrap().path()).collect()
        })
    }
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn items(v: &Value) -> &Vec<Value> {
    v["result"]["items"].as_array().unwrap()
}

/// The `detail` of every item of `kind`.
fn details<'a>(v: &'a Value, kind: &str) -> Vec<&'a str> {
    items(v)
        .iter()
        .filter(|i| i["kind"] == kind)
        .map(|i| i["detail"].as_str().unwrap())
        .collect()
}

/// The path a text answer names as the full output of `tool`.
fn log_path(text: &str, tool: &str) -> PathBuf {
    let prefix = format!("full output of {tool}: ");
    let line = text.lines().find_map(|l| l.strip_prefix(&prefix));
    PathBuf::from(line.unwrap_or_else(|| panic!("no log of {tool} is named in:\n{text}")))
}

fn assert_all(text: &str, expected: &[&str]) {
    for e in expected {
        assert!(text.contains(e), "`{e}` is missing in:\n{text}");
    }
}

fn assert_none(text: &str, unexpected: &[&str]) {
    for e in unexpected {
        assert!(!text.contains(e), "`{e}` is not expected in:\n{text}");
    }
}

/// SYNTHETIC imitation of a failed `cargo test`: stdout and stderr.
fn cargo_test_failure() -> (String, String) {
    let mut out = String::from("\nrunning 120 tests\n");
    for i in 0..119 {
        writeln!(out, "test lexer::tests::case_{i:03} ... ok").unwrap();
    }
    out.push_str(
        "test parse::tests::rejects_empty_input ... FAILED

failures:

---- parse::tests::rejects_empty_input stdout ----

thread 'parse::tests::rejects_empty_input' (4242) panicked at src/parse.rs:42:9:
assertion `left == right` failed: the offset of the error
  left: 17
 right: 23
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    parse::tests::rejects_empty_input

test result: FAILED. 119 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s

",
    );
    let mut err = String::new();
    for i in 0..40 {
        writeln!(err, "   Compiling dependency-{i} v1.0.{i}").unwrap();
    }
    err.push_str(
        "    Finished `test` profile [unoptimized + debuginfo] target(s) in 3.21s
     Running unittests src/lib.rs (target/debug/deps/demo-0123456789abcdef)
error: test failed, to rerun pass `-p demo --lib`
",
    );
    (out, err)
}

/// SYNTHETIC imitation of a failed Gradle build: stdout and stderr.
fn gradle_failure() -> (String, String) {
    let mut out = String::new();
    for i in 0..60 {
        writeln!(out, "> Task :module{i}:compileKotlin UP-TO-DATE").unwrap();
    }
    out.push_str("\n> Task :app:compileDebugKotlin FAILED\n\n60 actionable tasks: 1 executed\n");
    let err = "e: file:///work/app/src/main/kotlin/Foo.kt:12:3 Unresolved reference 'tokenStore'.

FAILURE: Build failed with an exception.

* What went wrong:
Execution failed for task ':app:compileDebugKotlin'.
> A failure occurred while executing org.example.GradleCompilerRunner
   > Compilation error. See log for more details

* Try:
> Run with --stacktrace option to get the stack trace.
> Run with --info or --debug option to get more log output.
> Run with --scan to generate a Build Scan.
> Get more help at https://help.gradle.org.

BUILD FAILED in 1s
";
    (out, err.to_string())
}

#[test]
fn a_failed_cargo_test_shows_the_test_the_place_and_the_values() {
    let w = World::new(&[tool("test", "exec", "")]);
    let (out, err) = cargo_test_failure();
    w.prints("test", &out, &err, 101);
    let o = w.kb(&["run", "test"]);
    assert_eq!(code(&o), 47, "{}", stderr(&o));
    let text = stdout(&o);
    assert!(text.lines().count() <= 30, "{text}");
    assert_all(
        &text,
        &[
            "'parse::tests::rejects_empty_input' (4242) panicked at src/parse.rs:42:9:",
            "assertion `left == right` failed: the offset of the error",
            "output    left: 17",
            "output   right: 23",
            "test result: FAILED. 119 passed; 1 failed",
            "error: test failed, to rerun pass `-p demo --lib`",
            " lines omitted",
        ],
    );
    assert_none(&text, &["Compiling dependency-39", "did not find"]);
    // The lines keep the order in which the command printed them.
    let at = |s: &str| text.find(s).unwrap();
    assert!(at("panicked at") < at("test result: FAILED"));
    assert!(at("test result: FAILED") < at("error: test failed"));
    // The error names the tool and its exit code; the log has everything.
    let error = stderr(&o);
    assert_all(&error, &["error[COMMAND_FAILED]: `test` exited 101"]);
    assert_none(&error, &["kb tools"]);
    let log = fs::read_to_string(log_path(&text, "test")).unwrap();
    assert_all(
        &log,
        &["case_000 ... ok", "case_118 ... ok", "dependency-39"],
    );

    let v = json(&w.kb(&["--json", "run", "test"]));
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["exit_code"], 47);
    assert_eq!(v["error"]["details"]["exit_code"], 101);
    assert_eq!(v["error"]["details"]["tool"], "test");
    assert_eq!(v["result"]["truncated"], true);
    let shown = v["result"]["shown"].as_u64().unwrap() as usize;
    assert_eq!(details(&v, "output").len(), shown);
    // Every line is either shown or counted as omitted.
    let omitted: usize = details(&v, "omitted")
        .iter()
        .map(|d| d.split(' ').nth(1).unwrap().parse::<usize>().unwrap())
        .sum();
    assert_eq!(v["result"]["total"], shown + omitted);
    let log = v["meta"]["logs"][0]["path"].as_str().unwrap();
    assert!(Path::new(log).is_file(), "{log}");
}

#[test]
fn a_failed_build_shows_the_first_error_with_its_location() {
    let w = World::new(&[tool("build", "exec", "")]);
    let mut err = String::from("   Compiling demo v0.1.0 (/work/demo)\n");
    for i in 0..30 {
        write!(
            err,
            "warning: unused variable: `x{i}`\n  --> src/old.rs:{i}:9\n   |\n{i} |     let x{i} = 1;\n   |         ^^\n\n"
        )
        .unwrap();
    }
    let error = "error[E0308]: mismatched types
  --> src/lib.rs:4:18
   |
 4 |     let x: u32 = \"a\";
   |            ---   ^^^ expected `u32`, found `&str`
   |            |
   |            expected due to this

";
    // Cargo reports it for the library and again for its test target.
    err.push_str(error);
    err.push_str(error);
    err.push_str(
        "For more information about this error, try `rustc --explain E0308`.
warning: `demo` (lib) generated 30 warnings
error: could not compile `demo` (lib) due to 1 previous error; 30 warnings emitted
warning: build failed, waiting for other jobs to finish...
",
    );
    w.prints("build", "", &err, 101);
    let o = w.kb(&["run", "build"]);
    assert_eq!(code(&o), 47);
    let text = stdout(&o);
    assert_all(
        &text,
        &[
            "error[E0308]: mismatched types",
            "output    --> src/lib.rs:4:18",
            "expected `u32`, found `&str`",
            "error: could not compile `demo` (lib)",
        ],
    );
    assert_eq!(text.matches("--> src/lib.rs:4:18").count(), 1, "{text}");
    // Even the smallest answer names the error.
    let text = stdout(&w.kb(&["run", "build", "--lines", "8"]));
    assert!(text.lines().count() <= 8, "{text}");
    assert_all(&text, &["error[E0308]", "--> src/lib.rs:4:18"]);
}

#[test]
fn a_failed_gradle_build_shows_the_cause_and_not_the_advice() {
    let w = World::new(&[tool("gradle", "exec", "")]);
    let (out, err) = gradle_failure();
    w.prints("gradle", &out, &err, 1);
    let text = stdout(&w.kb(&["run", "gradle", "--lines", "15"]));
    assert_all(
        &text,
        &[
            "e: file:///work/app/src/main/kotlin/Foo.kt:12:3 Unresolved reference 'tokenStore'.",
            "* What went wrong:",
            "Execution failed for task ':app:compileDebugKotlin'.",
            "BUILD FAILED in 1s",
        ],
    );
    assert_none(&text, &["--stacktrace", "help.gradle.org", "UP-TO-DATE"]);
}

#[test]
fn python_and_shell_diagnostics_are_found() {
    let w = World::new(&[tool("unit", "exec", ""), tool("lint-sh", "exec", "")]);
    let mut err = String::new();
    for i in 0..80 {
        writeln!(
            err,
            "test_{i:02} (tests.test_math.TestMath.test_{i:02}) ... ok"
        )
        .unwrap();
    }
    err.push_str(
        "test_add (tests.test_math.TestMath.test_add) ... FAIL

======================================================================
FAIL: test_add (tests.test_math.TestMath.test_add)
----------------------------------------------------------------------
Traceback (most recent call last):
  File \"/work/tests/test_math.py\", line 8, in test_add
    self.assertEqual(add(1, 2), 4)
    ~~~~~~~~~~~~~~~~^^^^^^^^^^^^^^
AssertionError: 3 != 4

----------------------------------------------------------------------
Ran 81 tests in 0.003s

FAILED (failures=1)
",
    );
    w.prints("unit", "", &err, 1);
    let text = stdout(&w.kb(&["run", "unit", "--lines", "12"]));
    assert_all(
        &text,
        &[
            "FAIL: test_add (tests.test_math.TestMath.test_add)",
            "output    File \"/work/tests/test_math.py\", line 8, in test_add",
            "AssertionError: 3 != 4",
            "FAILED (failures=1)",
        ],
    );

    let mut out = String::new();
    for line in [3, 9, 14, 20] {
        write!(
            out,
            "\nIn release.sh line {line}:\ncp $source \"$target\"\n   ^-----^ SC2086 (info): Double quote to prevent globbing and word splitting.\n\nDid you mean: \ncp \"$source\" \"$target\"\n\n"
        )
        .unwrap();
    }
    out.push_str("For more information:\n  https://www.shellcheck.net/wiki/SC2086 -- Double quote to prevent globbing\n");
    w.prints("lint-sh", &out, "", 1);
    let text = stdout(&w.kb(&["run", "lint-sh", "--lines", "14"]));
    assert_all(
        &text,
        &[
            "output  In release.sh line 3:",
            "output     ^-----^ SC2086 (info): Double quote",
        ],
    );
}

#[test]
fn a_failure_that_fits_is_shown_completely() {
    let w = World::new(&[tool("migrate", "exec", "")]);
    let out = "Running migration 0041_add_index
Checking foreign keys: 3 orphans in orders
rolled back
error: step failed
  reason: orphans

error: step failed
  reason: orphans
   Compiling demo v0.1.0
* Try:
";
    w.prints("migrate", out, "", 1);
    let text = stdout(&w.kb(&["run", "migrate"]));
    for line in out.lines().filter(|line| !line.is_empty()) {
        assert_all(&text, &[&format!("\noutput  {line}\n")]);
    }
    assert_all(&text, &["-- 9 of 9\n"]);
    assert_none(&text, &["omitted"]);
    // Of a longer output only what a known tool prints as progress is left out first.
    let rows: String = (0..60).map(|i| format!("row {i}\n")).collect();
    w.prints("migrate", &(rows + out), "", 1);
    let text = stdout(&w.kb(&["run", "migrate"]));
    assert_all(&text, &["3 orphans in orders", " lines omitted"]);
    assert_none(&text, &["Compiling demo"]);
}

#[test]
fn output_of_control_sequences_only_is_no_output() {
    let w = World::new(&[tool("fmt", "exec", "")]);
    w.prints("fmt", "\u{1b}[0m\n", "", 0);
    let text = stdout(&w.kb(&["run", "fmt"]));
    assert_all(&text, &["note: fmt finished with exit 0 and no output"]);
    w.prints("fmt", "\u{1b}[0m\n", "\u{1b}[0m\n", 3);
    let o = w.kb(&["run", "fmt"]);
    assert_eq!(code(&o), 47);
    assert_all(&stderr(&o), &["`fmt` exited 3 without output"]);
}

#[test]
fn a_command_that_cannot_run_is_still_an_unavailable_tool() {
    let mut silent = tool(
        "status",
        "exec",
        "capabilities = [\"status\"]\nversion_args = []\nargs = [\"status\"]",
    );
    silent.push_str("[[tool]]\nid = \"gone\"\nadapter = \"exec\"\nprogram = \"{kb}/fake/gone\"\nargs = [\"{args}\"]\ncapabilities = [\"gone\"]\n");
    let w = World::new(&[silent]);
    w.prints("status", "fine\n", "", 0);
    let o = w.kb(&["run", "status", "extra"]);
    assert_eq!(code(&o), 65);
    assert_all(&stderr(&o), &["TOOL_UNAVAILABLE", "takes no input"]);
    let o = w.kb(&["run", "gone"]);
    assert_eq!(code(&o), 65);
    assert_all(&stderr(&o), &["gone skipped", "is not an executable file"]);
}

#[test]
fn a_later_tool_of_the_route_answers_for_a_failed_one() {
    let both = |id: &str| {
        tool(
            id,
            "exec",
            "capabilities = [\"owners\"]\nargs = [\"{args}\"]\nversion_args = []",
        )
    };
    let w = World::new(&[both("first"), both("second")]);
    w.prints("first", "partial\n", "error: no index\n", 3);
    w.prints("second", "team-mobile\n", "", 0);
    let o = w.kb(&["--json", "run", "owners", "x"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    assert_eq!(v["result"]["sources"][0]["id"], "second");
    assert_eq!(
        v["result"]["notes"][0],
        "first failed: exited 3: error: no index"
    );
    // A silent success answers too.
    w.prints("second", "", "", 0);
    let o = w.kb(&["run", "owners"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_all(
        &stdout(&o),
        &[
            "owners finished with exit 0 and no output",
            "note: first failed: exited 3: error: no index",
        ],
    );
    // When both fail, the first failure is the answer and the other one a note.
    w.prints("second", "", "fatal: broken\n", 4);
    let o = w.kb(&["--json", "run", "owners", "x"]);
    assert_eq!(code(&o), 47);
    let v = json(&o);
    assert_eq!(v["error"]["details"]["tool"], "first");
    assert_eq!(details(&v, "output"), ["partial", "error: no index"]);
    assert_eq!(
        v["result"]["notes"][0],
        "second failed: exited 4: fatal: broken"
    );
}

#[test]
fn a_later_tool_that_finds_nothing_answers_for_a_failed_one() {
    let route =
        "capabilities = [\"owners\"]\nargs = [\"{args}\"]\nversion_args = []\noutput = \"json\"";
    let w = World::new(&[tool("first", "exec", route), tool("second", "exec", route)]);
    let nothing = "{\"items\": [], \"found\": false}\n";
    for (name, other) in [("first", "second"), ("second", "first")] {
        w.prints(name, "", "error: no index\n", 3);
        w.prints(other, nothing, "", 0);
        let o = w.kb(&["--json", "run", "owners", "x"]);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        let v = json(&o);
        assert_eq!(v["result"]["sources"][0]["id"], other);
        assert_eq!(v["result"]["total"], 0);
        let notes = v["result"]["notes"].to_string();
        let failure = format!("{name} failed: exited 3: error: no index");
        assert_all(&notes, &[&failure, &format!("{other} did not find `x`")]);
        // `{"items": []}` was read: nothing else is in the log.
        assert!(v["meta"].get("logs").is_none(), "{v}");
    }
    // Near misses say more than nothing.
    let near = "{\"items\": [{\"name\": \"x1\"}], \"found\": false}\n";
    w.prints("first", nothing, "", 0);
    w.prints("second", near, "", 0);
    let v = json(&w.kb(&["--json", "run", "owners", "x"]));
    assert_eq!(v["result"]["sources"][0]["id"], "second");
    assert_eq!(items(&v)[0]["name"], "x1");
}

#[test]
fn a_long_successful_output_shows_its_beginning_its_end_and_the_log() {
    let w = World::new(&[tool("list", "exec", "")]);
    let out: String = (0..300).map(|i| format!("  row {i}\n")).collect();
    w.prints("list", &(out + "total: 300\n"), "", 0);
    let o = w.kb(&["--json", "run", "list"]);
    assert_eq!(code(&o), 0);
    let v = json(&o);
    let shown = details(&v, "item");
    assert_eq!(shown[0], "  row 0", "indentation is kept");
    assert_eq!(*shown.last().unwrap(), "total: 300");
    let marker = items(&v)
        .iter()
        .position(|i| i["kind"] == "omitted")
        .unwrap();
    let tail = shown.len() - marker;
    assert!(marker * 2 < tail && marker * 5 > tail, "{marker} + {tail}");
    assert_eq!(
        items(&v)[marker]["detail"],
        format!("… {} lines omitted", 301 - shown.len())
    );
    assert_eq!(v["result"]["total"], 301);
    let text = stdout(&w.kb(&["run", "list"]));
    assert_all(&text, &["\nitem    row 0\n", "-- 26 of 301 (truncated"]);
    let log = fs::read_to_string(log_path(&text, "list")).unwrap();
    assert_eq!(log.lines().count(), 301);

    // An answer that holds everything names no log.
    w.prints("list", "one\ntwo\n", "", 0);
    let o = w.kb(&["run", "list"]);
    assert_eq!(
        stdout(&o),
        "kb run list · list (working tree)\nitem  one\nitem  two\n-- 2 of 2\n"
    );
}

#[test]
fn success_without_stdout_is_told_with_its_exit_code() {
    let w = World::new(&[
        tool("fmt", "exec", ""),
        tool("unit", "exec", ""),
        tool("grep", "exec", "ok_exit = [0, 1]"),
        tool("meta", "exec", "output = \"json\""),
    ]);
    w.prints("fmt", "", "", 0);
    let text = stdout(&w.kb(&["run", "fmt", "--", "--check"]));
    assert_all(&text, &["note: fmt finished with exit 0 and no output"]);
    assert_none(&text, &["did not find", "returned nothing", "full output"]);
    assert!(w.logs().is_empty(), "nothing was printed");

    // Some tools print their verdict on stderr.
    w.prints(
        "unit",
        "",
        "....\n----------------------------------------------------------------------\nRan 4 tests in 0.001s\n\nOK\n",
        0,
    );
    let text = stdout(&w.kb(&["run", "unit", "tests"]));
    assert_all(
        &text,
        &[
            "note: unit finished with exit 0; it printed only on stderr",
            "stderr  Ran 4 tests in 0.001s",
            "stderr  OK",
        ],
    );
    assert_none(&text, &["did not find", "no output"]);

    // Of a quiet build only the end is worth a line, and the log has the others.
    w.prints(
        "unit",
        "",
        "   Compiling a v1.0.0\n   Compiling b v1.0.0\n    Finished `dev` profile in 1.2s\n",
        0,
    );
    let v = json(&w.kb(&["--json", "run", "unit"]));
    assert_eq!(
        details(&v, "stderr"),
        ["    Finished `dev` profile in 1.2s"]
    );
    assert_eq!(v["meta"]["logs"][0]["name"], "unit");

    // Another accepted code: nothing was found, and the real code is told.
    w.prints("grep", "", "", 1);
    let text = stdout(&w.kb(&["run", "grep", "x"]));
    assert_all(
        &text,
        &["grep did not find `x`", "the tool returned nothing"],
    );
    w.prints("grep", "", "searched 3 files\n", 1);
    let text = stdout(&w.kb(&["run", "grep", "x"]));
    assert_all(
        &text,
        &["grep finished with exit 1", "stderr  searched 3 files"],
    );

    // Structured items stay free of text lines.
    w.prints(
        "meta",
        "{\"items\": [{\"name\": \"demo\"}]}\n",
        "warning: please specify `--format-version` flag explicitly\n",
        0,
    );
    let v = json(&w.kb(&["--json", "run", "meta"]));
    assert_eq!(items(&v).len(), 1);
    assert_eq!(
        v["result"]["notes"][0],
        "meta on stderr: warning: please specify `--format-version` flag explicitly"
    );
    assert!(v["meta"].get("logs").is_none(), "{v}");
}

#[test]
fn an_answer_that_leaves_something_out_names_the_log() {
    let w = World::new(&[
        tool("export", "exec", ""),
        tool("meta", "exec", "output = \"json\""),
        tool("search", "exec", "output = \"grep\""),
    ]);
    // What only looks like progress is shown.
    let skipped = "Updating index: 3 rows skipped, checksum mismatch";
    w.prints("export", "exported 97 rows\n", &format!("{skipped}\n"), 0);
    let text = stdout(&w.kb(&["run", "export"]));
    assert_all(&text, &[&format!("stderr  {skipped}"), "-- 2 of 2"]);
    assert_none(&text, &["full output"]);
    // Cargo's progress is not, whatever the view.
    let progress = "   Compiling demo v0.1.0\n    Finished `dev` profile in 1.2s\n";
    w.prints("export", "exported 97 rows\n", progress, 0);
    for args in [&["run", "export"][..], &["run", "--detail", "export"]] {
        let text = stdout(&w.kb(args));
        assert_none(&text, &["Compiling"]);
        let log = fs::read_to_string(log_path(&text, "export")).unwrap();
        assert_all(&log, &["exported 97 rows", "Compiling demo"]);
    }
    // Text where the registry promises JSON, and lines that are no match.
    w.prints("meta", &format!("Not a json\n{progress}"), "", 0);
    let text = stdout(&w.kb(&["run", "meta"]));
    assert_all(&text, &["meta printed no JSON: Not a json"]);
    let log = fs::read_to_string(log_path(&text, "meta")).unwrap();
    assert_all(&log, &["Compiling demo"]);
    w.prints("search", "a.rs:1:one\n", "", 0);
    let text = stdout(&w.kb(&["run", "search"]));
    assert_none(&text, &["full output"]);
    w.prints("search", "a.rs:1:one\nb.rs is unreadable\n", "", 0);
    let text = stdout(&w.kb(&["run", "search"]));
    let log = fs::read_to_string(log_path(&text, "search")).unwrap();
    assert_all(&log, &["b.rs is unreadable"]);
}

#[test]
fn warnings_of_a_successful_command_follow_its_output() {
    let w = World::new(&[tool("clippy", "exec", "")]);
    let mut err: String = (0..50)
        .map(|i| format!("    Checking dep-{i} v1.0.0\n"))
        .collect();
    err.push_str("warning: unused variable: `x`\n --> src/lib.rs:1:5\n  |\n\n    Finished `dev` profile in 0.4s\n");
    w.prints("clippy", "checked\n", &err, 0);
    let v = json(&w.kb(&["--json", "run", "clippy"]));
    assert_eq!(details(&v, "item"), ["checked"]);
    let shown = details(&v, "stderr");
    assert_eq!(
        shown[..2],
        ["warning: unused variable: `x`", " --> src/lib.rs:1:5"]
    );
    assert!(
        !shown
            .iter()
            .any(|l| l.contains("Checking") || l.contains("Finished"))
    );
}

#[test]
fn detail_prints_the_lines_themselves() {
    let w = World::new(&[tool("list", "exec", "")]);
    let wide = "w".repeat(3000);
    w.prints("list", &format!("head\n  {wide}\n"), "", 0);
    // The option may stand before or after the capability.
    for args in [["run", "--detail", "list"], ["run", "list", "--detail"]] {
        let o = w.kb(&args);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        assert_eq!(stdout(&o), format!("head\n  {wide}\n"));
    }
    // The ordinary answer cuts the line, so it names the log.
    let text = stdout(&w.kb(&["run", "list"]));
    assert!(text.lines().nth(2).unwrap().ends_with('…'));
    let log = fs::read_to_string(log_path(&text, "list")).unwrap();
    assert_eq!(log, format!("head\n  {wide}\n"));
    let o = w.kb(&["--json", "run", "--detail", "list"]);
    assert_eq!(json(&o)["result"]["answer"], "kb.answer.v1");

    // As many lines as promised, without anything beside them.
    let rows = |count: usize| (1..=count).map(|i| format!("{i}\n")).collect::<String>();
    w.prints("list", &rows(200), "", 0);
    assert_eq!(stdout(&w.kb(&["run", "--detail", "list"])), rows(200));
    w.prints("list", &rows(201), "", 0);
    let text = stdout(&w.kb(&["run", "--detail", "list"]));
    assert_all(&text, &["-- 199 of 201 lines; list exited 0"]);
    assert_eq!(
        text.lines().count(),
        202,
        "the log and the count come after"
    );

    // Clipped, and still a success.
    let long: String = (0..1300).map(|i| format!("row {i}\n")).collect();
    w.prints("list", &long, "", 0);
    let o = w.kb(&["run", "--detail", "list", "--", "--all"]);
    assert_eq!(code(&o), 0);
    let text = stdout(&o);
    assert_eq!(text.lines().count(), 202);
    assert!(text.starts_with("row 0\nrow 1\n"));
    assert_all(
        &text,
        &[
            "\nrow 1299\n",
            " lines omitted\n",
            " of 1300 lines; list exited 0",
        ],
    );
    let log = fs::read_to_string(log_path(&text, "list")).unwrap();
    assert_eq!(log, long);

    w.prints("list", &long, "error: disk full\n", 9);
    let o = w.kb(&["run", "--detail", "list"]);
    assert_eq!(code(&o), 47);
    assert_all(&stdout(&o), &["\nerror: disk full\n", "row 1299\n"]);
}

#[test]
fn a_log_that_cannot_be_written_is_a_note() {
    let w = World::new(&[
        tool("list", "exec", ""),
        tool("lint", "command", "run = []\npaths = [\"**/*.kt\"]"),
    ]);
    w.prints("list", "one\n", "", 0);
    let blocked = w.sb.path().join("not-a-directory");
    fs::write(&blocked, "").unwrap();
    let envs = [("KB_CACHE_DIR", blocked.to_str().unwrap())];
    let o = w.sb.kb(&w.host, &w.args(&["run", "list"]), &envs);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_all(
        &stdout(&o),
        &["item  one", "note: the full output is not saved"],
    );
    // Without a log, showing more lines is the way to more of the output.
    w.prints("list", "one\n", "", 3);
    let o = w.sb.kb(&w.host, &w.args(&["run", "list"]), &envs);
    assert_eq!(code(&o), 47);
    assert_all(&stderr(&o), &["`--detail` shows more lines"]);
    w.prints("lint", "one\n", "", 3);
    let o = w.sb.kb(&w.host, &w.args(&["check", "app/Main.kt"]), &envs);
    assert_eq!(code(&o), 46);
    assert_all(
        &stdout(&o),
        &[
            "output  lint  one",
            "next: kb check --lines 200 app/Main.kt\n",
        ],
    );
    // The suggestion checks the same changes, or it would pass without checking them.
    write(&w.host.join("app/Two words.kt"), "class Two\n");
    let o =
        w.sb.kb(&w.host, &w.args(&["check", "app/Two words.kt"]), &envs);
    let next = "next: kb check --lines 200 'app/Two words.kt'\n";
    assert_all(&stdout(&o), &[next]);
    let snapshot = ["--offline", "--snapshot", "working-tree"];
    let args = [&snapshot[..], &["check", "--base", "HEAD"]].concat();
    let o = w.sb.kb(&w.host, &w.args(&args), &envs);
    assert_eq!(code(&o), 46, "{}", stderr(&o));
    assert_all(&stdout(&o), &["next: kb check --lines 200 --base HEAD\n"]);
}

#[test]
fn check_shows_every_status_before_the_output_of_the_failures() {
    let names = ["c1", "c2", "c3", "c4", "c5"];
    let check = |id: &str| tool(id, "command", "run = []\npaths = [\"**/*.kt\"]");
    let w = World::new(&names.map(check));
    for name in names {
        let out: String = (0..40).map(|i| format!("{name} step {i}\n")).collect();
        let failed = format!("{out}src/{name}.c:7:3: error: broken\n{out}{name} verdict\n");
        w.prints(name, &failed, "", 2);
    }
    let o = w.kb(&["--json", "check", "app/Main.kt"]);
    assert_eq!(code(&o), 46);
    let v = json(&o);
    let kinds: Vec<&str> = items(&v)
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds[..5], ["check"; 5]);
    assert!(!kinds[5..].contains(&"check"));
    for name in names {
        let own: Vec<&str> = items(&v)[5..]
            .iter()
            .filter(|i| i["name"] == name)
            .map(|i| i["detail"].as_str().unwrap())
            .collect();
        assert_eq!(own.len(), 6, "{own:?}");
        assert!(own.contains(&format!("src/{name}.c:7:3: error: broken").as_str()));
        assert_eq!(*own.last().unwrap(), format!("{name} verdict"));
    }
    assert_eq!(v["meta"]["logs"].as_array().unwrap().len(), 5);
    // The log is at hand: neither another run nor the probes are the next step.
    assert_eq!(v["result"]["next"].as_array().unwrap().len(), 0);

    // However few lines are asked for, a line that is left out leaves its mark.
    let few = json(&w.kb(&["--json", "check", "app/Main.kt", "--lines", "5"]));
    assert_eq!(few["result"]["items"], v["result"]["items"]);

    // One failure has all the lines to itself, and more on request.
    for name in &names[1..] {
        w.prints(name, "", "", 0);
    }
    let text = stdout(&w.kb(&["check", "app/Main.kt"]));
    assert_eq!(text.lines().count(), 30, "{text}");
    assert_all(&text, &["check  c5  passed", "\noutput  c1  c1 verdict\n"]);
    assert_eq!(
        fs::read_to_string(log_path(&text, "c1"))
            .unwrap()
            .lines()
            .count(),
        82
    );
    let text = stdout(&w.kb(&["check", "app/Main.kt", "--lines", "80"]));
    assert_eq!(text.lines().count(), 80, "{text}");
}

#[test]
fn check_locates_failures_of_common_tools() {
    let check = |id: &str| tool(id, "command", "run = []\npaths = [\"**/*.kt\"]");
    let w = World::new(&[check("gradle"), check("rustfmt")]);
    let (out, err) = gradle_failure();
    w.prints("gradle", &out, &err, 1);
    let mut diff = String::new();
    for i in [12, 80] {
        writeln!(diff, "Diff in /work/src/lib.rs:{i}:").unwrap();
        for j in 0..30 {
            writeln!(diff, " context {j}\n-    old({j});\n+    new({j});").unwrap();
        }
    }
    w.prints("rustfmt", &diff, "", 1);
    let text = stdout(&w.kb(&["check", "app/Main.kt"]));
    assert_all(
        &text,
        &[
            "check  gradle  failed (exit 1)",
            "check  rustfmt  failed (exit 1)",
            "Foo.kt:12:3 Unresolved reference 'tokenStore'.",
            "Diff in /work/src/lib.rs:12:",
            "Diff in /work/src/lib.rs:80:",
        ],
    );
    assert_none(&text, &["--stacktrace"]);
}

#[test]
fn check_says_what_a_tool_covers() {
    let w = World::new(&[
        tool(
            "all",
            "command",
            "run = [\"--all\"]\npaths = [\"**/*.kt\"]\ndescription = \"synthetic\"",
        ),
        tool(
            "some",
            "command",
            "run = [\"{files}\"]\npaths = [\"**/*.kt\"]\ndescription = \"synthetic\"",
        ),
    ]);
    w.prints("all", "", "", 0);
    w.prints("some", "", "", 0);
    let text = stdout(&w.kb(&["check", "--plan", "app/Main.kt", "app/Old.kt"]));
    assert_all(
        &text,
        &[
            "check  all  would run for the whole project: synthetic",
            "check  some  would run for 2 file(s): synthetic",
        ],
    );
    let progress = stderr(&w.kb(&["check", "app/Main.kt"]));
    assert_all(
        &progress,
        &[
            "kb: check: all (the whole project)",
            "kb: check: some (1 file(s))",
        ],
    );
}

#[test]
fn check_refuses_names_that_are_not_files() {
    let w = World::new(&[tool(
        "lint",
        "command",
        "run = [\"{files}\"]\npaths = [\"**/*.kt\"]",
    )]);
    w.prints("lint", "", "", 0);
    fs::remove_file(w.host.join("app/Old.kt")).unwrap();
    for plan in [&["check"][..], &["check", "--plan"]] {
        let with = |files: &[&str]| w.kb(&[&["--json"], plan, files].concat());
        let o = with(&["app/Main.kt", "app/Typo.kt", "nope.kt"]);
        assert_eq!(code(&o), 16, "{}", stderr(&o));
        let v = json(&o);
        assert_eq!(v["error"]["code"], "NOT_FOUND");
        let missing = &v["error"]["details"]["missing"];
        assert_eq!(*missing, serde_json::json!(["app/Typo.kt", "nope.kt"]));
        // A deleted file is a change, but there is nothing to run a check on.
        let o = with(&["app/Main.kt", "app/Old.kt"]);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        let v = json(&o);
        assert_eq!(
            v["result"]["notes"][0],
            "skipped, deleted from the work tree: app/Old.kt"
        );
        // Files of another repository are not looked up here.
        assert_eq!(code(&with(&["backend:src/api/x.rs"])), 0);
        // Below the root a name from there, as kb prints it, is as good as a relative one.
        for name in ["Main.kt", "app/Main.kt", "./Main.kt", "../app/Main.kt"] {
            let args = w.args(&[plan, &[name]].concat());
            let o = w.sb.kb(&w.host.join("app"), &args, &[]);
            assert_eq!(code(&o), 0, "{name}: {}", stderr(&o));
            assert!(stdout(&o).contains("lint"), "{name}: {}", stdout(&o));
        }
    }
}

#[test]
fn check_validates_knowledge_only_when_its_content_changed() {
    let w = World::new(&[]);
    let tools = w.kb.join("project/tools.toml");
    fs::write(&tools, "schema = 1\n# edited\n").unwrap();
    let text = stdout(&w.kb(&["check"]));
    assert_all(&text, &["note: no changed files"]);
    assert_none(&text, &["knowledge  "]);
    // The registry is content, but a KB without records has no result to show.
    let owners = w.kb.join("project/registry/owners.toml");
    let valid = fs::read_to_string(&owners).unwrap();
    fs::write(&owners, format!("{valid}# edited\n")).unwrap();
    let text = stdout(&w.kb(&[
        "--offline",
        "--snapshot",
        "working-tree",
        "check",
        "--base",
        "HEAD",
    ]));
    assert_none(&text, &["no changed files", "check  "]);
    fs::write(&owners, "schema = 1\n[[owner]]\nid = 3\n").unwrap();
    let o = w.kb(&["check"]);
    assert_eq!(code(&o), 46, "{}", stdout(&o));
    assert_all(&stdout(&o), &["check  knowledge  failed"]);
    // What is left may refer to a deleted file, so its name asks for validation too.
    fs::remove_file(&owners).unwrap();
    let args = ["--root", w.kb.to_str().unwrap(), "check", "--plan"];
    let o = w.sb.kb(
        &w.kb,
        &[&args[..], &["project/registry/owners.toml"]].concat(),
        &[],
    );
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_all(
        &stdout(&o),
        &[
            "check  knowledge  would validate project",
            "note: skipped, deleted",
        ],
    );
}

/// Deadlines, signals and lost parents: what kb does with a command that has not ended.
#[cfg(unix)]
mod stopping {
    use super::*;
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// Reports `ready` through a file, and `cleaned` when it is told to stop.
    const TIDY: &str = "#!/bin/sh
# SYNTHETIC long-running command that cleans up when it is told to stop.
[ \"$1\" = warm ] && exit 0
d=$(dirname \"$0\")
trap 'echo cleaned > \"$d/cleaned\"; exit 0' TERM INT HUP
echo 'step one'
echo $$ > \"$d/pid.tmp\"
mv \"$d/pid.tmp\" \"$d/pid\"
while :; do sleep 0.05; done
";
    /// Ignores every request to stop, as does the child it starts.
    const STUBBORN: &str = "#!/bin/sh
d=$(dirname \"$0\")
trap '' TERM INT HUP
echo 'step one'
sleep 300 &
echo $! > \"$d/pid.tmp\"
mv \"$d/pid.tmp\" \"$d/pid\"
wait
";

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn pid_of(w: &World) -> i32 {
        let path = w.kb.join("fake/pid");
        wait_for("the command to start", || path.exists());
        fs::read_to_string(path).unwrap().trim().parse().unwrap()
    }

    fn is_gone(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(pid, 0) != 0 }
    }

    fn signal(child: &Child, signal: i32) {
        // SAFETY: the child is ours and not reaped yet.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
    }

    impl World {
        fn command(&self, program: &Path, args: &[&str]) -> Command {
            let mut command = Command::new(program);
            command.current_dir(&self.host).args(args);
            common::isolated_env(&mut command, &self.sb.home());
            command.stdout(Stdio::null()).stderr(Stdio::piped());
            // Whoever runs the tests may ignore signals (nohup, a background job), and kb
            // and shells honor what they inherit.
            // SAFETY: signal is async-signal-safe.
            unsafe {
                command.pre_exec(|| {
                    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                        libc::signal(signal, libc::SIG_DFL);
                    }
                    Ok(())
                })
            };
            command
        }
    }

    #[test]
    fn a_signal_reaches_the_command_and_kb_exits_with_it() {
        let check = tool("job", "command", "run = []\npaths = [\"**/*.kt\"]");
        let runs = [
            (tool("job", "exec", ""), vec!["run", "job"]),
            (check, vec!["check", "app/Main.kt"]),
        ];
        for (spec, args) in runs {
            for sent in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                let w = World::new(std::slice::from_ref(&spec));
                w.script("job", TIDY);
                let mut kb = w
                    .command(&common::kb_bin(), &w.args(&args))
                    .spawn()
                    .unwrap();
                let pid = pid_of(&w);
                signal(&kb, sent);
                let status = kb.wait().unwrap();
                assert_eq!(status.code(), Some(128 + sent), "{status:?}");
                assert!(w.kb.join("fake/cleaned").exists(), "time to clean up");
                assert!(is_gone(pid), "nothing is left running");
                let mut text = String::new();
                kb.stderr.take().unwrap().read_to_string(&mut text).unwrap();
                let [log] = &w.logs()[..] else {
                    panic!("one log: {:?}", w.logs())
                };
                assert_all(&text, &["was stopped by signal", log.to_str().unwrap()]);
                assert!(fs::read_to_string(log).unwrap().starts_with("step one\n"));
            }
        }
    }

    #[test]
    fn a_command_that_ignores_the_signal_is_killed_with_its_children() {
        let w = World::new(&[tool("job", "exec", "")]);
        w.script("job", STUBBORN);
        let mut kb = w
            .command(&common::kb_bin(), &w.args(&["run", "job"]))
            .spawn()
            .unwrap();
        let child = pid_of(&w);
        signal(&kb, libc::SIGTERM);
        assert_eq!(kb.wait().unwrap().code(), Some(128 + libc::SIGTERM));
        wait_for("the child to end", || is_gone(child));
    }

    #[test]
    fn a_command_ends_when_the_shell_above_kb_is_killed() {
        // Long after the test has given up, so that the deadline cannot be what ends it.
        let w = World::new(&[tool("job", "exec", "timeout_seconds = 3600")]);
        w.script("job", TIDY);
        let kb = common::kb_bin();
        // `; true` keeps the shell as the parent of kb instead of replacing itself.
        let line = "\"$@\"; true";
        let mut args = vec!["-c", line, "sh", kb.to_str().unwrap()];
        args.extend(w.args(&["run", "job"]));
        let mut shell = w.command(Path::new("/bin/sh"), &args).spawn().unwrap();
        let pid = pid_of(&w);
        signal(&shell, libc::SIGKILL);
        shell.wait().unwrap();
        wait_for("the command to end", || is_gone(pid));
        assert!(w.kb.join("fake/cleaned").exists());

        // nohup, or a background job of a script: meant to outlive the shell.
        for line in ["trap '' HUP; \"$@\"; true", "\"$@\" & wait"] {
            let w = World::new(&[tool("job", "exec", "")]);
            w.script("job", TIDY);
            let mut args = vec!["-c", line, "sh", kb.to_str().unwrap()];
            args.extend(w.args(&["run", "job"]));
            let mut shell = w.command(Path::new("/bin/sh"), &args).spawn().unwrap();
            let pid = pid_of(&w);
            signal(&shell, libc::SIGKILL);
            shell.wait().unwrap();
            std::thread::sleep(Duration::from_millis(500));
            assert!(!is_gone(pid), "{line}");
            // SAFETY: the synthetic command of this test, seen alive just now.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            wait_for("the command to end", || is_gone(pid));
        }
    }

    #[test]
    fn a_command_does_not_start_once_the_shell_above_kb_is_gone() {
        // kb asks for the version of the tool first, and the shell is killed meanwhile.
        let spec = "capabilities = [\"job\"]\nargs = [\"{args}\"]";
        let w = World::new(&[tool("job", "exec", spec)]);
        w.script(
            "job",
            "#!/bin/sh
d=$(dirname \"$0\")
[ \"$1\" = --version ] || { echo started > \"$d/started\"; exit 0; }
echo $PPID > \"$d/pid.tmp\"
mv \"$d/pid.tmp\" \"$d/pid\"
while [ ! -e \"$d/go\" ]; do sleep 0.05; done
echo 'job 1.0'
",
        );
        let kb = common::kb_bin();
        let mut args = vec!["-c", "\"$@\"; true", "sh", kb.to_str().unwrap()];
        args.extend(w.args(&["run", "job"]));
        let mut shell = w.command(Path::new("/bin/sh"), &args).spawn().unwrap();
        let kb = pid_of(&w);
        signal(&shell, libc::SIGKILL);
        let mut messages = shell.stderr.take().unwrap();
        shell.wait().unwrap();
        write(&w.kb.join("fake/go"), "");
        // The pipe closes when kb has ended.
        let mut text = String::new();
        messages.read_to_string(&mut text).unwrap();
        wait_for("kb to end", || is_gone(kb));
        assert_all(&text, &["was stopped by signal 1"]);
        assert!(!w.kb.join("fake/started").exists());
    }

    #[test]
    fn the_log_of_a_running_command_outlives_many_newer_ones() {
        let w = World::new(&[tool("job", "exec", ""), tool("quick", "exec", "")]);
        w.script(
            "job",
            "#!/bin/sh
echo 'error: early'
while [ ! -e \"$(dirname \"$0\")/go\" ]; do sleep 0.05; done
echo end
exit 4
",
        );
        w.prints("quick", "done\n", "", 0);
        let mut kb = w.command(&common::kb_bin(), &w.args(&["run", "job"]));
        let kb = kb.stdout(Stdio::piped()).spawn().unwrap();
        wait_for("the log", || !w.logs().is_empty());
        // Logs of other calls that have ended: no process has this id.
        for i in 0..40 {
            let name = format!(".cache/runs/{i:013}-{}-0-quick.log", u32::MAX);
            write(&w.kb.join(name), "done\n");
        }
        assert_eq!(code(&w.kb(&["run", "quick"])), 0);
        assert!(w.logs().len() <= 31, "old logs are removed");
        write(&w.kb.join("fake/go"), "");
        let o = kb.wait_with_output().unwrap();
        assert_eq!(code(&o), 47);
        let log = fs::read_to_string(log_path(&stdout(&o), "job")).unwrap();
        assert_eq!(log, "error: early\nend\n");
    }

    #[test]
    fn a_deadline_keeps_what_was_printed() {
        let deadline = "timeout_seconds = 5";
        let w = World::new(&[
            tool("job", "exec", deadline),
            tool(
                "slow",
                "command",
                &format!("run = []\npaths = [\"**/*.kt\"]\n{deadline}"),
            ),
        ]);
        for name in ["job", "slow"] {
            w.script(name, TIDY);
            // The first start of a new program can take seconds on a busy macOS machine.
            let program = w.kb.join("fake").join(name);
            assert!(w.command(&program, &["warm"]).status().unwrap().success());
        }
        let o = w.kb(&["run", "job"]);
        assert_eq!(code(&o), 47, "{}", stderr(&o));
        assert_all(&stdout(&o), &["output  step one", "full output of job: "]);
        assert_all(
            &stderr(&o),
            &["`job` exceeded its deadline of 5 s and was stopped"],
        );
        assert!(w.kb.join("fake/cleaned").exists(), "time to clean up");
        let o = w.kb(&["check", "app/Main.kt"]);
        assert_eq!(code(&o), 46);
        assert_all(
            &stdout(&o),
            &[
                "check  slow  error: exceeded its deadline of 5 s",
                "output  slow  step one",
            ],
        );
    }

    #[test]
    fn a_process_the_command_leaves_behind_does_not_hold_the_answer() {
        let w = World::new(&[tool("job", "exec", "")]);
        w.script(
            "job",
            "#!/bin/sh\nsleep 300 &\necho $! > \"$(dirname \"$0\")/pid\"\necho started\n",
        );
        let started = Instant::now();
        let o = w.kb(&["run", "job"]);
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "it did not wait"
        );
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        assert_all(&stdout(&o), &["item  started", "still holds its output"]);
        let left = pid_of(&w);
        assert!(
            !is_gone(left),
            "what the command started is its own business"
        );
        // SAFETY: the synthetic process of this test, seen alive just now.
        unsafe { libc::kill(left, libc::SIGKILL) };
    }

    #[test]
    fn a_command_killed_by_a_signal_says_so() {
        let w = World::new(&[tool("job", "exec", "")]);
        w.script("job", "#!/bin/sh\necho partial\nkill -9 $$\n");
        let v = json(&w.kb(&["--json", "run", "job"]));
        assert_eq!(v["error"]["message"], "`job` was killed by signal 9");
        assert_eq!(v["error"]["details"]["signal"], 9);
        assert_eq!(details(&v, "output"), ["partial"]);
    }

    #[test]
    fn output_beyond_the_memory_limit_does_not_stop_the_command() {
        let w = World::new(&[
            tool("job", "exec", ""),
            tool("facts", "exec", "output = \"json\""),
        ]);
        // 17 MB on stderr, then the last step.
        let noisy = "#!/bin/sh\necho 'error: the first line' >&2\nyes 'a line of eighteen' | head -n 900000 >&2\necho 'the last step' >&2\nexit 5\n";
        w.script("job", noisy);
        let o = w.kb(&["run", "job"]);
        assert_eq!(code(&o), 47, "{}", stderr(&o));
        let text = stdout(&o);
        assert_all(
            &text,
            &[
                "error: the first line",
                "output  the last step",
                " of 900002 ",
                "note: kb read only the first and last 8 MiB of stderr",
            ],
        );
        assert_all(
            &stderr(&o),
            &["hint: the log holds the full output: search it"],
        );
        let log = log_path(&text, "job");
        assert!(fs::metadata(&log).unwrap().len() > 17_000_000);
        w.script(
            "facts",
            "#!/bin/sh\nyes 'a line of eighteen' | head -n 900000\n",
        );
        let o = w.kb(&["run", "facts"]);
        assert_eq!(code(&o), 65);
        assert_all(
            &stderr(&o),
            &["more than 16 MiB of JSON", "the output is in "],
        );
    }
}
