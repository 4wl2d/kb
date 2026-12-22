//! CodeGraph adapter over the code root's live index (`.codegraph/` of the host).
//!
//! Interactive lookups use the index the developer already keeps, brought up to date by the
//! tool's incremental `sync` (registry `sync = "auto"`, the default), so answers describe
//! the current work tree. The sync is left out only when nothing it would look at changed
//! since the last complete one ([`freshness`]). kb never creates the index: a missing index
//! makes the tool unavailable for this code root and routing falls back. The tool walks up
//! to the nearest index, so one that belongs to another directory counts as missing. The
//! commit-bound `kb.code.v1` path (ADR 0011) remains for historical and composed context.

mod freshness;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::exec::{self, ExecRequest, exit_reason};
use super::{
    CodeQuery, Outcome, Probe, Registry, Roots, ToolSpec, rel_to_code, resolve_program, tool_env,
    version_name,
};
use crate::answer::{Item, Source};
use crate::error::{KbError, Result};
use crate::model::tools::{AdapterKind, Capability, SyncMode};
use crate::process::{Captured, Limits, capture};
use crate::util::PathExt;

/// Deadline of one `sync` unless the registry sets `timeout_seconds`: a sync killed halfway
/// leaves an index that is neither the old nor the new one.
const SYNC_SECONDS: u64 = 300;
/// How long a sync is retried while another process works on the index.
const BUSY_PATIENCE: Duration = Duration::from_secs(20);
const STDOUT_BYTES: usize = 16 * 1024 * 1024;
/// `impact` prints every edge between the affected symbols.
const IMPACT_STDOUT_BYTES: usize = 128 * 1024 * 1024;
/// Hits asked for when the usual number may have cut off the wanted definition.
const WIDE_LIMIT: usize = 1000;

/// Index state of the code root as `codegraph status --json` reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexState {
    /// An index exists for exactly this code root.
    pub initialized: bool,
    pub complete: bool,
    pub pending_changes: u64,
    pub pending_refs: u64,
    /// The tool as answers name it, e.g. `codegraph 1.6.2`.
    pub version: Option<String>,
    /// The other directory whose index the tool would answer from.
    pub elsewhere: Option<String>,
}

impl IndexState {
    pub fn describe(&self, synced: bool) -> String {
        if !self.initialized {
            return "no index".into();
        }
        let mut s = String::from(if synced {
            "index synced"
        } else {
            "index as is"
        });
        if self.pending_changes > 0 {
            s.push_str(&format!(
                ", {} file change(s) not indexed",
                self.pending_changes
            ));
        }
        s.push_str(if self.complete && self.pending_refs == 0 {
            ", complete"
        } else {
            ", incomplete"
        });
        s
    }

    /// Complete, with nothing left to index.
    fn current(&self) -> bool {
        self.initialized && self.complete && self.pending_changes == 0 && self.pending_refs == 0
    }

    /// The end of a message about a missing index when the tool found another one.
    pub fn borrowed(&self) -> String {
        self.elsewhere
            .as_ref()
            .map(|other| format!("; the index in {other} describes another tree"))
            .unwrap_or_default()
    }
}

fn parse_status(v: &Value, roots: &Roots) -> IndexState {
    let pending = &v["pendingChanges"];
    let changes = ["added", "modified", "removed"]
        .iter()
        .map(|k| pending[k].as_u64().unwrap_or(0))
        .sum();
    let initialized = v["initialized"].as_bool().unwrap_or(false);
    let project = s(v, "projectPath").filter(|path| !same_directory(Path::new(path), &roots.code));
    let elsewhere = project
        .or_else(|| s(&v["worktreeMismatch"], "indexRoot"))
        .filter(|_| initialized)
        .map(str::to_string);
    IndexState {
        initialized: initialized && elsewhere.is_none() && v["worktreeMismatch"].is_null(),
        complete: v["index"]["state"].as_str() == Some("complete"),
        pending_changes: changes,
        pending_refs: v["index"]["pendingRefs"].as_u64().unwrap_or(0),
        version: None,
        elsewhere,
    }
}

fn same_directory(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonical(), b.canonical()), (Ok(a), Ok(b)) if a == b)
}

/// The index database of the code root. CodeGraph takes another directory name than
/// `.codegraph` from `CODEGRAPH_DIR`.
fn database_file(tool: &ToolSpec, roots: &Roots) -> PathBuf {
    let name = tool
        .env
        .get("CODEGRAPH_DIR")
        .cloned()
        .or_else(|| std::env::var("CODEGRAPH_DIR").ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty() && name != "." && !name.contains(".."))
        .filter(|name| !name.contains(['/', '\\']))
        .unwrap_or_else(|| {
            directory_name(&roots.code, on_windows_drive(&roots.code) && under_wsl()).into()
        });
    roots.code.join(name).join("codegraph.db")
}

/// Under WSL, the index of a checkout on a Windows drive may be kept apart from the one that
/// CodeGraph for Windows has in the same directory. CodeGraph then prefers its own.
fn directory_name(root: &Path, shared_with_windows: bool) -> &'static str {
    if shared_with_windows && root.join(".codegraph-wsl").is_dir() {
        ".codegraph-wsl"
    } else {
        ".codegraph"
    }
}

/// Is `path` below `/mnt/<drive letter>`?
fn on_windows_drive(path: &Path) -> bool {
    let mut parts = path.iter().skip(1).map(|part| part.as_encoded_bytes());
    path.has_root()
        && parts.next() == Some(b"mnt")
        && matches!(parts.next(), Some([drive]) if drive.is_ascii_alphabetic())
}

fn under_wsl() -> bool {
    cfg!(target_os = "linux")
        && (["WSL_DISTRO_NAME", "WSL_INTEROP"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
            || std::fs::read_to_string("/proc/version").is_ok_and(|kernel| {
                let kernel = kernel.to_lowercase();
                kernel.contains("microsoft") || kernel.contains("wsl")
            }))
}

/// Does the code root itself have an index? Read from the database file, no process runs.
pub fn index_present(tool: &ToolSpec, roots: &Roots) -> bool {
    std::fs::metadata(database_file(tool, roots)).is_ok_and(|md| md.is_file() && md.len() > 0)
}

/// The command that does `action` (`init`, `sync`, `index`) for the code root: the project
/// capability registered for the same program and directory, else the tool's own command.
pub fn maintenance(registry: &Registry, program: &Path, roots: &Roots, action: &str) -> String {
    let own = program.canonical().ok();
    let registered = registry
        .config
        .tools
        .iter()
        .filter(|t| {
            t.adapter == AdapterKind::Exec && t.args.first().is_some_and(|first| first == action)
        })
        .filter(|t| {
            let theirs = t
                .program
                .as_deref()
                .and_then(|program| resolve_program(program, roots))
                .and_then(|program| program.canonical().ok());
            own.is_some() && theirs == own && for_code_root(t, roots)
        })
        .flat_map(|t| &t.capabilities)
        .find(|name| Capability::routed(name).is_none());
    let root = roots.code.display();
    match registered {
        Some(name) => format!("kb run {name}"),
        None if action == "init" => format!("codegraph init --yes {root}"),
        None => format!("codegraph {action} {root}"),
    }
}

/// Does a registered command work on the code root? It runs there, so without a path it does.
fn for_code_root(tool: &ToolSpec, roots: &Roots) -> bool {
    exec::expand(tool, roots, &ExecRequest::default()).is_ok_and(|args| {
        args.iter()
            .skip(1)
            .filter(|arg| !arg.starts_with('-'))
            .all(|path| same_directory(&roots.code.join(path), &roots.code))
    })
}

fn json_of<T: DeserializeOwned>(out: &Captured, what: &str) -> Result<Option<T>> {
    if out.exit_code != 0 {
        return Err(KbError::invalid_input(format!(
            "codegraph {what} {}",
            exit_reason(out.exit_code, &out.stderr)
        )));
    }
    match serde_json::from_slice(&out.stdout) {
        Ok(answer) => Ok(Some(answer)),
        // A symbol the index does not know is reported as plain text, not JSON.
        Err(_) if !matches!(out.stdout.trim_ascii_start(), [b'{' | b'[', ..]) => Ok(None),
        Err(e) => Err(KbError::invalid_input(format!(
            "codegraph {what} printed JSON kb does not understand: {}",
            crate::answer::clip(&crate::git::redact(&e.to_string()), 160)
        ))),
    }
}

/// `codegraph status <root> --json`: the one place that decides whether an index answers
/// for this code root.
pub fn status(tool: &ToolSpec, program: &Path, roots: &Roots) -> Result<IndexState> {
    let root = roots.code.display().to_string();
    let args = ["status".into(), root, "--json".into()];
    let deadline = Duration::from_secs(tool.timeout());
    let out = run(tool, program, roots, &args, deadline, STDOUT_BYTES)?;
    let v: Value = json_of(&out, "status")?
        .ok_or_else(|| KbError::invalid_input("codegraph status printed no JSON"))?;
    let mut state = parse_status(&v, roots);
    state.version = s(&v, "version").map(|version| version_name(program, version));
    Ok(state)
}

fn run(
    tool: &ToolSpec,
    program: &Path,
    roots: &Roots,
    args: &[String],
    timeout: Duration,
    stdout: usize,
) -> Result<Captured> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(&roots.code);
    tool_env(&mut cmd);
    // `codegraph status` runs `git status`, which would otherwise write the refreshed Git
    // index: a change of the work tree for `freshness`.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.envs(&tool.env);
    let limits = Limits {
        timeout,
        stdout,
        stderr: 1024 * 1024,
    };
    capture(&mut cmd, &[], limits)
}

/// The index of one code root and the tool that keeps it.
struct Index<'a> {
    registry: &'a Registry,
    tool: &'a ToolSpec,
    program: PathBuf,
    roots: &'a Roots,
}

/// An index that may be queried, and what the answer says about it.
struct Ready {
    version: Option<String>,
    state: String,
    pending_changes: u64,
    note: Option<String>,
}

impl Ready {
    fn new(state: &IndexState, synced: bool) -> Ready {
        let pending = (state.pending_changes > 0).then(|| {
            format!(
                "{} changed file(s) are not in the index{}",
                state.pending_changes,
                if synced { "" } else { " (sync = \"never\")" }
            )
        });
        Ready {
            version: state.version.clone(),
            state: state.describe(synced),
            pending_changes: state.pending_changes,
            note: pending,
        }
    }
}

impl Index<'_> {
    fn status(&self) -> Result<IndexState> {
        let state = status(self.tool, &self.program, self.roots)?;
        if state.initialized {
            return Ok(state);
        }
        let create = maintenance(self.registry, &self.program, self.roots, "init");
        let aside = if create.starts_with("kb run ") {
            ""
        } else {
            " (kb never creates tool indexes)"
        };
        Err(KbError::invalid_input(format!(
            "no CodeGraph index in {}; create it with `{create}`{aside}{}",
            self.roots.code.display(),
            state.borrowed()
        )))
    }

    /// Bring the index up to date with the work tree, unless it is known to be.
    fn prepare(&self) -> Result<Ready> {
        if self.tool.sync.unwrap_or_default() == SyncMode::Never {
            return Ok(Ready::new(&self.status()?, false));
        }
        // One budget for the wait and the sync.
        let asked = SystemTime::now();
        let deadline = Instant::now() + self.sync_time();
        let root = &self.roots.code;
        let present = index_present(self.tool, self.roots);
        if !present {
            // The usual end; an index under a name kb does not know is synced every time.
            self.status()?;
        }
        let file = database_file(self.tool, self.roots);
        let cache = freshness::Cache::new(&crate::env::cache_dir(&self.roots.kb), root);
        let digest = |submodules: &[String]| freshness::digest(root, &self.program, submodules);
        let synced = || {
            let version = cache.synced(freshness::database(&file).as_deref(), digest)?;
            Some(Ready {
                version,
                state: "index synced, complete".into(),
                pending_changes: 0,
                note: None,
            })
        };
        if let Some(ready) = synced() {
            return Ok(ready);
        }
        // Parallel lookups share one sync: whoever waited looks again, and otherwise takes
        // the outcome of a sync that left no record.
        let turn = cache.turn(deadline);
        if turn.waited
            && let Some(ready) = synced()
        {
            return Ok(ready);
        }
        let shared = if turn.gave_up() {
            Some(Err(self.overlong()))
        } else {
            turn.outcome_since(asked)
        };
        let mut before = None;
        let outcome = match shared {
            Some(outcome) => {
                drop(turn);
                outcome
            }
            None => {
                before = present
                    .then(|| freshness::submodules(root))
                    .flatten()
                    .and_then(|submodules| Some((digest(&submodules)?, submodules)));
                let began = SystemTime::now();
                let outcome = self.sync(deadline);
                turn.ended(began, &outcome);
                outcome
            }
        };
        if let Err(failure) = outcome {
            // The index may be up to date all the same, e.g. through the other process.
            return match self.status() {
                Ok(state) if state.current() => Ok(Ready {
                    note: Some(format!(
                        "{failure}; the index reports nothing left to index and was queried as it is"
                    )),
                    ..Ready::new(&state, false)
                }),
                _ => Err(KbError::invalid_input(failure)),
            };
        }
        let database = freshness::database(&file);
        let state = self.status()?;
        if let (Some((before, submodules)), Some(database)) = (before, database)
            && state.current()
            && digest(&submodules).as_ref() == Some(&before)
            && freshness::database(&file).as_ref() == Some(&database)
        {
            cache.record(before, submodules, database, state.version.clone());
        }
        Ok(Ready::new(&state, true))
    }

    fn sync_time(&self) -> Duration {
        Duration::from_secs(self.tool.timeout_seconds.unwrap_or(SYNC_SECONDS))
    }

    /// `codegraph sync <root>`. Another process may hold the index: the tool then fails at
    /// once, and is asked again for a while.
    fn sync(&self, deadline: Instant) -> freshness::Outcome {
        let args = ["sync".into(), self.roots.code.display().to_string()];
        let mut busy_since = None;
        let mut pause = Duration::from_millis(100);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.overlong());
            }
            let (tool, program) = (self.tool, &self.program);
            let out = run(tool, program, self.roots, &args, left, STDOUT_BYTES).map_err(|e| {
                if e.details["kind"] == "timeout" {
                    self.overlong()
                } else {
                    e.message
                }
            })?;
            if out.exit_code == 0 {
                return Ok(());
            }
            let again = is_busy(&out.stderr)
                && busy_since.get_or_insert_with(Instant::now).elapsed() + pause < BUSY_PATIENCE
                && Instant::now() + pause < deadline;
            if !again {
                let reason = exit_reason(out.exit_code, &out.stderr);
                return Err(format!("codegraph sync {reason}"));
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_secs(1));
        }
    }

    fn overlong(&self) -> String {
        format!(
            "codegraph sync did not finish in {} s; run `{}` once or raise the tool's timeout_seconds",
            self.sync_time().as_secs(),
            maintenance(self.registry, &self.program, self.roots, "sync")
        )
    }

    /// Run one lookup command; `None` when the index does not know the symbol.
    fn ask<T: DeserializeOwned>(
        &self,
        args: &[String],
        stdout: usize,
        outcome: &mut Outcome,
    ) -> Result<Option<T>> {
        let deadline = Duration::from_secs(self.tool.timeout());
        let out = run(self.tool, &self.program, self.roots, args, deadline, stdout)?;
        let answer = json_of(&out, &args[0])?;
        if answer.is_none()
            && let Some(suggestion) = missing_symbol_suggestion(&out.stdout)
        {
            outcome.notes.push(suggestion);
        }
        Ok(answer)
    }
}

/// Did a sync fail because another process holds the index?
fn is_busy(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    [
        "could not acquire the file lock",
        "rebuild of this index is in progress",
        "retry when the rebuild finishes",
    ]
    .iter()
    .any(|reason| text.contains(reason))
}

pub fn query(
    registry: &Registry,
    tool: &ToolSpec,
    probe: &Probe,
    roots: &Roots,
    q: &CodeQuery,
) -> Result<Outcome> {
    let index = Index {
        registry,
        tool,
        program: PathBuf::from(probe.program.as_deref().unwrap_or("codegraph")),
        roots,
    };
    let ready = index.prepare()?;
    let mut outcome = Outcome::new(Source {
        id: tool.id.clone(),
        adapter: "codegraph".into(),
        version: ready.version,
        state: ready.state,
    });
    outcome.notes.extend(ready.note);
    let args = |command: &str, options: &[(&str, Option<String>)]| -> Vec<String> {
        let root = roots.code.display().to_string();
        let mut args = vec![command.into(), q.name.clone()];
        for (option, value) in options {
            if let Some(value) = value {
                args.extend([option.to_string(), value.clone()]);
            }
        }
        args.extend(["--path".into(), root, "--json".into()]);
        args
    };
    match q.capability {
        Capability::Sym => {
            let usual = (q.limit * 3).max(20);
            // The tool cannot filter by file: ask for enough to filter here.
            let mut limit = if q.file.is_some() { WIDE_LIMIT } else { usual };
            loop {
                let options = [
                    ("--limit", Some(limit.to_string())),
                    ("--kind", q.kind.clone()),
                ];
                let Some(hits) = index.ask::<Vec<Value>>(
                    &args("query", &options),
                    STDOUT_BYTES,
                    &mut outcome,
                )?
                else {
                    break;
                };
                if hits.len() >= limit && limit < WIDE_LIMIT {
                    limit = WIDE_LIMIT;
                    continue;
                }
                definitions(&mut outcome, &hits, roots, q);
                if !outcome.found {
                    outcome.items.truncate(usual);
                }
                if hits.len() >= limit {
                    outcome.notes.push(format!(
                        "only the first {limit} matches in the index were looked at; there may be more definitions"
                    ));
                }
                break;
            }
        }
        Capability::Callers => {
            let options = [
                ("--limit", Some(q.limit.to_string())),
                ("--file", q.file.clone()),
            ];
            if let Some(v) = index.ask(&args("callers", &options), STDOUT_BYTES, &mut outcome)? {
                callers(&mut outcome, &v, roots);
            }
            if ready.pending_changes > 0 {
                outcome.call_site = None;
            }
        }
        Capability::Impact => {
            let options = [
                ("--depth", Some(q.depth.to_string())),
                ("--file", q.file.clone()),
            ];
            let args = args("impact", &options);
            if let Some(v) = index.ask(&args, IMPACT_STDOUT_BYTES, &mut outcome)? {
                impact(&mut outcome, v, roots);
            }
        }
        _ => return Err(KbError::internal("codegraph cannot answer this capability")),
    }
    Ok(outcome)
}

/// CodeGraph emits a plain-text miss even when `--json` is present.
fn missing_symbol_suggestion(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    let names = text
        .lines()
        .find_map(|line| line.split_once(" — did you mean: "))?
        .1
        .trim();
    (!names.is_empty()).then(|| {
        format!(
            "CodeGraph suggests {}",
            crate::answer::clip(&crate::git::redact(names), 160)
        )
    })
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|x| !x.is_empty())
}

fn line(v: &Value, key: &str) -> Option<u32> {
    v[key].as_u64().and_then(|n| u32::try_from(n).ok())
}

/// Exact name or qualified-name match (`Type::name`, `pkg.name`, ...). The index and the
/// user may separate the parts of a name differently (`::`, `/`, `.`).
pub fn exact(name: &str, qualified: Option<&str>, wanted: &str) -> bool {
    let dotted = |name: &str| name.replace("::", ".").replace('/', ".");
    let wanted = dotted(wanted);
    dotted(name) == wanted
        || qualified.is_some_and(|q| {
            dotted(q)
                .strip_suffix(&wanted)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
}

fn definitions(outcome: &mut Outcome, hits: &[Value], roots: &Roots, q: &CodeQuery) {
    let mut exact_items = Vec::new();
    let mut similar = Vec::new();
    for hit in hits {
        let node = &hit["node"];
        let Some(name) = s(node, "name") else {
            continue;
        };
        let Some(path) = s(node, "filePath") else {
            continue;
        };
        let kind = s(node, "kind").unwrap_or("symbol");
        if kind == "import" && q.kind.as_deref() != Some("import") {
            continue;
        }
        let path = rel_to_code(roots, path);
        if q.file.as_deref().is_some_and(|f| !path.contains(f)) {
            continue;
        }
        let qualified = s(node, "qualifiedName");
        let item = Item::new("definition", &outcome.source.id)
            .name(qualified.unwrap_or(name))
            .at(path, line(node, "startLine"))
            .span(line(node, "endLine"))
            .detail(format!("{kind} {}", s(node, "signature").unwrap_or("")));
        if exact(name, qualified, &q.name) {
            exact_items.push(item);
        } else {
            similar.push(item);
        }
    }
    outcome.found = !exact_items.is_empty();
    if outcome.found {
        outcome.items = exact_items;
        return;
    }
    if !similar.is_empty() {
        outcome.notes.push(format!(
            "no exact definition of `{}`; similar symbols follow",
            q.name
        ));
    }
    for i in &mut similar {
        i.kind = "similar".into();
    }
    outcome.items = similar;
}

/// What the tool did with the name: several definitions, or a `--file` that fits none of
/// them, in which case it answers for all.
fn ambiguity(outcome: &mut Outcome, targets: usize, ambiguous: bool, filtered_out: Option<&str>) {
    if let Some(note) = filtered_out {
        let note = crate::git::redact(note);
        outcome.notes.push(crate::answer::clip(&note, 240));
    }
    if ambiguous || targets > 1 {
        outcome.notes.push(format!(
            "{targets} definitions share this name; narrow with --file"
        ));
    }
}

fn callers(outcome: &mut Outcome, v: &Value, roots: &Roots) {
    let targets = v["targets"].as_array().map_or(0, Vec::len);
    outcome.found = targets > 0;
    ambiguity(
        outcome,
        targets,
        v["ambiguous"].as_bool() == Some(true),
        s(v, "note").filter(|_| v["filteredOut"].as_bool() == Some(true)),
    );
    let mut seen = BTreeSet::new();
    for def in v["definitions"].as_array().into_iter().flatten() {
        let edges = def["edges"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for c in def["callers"].as_array().into_iter().flatten() {
            let Some(path) = s(c, "filePath") else {
                continue;
            };
            let path = rel_to_code(roots, path);
            let id = s(c, "id");
            let mut matching_edges = edges
                .iter()
                .filter(|e| id.is_some() && s(e, "source") == id);
            let call_site = matching_edges
                .clone()
                .filter(|e| s(e, "kind") == Some("calls"))
                .find_map(|e| line(e, "line").filter(|&n| n > 0));
            let call_line = call_site
                .or_else(|| matching_edges.next().and_then(|e| line(e, "line")))
                .or_else(|| line(c, "startLine"));
            let rel = c["relationships"]
                .as_array()
                .map(|r| {
                    r.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let name = s(c, "name").unwrap_or("?").to_string();
            if !seen.insert((path.clone(), call_line, name.clone())) {
                continue;
            }
            if let Some(line) = call_site
                && outcome.call_site.is_none()
            {
                outcome.call_site = Some((path.clone(), line));
            }
            outcome.items.push(
                Item::new("caller", &outcome.source.id)
                    .name(name)
                    .at(path, call_line)
                    .detail(format!("{} {rel}", s(c, "kind").unwrap_or(""))),
            );
        }
    }
    // The list stops at the requested limit; the tool still counts every caller.
    if v["truncated"].as_bool() == Some(true) {
        outcome.total = v["total"].as_u64().and_then(|n| usize::try_from(n).ok());
    }
    if v["definitions"].as_array().is_none() {
        for c in v["callers"].as_array().into_iter().flatten() {
            let Some(path) = s(c, "filePath") else {
                continue;
            };
            outcome.items.push(
                Item::new("caller", &outcome.source.id)
                    .name(s(c, "name").unwrap_or("?"))
                    .at(rel_to_code(roots, path), line(c, "startLine"))
                    .detail(s(c, "kind").unwrap_or("")),
            );
        }
    }
}

/// The parts of `codegraph impact --json` an answer needs; the rest, mostly edges, can be
/// a hundred times as long.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Impact {
    #[serde(default)]
    targets: Vec<Node>,
    #[serde(default)]
    ambiguous: bool,
    #[serde(default)]
    filtered_out: bool,
    note: Option<String>,
    #[serde(default)]
    affected: Vec<Node>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    name: Option<String>,
    kind: Option<String>,
    file_path: Option<String>,
    start_line: Option<u32>,
}

impl Node {
    fn place(&self, roots: &Roots) -> Option<(String, Option<u32>)> {
        let path = self.file_path.as_deref().filter(|path| !path.is_empty())?;
        Some((rel_to_code(roots, path), self.start_line))
    }
}

fn impact(outcome: &mut Outcome, v: Impact, roots: &Roots) {
    let targets: BTreeSet<(String, Option<u32>)> =
        v.targets.iter().filter_map(|t| t.place(roots)).collect();
    outcome.found = !targets.is_empty();
    let filtered_out = v.note.as_deref().filter(|_| v.filtered_out);
    ambiguity(outcome, v.targets.len(), v.ambiguous, filtered_out);
    let mut files: BTreeSet<String> = targets.iter().map(|(path, _)| path.clone()).collect();
    let mut seen = targets;
    for node in v.affected {
        let Some((path, at)) = node.place(roots) else {
            continue;
        };
        files.insert(path.clone());
        if !seen.insert((path.clone(), at)) {
            continue;
        }
        outcome.items.push(
            Item::new("affected", &outcome.source.id)
                .name(node.name.unwrap_or_else(|| "?".into()))
                .at(path, at)
                .detail(node.kind.unwrap_or_default()),
        );
    }
    outcome.files = files.into_iter().collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::tests::abs;
    use serde_json::json;

    fn roots() -> Roots {
        Roots {
            kb: abs("/kb").into(),
            code: abs("/code").into(),
            repo: None,
            kb_mount: None,
        }
    }

    fn outcome() -> Outcome {
        Outcome::new(Source {
            id: "codegraph".into(),
            adapter: "codegraph".into(),
            version: None,
            state: "index synced, complete".into(),
        })
    }

    #[test]
    fn status_reports_pending_work() {
        let st = parse_status(
            &json!({"initialized": true, "pendingChanges": {"added": 1, "modified": 2, "removed": 0}, "index": {"state": "complete", "pendingRefs": 0}}),
            &roots(),
        );
        assert_eq!(
            st.describe(false),
            "index as is, 3 file change(s) not indexed, complete"
        );
        assert_eq!(
            parse_status(&json!({}), &roots()).describe(true),
            "no index"
        );
    }

    #[test]
    fn a_sync_without_time_left_did_not_finish() {
        let registry = Registry {
            config: crate::model::tools::ToolsConfig::defaults(),
            file: None,
        };
        let index = Index {
            registry: &registry,
            tool: &registry.config.tools[0],
            program: "no-such-program".into(),
            roots: &roots(),
        };
        // As after a long wait for the sync of another process.
        assert_eq!(index.sync(Instant::now()), Err(index.overlong()));
    }

    #[test]
    fn exact_matches_rank_before_similar_symbols() {
        let q = CodeQuery {
            capability: Capability::Sym,
            name: "refresh".into(),
            file: None,
            kind: None,
            depth: 2,
            limit: 10,
        };
        let hits = [
            json!({"node": {"name": "refreshAll", "kind": "function", "filePath": abs("/code/a.kt"), "startLine": 3, "endLine": 9}}),
            json!({"node": {"name": "pkg.refresh", "qualifiedName": "Source::pkg.refresh", "kind": "import", "filePath": abs("/code/a.kt"), "startLine": 1}}),
            json!({"node": {"name": "refresh", "qualifiedName": "TokenRefresher::refresh", "kind": "method", "filePath": abs("/code/b.kt"), "startLine": 40, "endLine": 80, "signature": "(): Token"}}),
        ];
        let mut o = outcome();
        definitions(&mut o, &hits, &roots(), &q);
        assert!(o.found);
        assert_eq!(o.items[0].name.as_deref(), Some("TokenRefresher::refresh"));
        assert_eq!(o.items[0].path.as_deref(), Some("b.kt"));
        assert_eq!(
            o.items.len(),
            1,
            "imports are not definitions and similar symbols are dropped on exact hits"
        );
        assert!(exact("x", Some("pkg.Type.x"), "x"));
        assert!(!exact("xy", Some("pkg.xy"), "y"));
    }

    #[test]
    fn a_qualified_name_matches_whatever_separates_its_parts() {
        let stored = Some("app/net::Client::refresh");
        for wanted in [
            "refresh",
            "Client.refresh",
            "Client::refresh",
            "net.Client.refresh",
            "app/net.Client::refresh",
        ] {
            assert!(exact("refresh", stored, wanted), "{wanted}");
        }
        for wanted in ["ient.refresh", "Server.refresh", "Client.refres", "Client"] {
            assert!(!exact("refresh", stored, wanted), "{wanted}");
        }
    }

    #[test]
    fn the_index_of_another_directory_is_no_index() {
        let t = tempfile::tempdir().unwrap();
        let nested = t.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let roots = Roots {
            code: nested.clone(),
            ..roots()
        };
        let status = |project: &Path, mismatch: Value| {
            let v = json!({"initialized": true, "projectPath": project, "worktreeMismatch": mismatch, "index": {"state": "complete"}});
            parse_status(&v, &roots)
        };
        assert!(status(&nested, Value::Null).current());
        assert!(status(&nested.join("."), Value::Null).current());
        let parent = status(t.path(), Value::Null);
        assert!(!parent.initialized && !parent.current());
        assert_eq!(parent.elsewhere, Some(t.path().display().to_string()));
        assert_eq!(parent.describe(false), "no index");
        let borrowed = status(
            &nested,
            json!({"worktreeRoot": nested, "indexRoot": "/main"}),
        );
        assert!(!borrowed.initialized);
        assert_eq!(borrowed.elsewhere.as_deref(), Some("/main"));
    }

    #[test]
    fn a_checkout_on_a_windows_drive_may_have_an_index_for_wsl() {
        for path in ["/mnt/c", "/mnt/D/work/app"] {
            assert!(on_windows_drive(Path::new(path)), "{path}");
        }
        for path in ["/mnt", "/mnt/wsl/app", "/home/mnt/c/app", "mnt/c", "/c/app"] {
            assert!(!on_windows_drive(Path::new(path)), "{path}");
        }
        let t = tempfile::tempdir().unwrap();
        assert_eq!(directory_name(t.path(), true), ".codegraph");
        std::fs::create_dir(t.path().join(".codegraph-wsl")).unwrap();
        assert_eq!(directory_name(t.path(), true), ".codegraph-wsl");
        assert_eq!(directory_name(t.path(), false), ".codegraph");
    }

    #[test]
    fn only_a_held_index_is_worth_another_sync() {
        for held in [
            "✗ Failed to sync: Sync could not acquire the file lock; retry when the index is available.",
            "✗ Failed to sync: A rebuild of this index is in progress; retry when it finishes.",
            "✗ Failed to sync: Sync could not open the rebuilt index yet; retry when the rebuild finishes.",
        ] {
            assert!(is_busy(held.as_bytes()), "{held}");
        }
        assert!(!is_busy(b"Failed to sync: the index must be rebuilt"));
    }

    #[test]
    fn codegraph_miss_keeps_its_spelling_suggestion() {
        let response = "ℹ Symbol \"refResh\" not found — did you mean: refresh, refreshAll?\n";
        assert_eq!(
            missing_symbol_suggestion(response.as_bytes()).as_deref(),
            Some("CodeGraph suggests refresh, refreshAll?")
        );
        assert_eq!(
            missing_symbol_suggestion("ℹ Symbol \"missing\" not found\n".as_bytes()),
            None
        );
    }

    #[test]
    fn callers_take_call_lines_from_edges() {
        let v = json!({
            "targets": [{"name": "fan_in", "filePath": "core/cli/src/code.rs", "startLine": 422}],
            "ambiguous": false,
            "definitions": [{
                "callers": [{"id": "f:1", "name": "run", "kind": "function", "filePath": "core/cli/src/cli/cmd_coverage.rs", "startLine": 11, "relationships": ["calls"]}],
                "edges": [
                    {"source": "f:1", "target": "f:0", "kind": "references", "line": 12},
                    {"source": "f:1", "target": "f:0", "kind": "calls", "line": 53}
                ],
                "truncated": false
            }]
        });
        let mut o = outcome();
        callers(&mut o, &v, &roots());
        assert!(o.found);
        assert_eq!(o.items.len(), 1);
        assert_eq!(o.total, None, "the list is complete");
        assert_eq!(o.items[0].line, Some(53));
        assert_eq!(o.items[0].detail.as_deref(), Some("function calls"));
        assert_eq!(
            o.call_site
                .as_ref()
                .map(|(path, line)| (path.as_str(), *line)),
            Some(("core/cli/src/cli/cmd_coverage.rs", 53))
        );
    }

    #[test]
    fn a_cut_caller_list_keeps_the_count_of_the_tool() {
        let v = json!({
            "targets": [{"name": "f", "filePath": "a.rs", "startLine": 4}],
            "filteredOut": true,
            "note": "no definition of \"f\" matches file \"b.rs\"",
            "definitions": [{
                "callers": [{"id": "g", "name": "g", "kind": "function", "filePath": "c.rs", "startLine": 1}],
                "edges": [],
                "total": 41,
                "truncated": true
            }],
            "total": 41,
            "truncated": true
        });
        let mut o = outcome();
        callers(&mut o, &v, &roots());
        assert_eq!((o.items.len(), o.total), (1, Some(41)));
        assert_eq!(o.notes, ["no definition of \"f\" matches file \"b.rs\""]);
    }

    #[test]
    fn impact_excludes_targets_and_collects_files() {
        let v = json!({
            "targets": [{"name": "fan_in", "filePath": "a.rs", "startLine": 4}],
            "affected": [
                {"name": "fan_in", "kind": "function", "filePath": "a.rs", "startLine": 4},
                {"name": "run", "kind": "function", "filePath": "b.rs", "startLine": 11},
                {"name": "dispatch", "kind": "function", "filePath": "c.rs", "startLine": 2}
            ]
        });
        let mut o = outcome();
        impact(&mut o, serde_json::from_value(v).unwrap(), &roots());
        assert_eq!(o.items.len(), 2);
        assert_eq!(o.files, ["a.rs", "b.rs", "c.rs"]);
    }
}
