//! Text search adapters: ripgrep, and the built-in `git grep` (tracked and untracked,
//! non-ignored files), which also serves as the lexical fallback for symbol requests.
//! Lexical answers are labelled `lexical`: a text match is not a resolved reference.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::json;

use super::{CodeQuery, Outcome, Probe, Roots, ToolSpec, run_tool, tool_env};
use crate::answer::{Item, Source};
use crate::error::{ErrorCode, KbError, Result};
use crate::model::tools::{AdapterKind, Capability};
use crate::process::{Captured, Limits, capture};

/// One repository text search.
#[derive(Debug, Clone)]
pub struct FindQuery {
    pub text: String,
    pub regex: bool,
    /// Files and directories of the code root to search, as they are; empty for all of it.
    pub paths: Vec<String>,
    /// Path globs to restrict the search (`!glob` excludes). Beside `paths` those that
    /// select have no `/`.
    pub globs: Vec<String>,
    /// Ignore letter case also for a text that holds an upper-case letter.
    pub ignore_case: bool,
    /// Matches the answer has room for: while fewer are found, a file with more matches
    /// than a broad search reads of it is searched again.
    pub wanted: usize,
}

impl FindQuery {
    /// Is the text a bare identifier? Its matches are ranked by what they say of the name.
    /// The words that open an import line are not: they ask for those lines.
    pub(crate) fn names_a_symbol(&self) -> bool {
        let mut chars = self.text.chars();
        !self.regex
            && !matches!(
                self.text.as_str(),
                "import" | "package" | "use" | "using" | "from"
            )
            && chars
                .next()
                .is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$'))
            && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
    }

    fn any_case(&self) -> bool {
        self.ignore_case || !self.text.chars().any(char::is_uppercase)
    }

    /// Where the text matches in a line, for showing that part of a long line. A regular
    /// expression is located without regard to case: which letters of it are literal is
    /// the search tool's decision.
    fn locator(&self) -> impl Fn(&str) -> Option<(usize, usize)> {
        let pattern = if self.regex {
            self.text.clone()
        } else {
            regex::escape(&self.text)
        };
        let re = regex::RegexBuilder::new(&pattern)
            .case_insensitive(self.regex || self.any_case())
            .build()
            .ok();
        move |line| re.as_ref()?.find(line).map(|m| (m.start(), m.end()))
    }
}

/// A match as `path`, 1-based `line` and the matched line's text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hit {
    pub path: String,
    pub line: u32,
    pub text: String,
}

/// Matching lines per file of a broad search: a file full of matches must not crowd out
/// the others.
const MATCHES_PER_FILE: usize = 20;
/// Matching lines per file when only the files with more than [`MATCHES_PER_FILE`] are
/// searched, because the answer has room for their other matches.
const MATCHES_IN_FULL: usize = 1000;
/// Lines per file read by the whole-word scan of a name: enough that nearly every
/// declaration below many uses of its name in one file is examined.
const SCAN_PER_FILE: usize = 200;
/// Bytes ripgrep prints of a matched line: enough to find the match in a long line of
/// prose or data, while a minified file stays small.
const MAX_LINE_BYTES: &str = "4000";
/// The same when so many long lines match that the first form exceeds the output limit.
const SHORT_LINE_BYTES: &str = "300";
/// Files named one by one to a further run; beyond that it searches like the first.
const FILES_NAMED: usize = 100;
/// Bytes ripgrep reads of a file at first. It recognises a binary file by a NUL byte in
/// what it has read before it prints a match.
const FIRST_READ: u64 = 64 * 1024;
/// Characters an item keeps of a matched line: one line of a minified file must not make
/// an answer megabytes large, in JSON either. Decisions are made on the whole line.
const MAX_HIT_TEXT: usize = 500;

/// The text of a matched line as an item carries it.
pub fn hit_detail(text: &str) -> String {
    crate::answer::clip(text, MAX_HIT_TEXT)
}

/// Keep the first `max` hits of every file and return the files that had more. The hits
/// are sorted by path.
fn cut_files(hits: &mut Vec<Hit>, max: usize) -> Vec<String> {
    let cut: Vec<String> = hits
        .chunk_by(|a, b| a.path == b.path)
        .filter(|rows| rows.len() > max)
        .map(|rows| rows[0].path.clone())
        .collect();
    if !cut.is_empty() {
        let mut kept = 0;
        let mut file = String::new();
        hits.retain(|hit| {
            if hit.path != file {
                file.clone_from(&hit.path);
                kept = 0;
            }
            kept += 1;
            kept <= max
        });
    }
    cut
}

/// Parse NUL-delimited output: git grep `path\0line\0text`, ripgrep `path\0line:text`.
pub fn parse_hits(stdout: &[u8]) -> Vec<Hit> {
    let text = String::from_utf8_lossy(stdout);
    let mut hits = Vec::new();
    for raw in text.lines() {
        let Some((path, rest)) = raw.split_once('\0') else {
            continue;
        };
        let (line, body) = match rest.split_once('\0') {
            Some(parts) => parts,
            None => match rest.split_once(':') {
                Some(parts) => parts,
                None => continue,
            },
        };
        let Ok(line) = line.parse() else { continue };
        hits.push(Hit {
            path: path.trim_start_matches("./").to_string(),
            line,
            text: body.trim().to_string(),
        });
    }
    hits.sort();
    hits.dedup();
    hits
}

fn source(tool: &ToolSpec, probe: &Probe, adapter: &str, state: &str) -> Source {
    Source {
        id: tool.id.clone(),
        adapter: adapter.into(),
        version: probe.version.clone(),
        state: state.into(),
    }
}

fn filename_rank(path: &str, needle: &str) -> u8 {
    let path = Path::new(path);
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if filename.to_lowercase() == needle {
        return 0;
    }
    let stem = stem.to_lowercase();
    if stem == needle {
        0
    } else if stem.starts_with(needle) {
        1
    } else if stem.contains(needle) {
        2
    } else {
        3
    }
}

/// Put one matching line per file before deeper hits. The input is already in
/// path and line order, which breaks filename-rank ties deterministically.
fn rank_files<'a>(hits: &'a [Hit], q: &FindQuery) -> Vec<&'a [Hit]> {
    let needle = (!q.regex
        && q.text
            .chars()
            .all(|c| c.is_alphanumeric() || "_-.".contains(c)))
    .then(|| q.text.to_lowercase());
    let mut files: Vec<_> = hits.chunk_by(|a, b| a.path == b.path).collect();
    if let Some(needle) = needle.as_deref() {
        files.sort_by_cached_key(|rows| filename_rank(&rows[0].path, needle));
    }
    files
}

/// An import or package line: it names a symbol without using it.
pub fn is_import(line: &str) -> bool {
    let mut words = line.split_whitespace();
    match words.next() {
        Some("import" | "package" | "use" | "using" | "#include" | "#import") => true,
        Some("pub" | "export") => matches!(words.next(), Some("use" | "import")),
        Some(first) if first.starts_with("pub(") => words.next() == Some("use"),
        Some("from") => words.any(|word| word == "import"),
        _ => false,
    }
}

/// Files that hold data rather than code or prose.
fn is_data(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some("json" | "jsonl" | "ndjson" | "lock" | "svg" | "csv" | "tsv" | "map" | "log" | "snap")
    )
}

/// Does the line tell about code rather than write it: a line of prose, or a comment?
/// Such a line may read like a declaration (`the class Store`).
fn is_prose(path: &str, line: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some("md" | "markdown" | "mdx" | "txt" | "rst" | "adoc")
    ) || ["//", "/*", "* ", "# ", "-- ", "<!--"]
        .iter()
        .any(|comment| line.starts_with(comment))
}

/// Order the hits for an answer that may show only the first of them: one per file in
/// each round. For a bare identifier the lines that declare it come first, then its uses,
/// then imports and packages, then data files.
fn rank_hits<'a>(hits: &'a [Hit], q: &FindQuery) -> Vec<&'a Hit> {
    let files = rank_files(hits, q);
    if !q.names_a_symbol() {
        return files
            .iter()
            .map(|rows| &rows[0])
            .chain(files.iter().flat_map(|rows| &rows[1..]))
            .collect();
    }

    let declares = declaration_matcher(&q.text);
    let mut ranked = Vec::with_capacity(hits.len());
    for rows in files {
        let mut per_tier = [0; 4];
        let data = is_data(&rows[0].path);
        for hit in rows {
            let tier = if data {
                3
            } else if is_import(&hit.text) {
                2
            } else if !is_prose(&hit.path, &hit.text)
                && (declares(&hit.text) || may_declare(&hit.path, &hit.text, &q.text))
            {
                0
            } else {
                1
            };
            ranked.push((tier, per_tier[tier], hit));
            per_tier[tier] += 1;
        }
    }
    // Keep each tier in rounds of one hit per file. Stable sorting preserves the
    // filename ranking and path tie-break within each round.
    ranked.sort_by_key(|&(tier, round, _)| (tier, round));
    ranked.into_iter().map(|(_, _, hit)| hit).collect()
}

/// A path as a glob that selects it alone.
pub fn literal_glob(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if "*?[]{}\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The files a query covers as Git pathspecs.
fn pathspecs(paths: &[String], globs: &[String]) -> Vec<String> {
    let (excluded, selected): (Vec<&String>, Vec<&String>) =
        globs.iter().partition(|glob| glob.starts_with('!'));
    let mut specs: Vec<String> = if paths.is_empty() {
        selected.iter().map(|glob| git_glob(glob)).collect()
    } else if selected.is_empty() {
        paths
            .iter()
            .map(|path| format!(":(literal){path}"))
            .collect()
    } else {
        paths
            .iter()
            .flat_map(|path| {
                let dir = literal_glob(path);
                selected
                    .iter()
                    .map(move |glob| format!(":(glob){dir}/**/{glob}"))
            })
            .collect()
    };
    specs.extend(excluded.iter().map(|glob| git_glob(glob)));
    specs
}

fn git_glob(glob: &str) -> String {
    let (magic, path) = glob
        .strip_prefix('!')
        .map_or(("glob", glob), |path| ("exclude,glob", path));
    // A leading `/` ties a name to the code root, where Git's patterns start anyway.
    let prefix = if path.contains('/') { "" } else { "**/" };
    format!(":({magic}){prefix}{}", path.trim_start_matches('/'))
}

/// One run of the tool: at most `max` matching lines per file, in the files the globs
/// select or in `only` these files.
fn matches(
    tool: &ToolSpec,
    probe: &Probe,
    roots: &Roots,
    q: &FindQuery,
    max: usize,
    only: &[String],
    columns: &str,
) -> Result<Captured> {
    let max = max.to_string();
    if tool.adapter == AdapterKind::Ripgrep {
        let program = Path::new(probe.program.as_deref().unwrap_or("rg"));
        let mut args: Vec<String> = [
            "--null",
            "--line-number",
            "--no-heading",
            "--with-filename",
            "--color",
            "never",
            if q.ignore_case {
                "--ignore-case"
            } else {
                "--smart-case"
            },
            "--hidden",
            // The number of files searched, for a miss.
            "--stats",
            "--max-columns",
            columns,
            "--max-columns-preview",
            // Named files are read like those that are found, and paths are printed as
            // this checkout writes them on every system.
            "--no-mmap",
            "--path-separator",
            "/",
            "--max-count",
            &max,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if !q.regex {
            args.push("--fixed-strings".into());
        }
        if only.is_empty() {
            if let Some(mount) = &roots.kb_mount {
                args.extend(["--glob".into(), format!("!{mount}/**")]);
            }
            for g in &q.globs {
                args.extend(["--glob".into(), g.clone()]);
            }
            // Hidden files are searched like any other, Git's own directory never: the
            // exclusion comes last so that no glob of the request overrides it.
            args.extend(["--glob".into(), "!.git".into()]);
        }
        args.extend(["-e".into(), q.text.clone(), "--".into()]);
        args.extend(operands(if only.is_empty() { &q.paths } else { only }));
        return run_tool(program, &args, roots, tool.timeout());
    }
    let mut args: Vec<String> = ["grep", "-z", "-n", "-I", "--untracked", "--max-count", &max]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if q.any_case() {
        args.push("-i".into());
    }
    args.push(if q.regex { "-E" } else { "-F" }.into());
    args.extend(["-e".into(), q.text.clone(), "--".into()]);
    args.extend(if only.is_empty() {
        pathspecs(&q.paths, &q.globs)
    } else {
        pathspecs(only, &[])
    });
    git(roots, &args, tool.timeout())
}

/// What ripgrep searches: these files and directories, or the code root.
fn operands(paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        return vec![".".into()];
    }
    paths.iter().map(|path| format!("./{path}")).collect()
}

/// Drop the matches of binary files that ripgrep printed: it reads a file in parts, whose
/// size depends on the files the same thread read before, and stops at a NUL byte, so
/// whether a match ahead of a late NUL is printed changes from run to run. Files that were
/// `named` are searched whatever they hold, so all of them are looked at.
fn drop_binary(hits: &mut Vec<Hit>, code: &Path, named: bool) {
    let binary: BTreeSet<String> = hits
        .chunk_by(|a, b| a.path == b.path)
        .map(|rows| &rows[0].path)
        .filter(|path| holds_nul(&code.join(path), named).unwrap_or(false))
        .cloned()
        .collect();
    if !binary.is_empty() {
        hits.retain(|hit| !binary.contains(&hit.path));
    }
}

/// Does the file hold a NUL byte? Files that ripgrep has judged as a whole are taken as
/// text, unless `all` are to be read, and so is UTF-16, which it decodes.
fn holds_nul(path: &Path, all: bool) -> std::io::Result<bool> {
    let mut file = std::fs::File::open(path)?;
    if !all && file.metadata()?.len() <= FIRST_READ {
        return Ok(false);
    }
    let mut part = vec![0; FIRST_READ as usize];
    let mut first = true;
    loop {
        let read = file.read(&mut part)?;
        let part = &part[..read];
        if read == 0 || (first && (part.starts_with(b"\xff\xfe") || part.starts_with(b"\xfe\xff")))
        {
            return Ok(false);
        }
        if part.contains(&0) {
            return Ok(true);
        }
        first = false;
    }
}

/// Kind in the details of the error for a pattern the search tool cannot read.
const INVALID_REGEX: &str = "regex";

/// Does the error say that the request's regular expression is invalid? Another tool
/// would refuse it too, or read it differently.
pub fn is_invalid_regex(e: &KbError) -> bool {
    e.details["kind"] == INVALID_REGEX
}

/// The error of a run that found nothing and failed.
fn failed(adapter: &str, q: &FindQuery, out: &Captured) -> KbError {
    let stderr = String::from_utf8_lossy(&out.stderr);
    // ripgrep: `regex parse error:` and the reason in a line `error: ...`; git grep:
    // `fatal: -e option, '<pattern>': <reason>`.
    let reason = q.regex.then(|| {
        if stderr.contains("regex parse error") {
            stderr.lines().find_map(|line| line.strip_prefix("error: "))
        } else {
            stderr
                .trim()
                .strip_prefix("fatal: -e option, ")
                .and_then(|rest| rest.rsplit_once("': "))
                .map(|(_, reason)| reason)
        }
    });
    match reason.flatten() {
        Some(reason) => KbError::invalid_input(format!(
            "{:?} is not a valid regular expression: {reason}",
            q.text
        ))
        .with_details(json!({ "kind": INVALID_REGEX }))
        .with_hint("without --regex the text is searched as written"),
        None => {
            // Several threads report what they could not read in no fixed order.
            let mut lines: Vec<&str> = stderr.trim().lines().collect();
            lines.sort_unstable();
            KbError::new(
                ErrorCode::ToolUnavailable,
                format!(
                    "{adapter} exited {}: {}",
                    out.exit_code,
                    crate::git::redact(&lines.join("\n"))
                ),
            )
        }
    }
}

/// The number of files ripgrep searched, from its closing statistics.
fn files_searched(stdout: &[u8]) -> Option<usize> {
    let tail = &stdout[stdout.len().saturating_sub(1024)..];
    String::from_utf8_lossy(tail)
        .lines()
        .rev()
        .filter(|line| !line.contains('\0'))
        .find_map(|line| line.strip_suffix(" files searched")?.parse().ok())
}

/// Search the code root's text.
pub fn find(tool: &ToolSpec, probe: &Probe, roots: &Roots, q: &FindQuery) -> Result<Outcome> {
    let adapter = if tool.adapter == AdapterKind::Ripgrep {
        "ripgrep"
    } else {
        "git-grep"
    };
    let run = |q: &FindQuery, max: usize, only: &[String]| match matches(
        tool,
        probe,
        roots,
        q,
        max,
        only,
        MAX_LINE_BYTES,
    ) {
        Err(e) if adapter == "ripgrep" && e.details["kind"] == "stdout-limit" => {
            matches(tool, probe, roots, q, max, only, SHORT_LINE_BYTES)
        }
        out => out,
    };
    let read = |out: &Captured, only: &[String]| {
        let mut hits = parse_hits(&out.stdout);
        if adapter == "ripgrep" {
            let named = !only.is_empty() || !q.paths.is_empty();
            drop_binary(&mut hits, &roots.code, named);
        }
        hits
    };
    // One more match than is kept of a file tells that the file has more.
    let out = run(q, MATCHES_PER_FILE + 1, &[])?;
    let mut hits = read(&out, &[]);
    // Both tools exit 1 for "no match"; 2 and above are errors. ripgrep also exits 2 when
    // it could not read some of the files, with the matches of all others.
    if out.exit_code > 1 && hits.is_empty() {
        return Err(failed(adapter, q, &out));
    }
    let mut outcome = Outcome::new(source(tool, probe, adapter, "working tree"));
    if out.exit_code > 1 {
        let stderr = String::from_utf8_lossy(&out.stderr);
        outcome.notes.push(format!(
            "{adapter} could not read {} path(s), such as {}",
            stderr.lines().count(),
            crate::git::redact(stderr.lines().min().unwrap_or_default())
        ));
    }
    outcome.searched = files_searched(&out.stdout);
    let mut cut = cut_files(&mut hits, MATCHES_PER_FILE);
    let mut per_file = MATCHES_PER_FILE;
    if !cut.is_empty()
        && hits.len() < q.wanted
        && let Ok(full) = run(q, MATCHES_IN_FULL + 1, &cut)
    {
        let mut full = read(&full, &cut);
        let still_cut = cut_files(&mut full, MATCHES_IN_FULL);
        // A file that could not be read again keeps the matches it has.
        let again: BTreeSet<&str> = full.iter().map(|hit| hit.path.as_str()).collect();
        hits.retain(|hit| !again.contains(hit.path.as_str()));
        cut.retain(|path| !again.contains(path.as_str()));
        if cut.is_empty() {
            per_file = MATCHES_IN_FULL;
        }
        cut.extend(still_cut);
        hits.append(&mut full);
        hits.sort();
    } else if !cut.is_empty() && q.names_a_symbol() {
        // The lines that declare the name lead the answer, also when they stand below
        // more uses than are read of a file.
        let declarations = FindQuery {
            text: definition_pattern(&q.text),
            regex: true,
            ..q.clone()
        };
        let only: &[String] = if cut.len() <= FILES_NAMED { &cut } else { &[] };
        if let Ok(out) = run(&declarations, MATCHES_PER_FILE, only) {
            let declares = declaration_matcher(&q.text);
            hits.extend(
                read(&out, only)
                    .into_iter()
                    .filter(|hit| declares(&hit.text)),
            );
            hits.sort();
            hits.dedup();
        }
    }
    outcome.found = !hits.is_empty();
    outcome.at_least = !cut.is_empty();
    let files = hits.chunk_by(|a, b| a.path == b.path).count();
    if !cut.is_empty() {
        outcome.notes.push(format!(
            "at least {} match(es) in {files} file(s): {per_file} were counted in each of {} file(s) that hold more",
            hits.len(),
            cut.len()
        ));
    } else if files > 1 {
        outcome
            .notes
            .push(format!("{} match(es) in {files} files", hits.len()));
    }
    let locate = q.locator();
    outcome.items = rank_hits(&hits, q)
        .into_iter()
        .map(|h| {
            Item::new("match", &tool.id)
                .at(h.path.clone(), Some(h.line))
                .matched(&h.text, locate(&h.text), MAX_HIT_TEXT)
        })
        .collect();
    Ok(outcome)
}

/// `git grep` in the code root, bounded like every tool run.
fn git(roots: &Roots, args: &[String], timeout: u64) -> Result<Captured> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(&roots.code)
        .args([
            "-c",
            "core.quotepath=false",
            "-c",
            "color.ui=false",
            "-c",
            "submodule.recurse=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    tool_env(&mut cmd);
    capture(
        &mut cmd,
        &[],
        Limits {
            timeout: Duration::from_secs(timeout),
            stdout: 16 * 1024 * 1024,
            stderr: 1024 * 1024,
        },
    )
}

const LIST_FILES: [&str; 5] = [
    "ls-files",
    "--cached",
    "--others",
    "--exclude-standard",
    "-z",
];

fn count_files(out: Captured, separator: u8) -> Option<usize> {
    (out.exit_code == 0).then(|| {
        out.stdout
            .split(|&b| b == separator)
            .filter(|path| !path.is_empty())
            .count()
    })
}

/// How many files a text search covers: what a miss was checked against. `None` when the
/// tool cannot list its files (a project `exec` tool, no Git work tree).
pub fn searched_files(
    tool: &ToolSpec,
    probe: &Probe,
    roots: &Roots,
    q: &FindQuery,
) -> Option<usize> {
    match tool.adapter {
        AdapterKind::Ripgrep => {
            let program = Path::new(probe.program.as_deref().unwrap_or("rg"));
            let mut args: Vec<String> = vec!["--files".into(), "--null".into(), "--hidden".into()];
            if let Some(mount) = &roots.kb_mount {
                args.extend(["--glob".into(), format!("!{mount}/**")]);
            }
            for g in &q.globs {
                args.extend(["--glob".into(), g.clone()]);
            }
            args.extend(["--glob".into(), "!.git".into(), "--".into()]);
            args.extend(operands(&q.paths));
            let out = run_tool(program, &args, roots, tool.timeout()).ok()?;
            // ripgrep exits 1 when the globs select no file.
            if out.exit_code == 1 && out.stdout.is_empty() {
                return Some(0);
            }
            count_files(out, 0)
        }
        AdapterKind::GitGrep => {
            let mut args: Vec<String> = LIST_FILES.iter().map(|s| s.to_string()).collect();
            args.push("--".into());
            args.extend(pathspecs(&q.paths, &q.globs));
            count_files(git(roots, &args, tool.timeout()).ok()?, 0)
        }
        _ => None,
    }
}

/// Every textual use of a symbol in the code root, for the answer to a symbol that no
/// tool can define: whether the name occurs at all, and how many files were checked.
#[derive(Debug, Clone, Default)]
pub struct Occurrences {
    /// Whole-word matches of the name as source writes it, at most 200 per file.
    pub hits: Vec<Hit>,
    /// Lines that read as a keyword-led declaration of the name, from a scan of their own.
    pub declarations: Vec<Hit>,
    /// Tracked and untracked, non-ignored files of the code root.
    pub searched: usize,
    /// Some file holds more matches than `hits` has of it.
    pub at_least: bool,
}

impl Occurrences {
    pub fn files(&self) -> usize {
        self.hits.chunk_by(|a, b| a.path == b.path).count()
    }
}

/// The text a use of `name` is written as: a dotted name (`Type.member`, `pkg.Type`)
/// appears in source as given, a `Type::member`, `Type#member` or path-qualified name only
/// by its last segment.
pub fn written_as(name: &str) -> &str {
    if name.contains("::") || name.contains(['#', '/']) {
        leaf(name)
    } else {
        name
    }
}

/// Built-in `git grep` for whole-word uses of `name`; an error when the code root is not
/// a Git work tree.
pub fn occurrences(roots: &Roots, name: &str, timeout: u64) -> Result<Occurrences> {
    let name = written_as(name);
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return Err(KbError::invalid_input("a symbol name has no whitespace"));
    }
    let list: Vec<String> = LIST_FILES.iter().map(|s| s.to_string()).collect();
    let (scan, listed) = std::thread::scope(|scope| {
        let listed = scope.spawn(|| git(roots, &list, timeout));
        (scan(roots, name, timeout), listed.join())
    });
    let scan = scan?;
    let searched = listed
        .map_err(|_| KbError::internal("listing the files failed"))?
        .map(|out| count_files(out, 0))?
        .ok_or_else(|| KbError::invalid_input("git ls-files failed"))?;
    Ok(Occurrences {
        hits: scan.hits,
        declarations: scan.declarations,
        searched,
        at_least: !scan.cut.is_empty(),
    })
}

/// The answer to `callers` for one textual use.
pub fn caller(hit: Hit, tool: &str) -> Item {
    Item::new("caller", tool)
        .at(hit.path, Some(hit.line))
        .detail(hit_detail(&hit.text))
        .confidence("lexical")
}

/// Whole-word uses of a name in the tracked and untracked files, and which of them
/// declare it.
struct Scan {
    /// At most [`SCAN_PER_FILE`] per file.
    hits: Vec<Hit>,
    declarations: Vec<Hit>,
    /// Files that hold more.
    cut: Vec<String>,
}

fn scan(roots: &Roots, name: &str, timeout: u64) -> Result<Scan> {
    let max = (SCAN_PER_FILE + 1).to_string();
    let run = |pattern: &[&str], only: &[String]| -> Result<Vec<Hit>> {
        let args: Vec<String> = ["grep", "-z", "-n", "-I", "--untracked", "--max-count", &max]
            .iter()
            .chain(pattern)
            .map(|s| s.to_string())
            .chain(["--".to_string()])
            .chain(only.iter().map(|path| format!(":(literal){path}")))
            .collect();
        let out = git(roots, &args, timeout)?;
        if out.exit_code > 1 {
            return Err(KbError::invalid_input(format!(
                "git grep exited {}: {}",
                out.exit_code,
                crate::git::redact(String::from_utf8_lossy(&out.stderr).trim())
            )));
        }
        Ok(parse_hits(&out.stdout))
    };
    let mut hits = run(&["-w", "-F", "-e", name], &[])?;
    let cut = cut_files(&mut hits, SCAN_PER_FILE);
    // A line that declares a name writes it as a whole word, so the uses hold every
    // declaration, except below the last line read of a file. A dotted name is searched as
    // written; no declaration writes `Type.member` in another way.
    let declares = declaration_matcher(name);
    let mut declarations: Vec<Hit> = hits
        .iter()
        .filter(|hit| declares(&hit.text))
        .cloned()
        .collect();
    if !cut.is_empty() && name == leaf(name) {
        let pattern = definition_pattern(name);
        // Naming more files than this costs more than reading the others.
        let only: &[String] = if cut.len() <= FILES_NAMED { &cut } else { &[] };
        declarations.extend(
            run(&["-E", "-e", &pattern], only)?
                .into_iter()
                .filter(|hit| declares(&hit.text)),
        );
        declarations.sort();
        declarations.dedup();
    }
    Ok(Scan {
        hits,
        declarations,
        cut,
    })
}

/// Definition keywords of common languages, for the lexical symbol fallback.
const DEFINERS: &str = "fn|def|class|struct|enum|trait|interface|func|function|fun|type|object|protocol|module|impl|val|var|let|const|typealias|record";

fn escape_ere(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\^$.|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The identifier part of a possibly qualified name (`Type::name` → `name`).
pub fn leaf(name: &str) -> &str {
    name.rsplit([':', '.', '#', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(name)
}

fn definition_pattern(name: &str) -> String {
    format!(
        "(^|[^[:alnum:]_])({DEFINERS})[[:space:]]+([[:alnum:]_<>,: ]*[[:space:]])?([[:alnum:]_<>?,]*\\.)?{}([^[:alnum:]_.]|$)",
        escape_ere(leaf(name))
    )
}

/// Does `line` read as a declaration of `name` by the lexical definition pattern?
pub fn declares(line: &str, name: &str) -> bool {
    declaration_matcher(name)(line)
}

/// [`declares`] for many lines of one name: the pattern is compiled once.
pub fn declaration_matcher(name: &str) -> impl Fn(&str) -> bool {
    let re = regex::Regex::new(&definition_pattern(name)).ok();
    move |line| re.as_ref().is_some_and(|re| reads_as_declaration(re, line))
}

/// A definition-pattern match that declares the name rather than using it as a type: in
/// `val action: Name` the keyword declares `action`, in `class Sub extends Name` it
/// declares `Sub`, and in `fun Name.other()` it declares `other`.
fn reads_as_declaration(re: &regex::Regex, line: &str) -> bool {
    // Every keyword of the line is tried: in `class A(val a: T, val name: U)` the first
    // `val` declares `a`, the second `name`.
    // No declaration line has more keywords than this before its name; a generated line
    // of thousands is not searched keyword by keyword.
    const KEYWORDS_TRIED: usize = 32;
    let mut from = 0;
    for _ in 0..KEYWORDS_TRIED {
        let Some(caps) = re.captures_at(line, from) else {
            return false;
        };
        let between = caps.get(3).map_or("", |m| m.as_str());
        if introduces(between) {
            return true;
        }
        match caps.get(2) {
            Some(keyword) => from = keyword.start() + 1,
            None => return false,
        }
    }
    false
}

/// Does the text between a definition keyword and a name leave the name as the thing
/// declared? Not after a `:` (a type), after `extends` or `implements` (a supertype), or
/// inside an unclosed `<` (a bound).
fn introduces(between: &str) -> bool {
    if between
        .split_whitespace()
        .any(|word| matches!(word, "extends" | "implements"))
    {
        return false;
    }
    let mut depth = 0usize;
    for c in between.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => return false,
            _ => {}
        }
    }
    depth == 0
}

/// Words that precede a call, never the name a declaration introduces.
const NOT_A_TYPE: &[&str] = &[
    "return",
    "new",
    "throw",
    "else",
    "await",
    "yield",
    "case",
    "in",
    "of",
    "typeof",
    "delete",
    "if",
    "while",
    "for",
    "do",
    "goto",
    "sizeof",
    "co_await",
    "co_return",
    "co_yield",
    "and",
    "or",
    "not",
];

/// Could `line` of the file `path` declare `name` without any definition keyword? Languages
/// of the C family and Java write a function as `Type name(`, Go a method as
/// `func (r T) name(`, JavaScript and TypeScript a method as `name(...) {`, Rust a static
/// as `static NAME`. The shapes are loose and decided by the file's extension: the answer
/// only keeps kb from saying that a name has no declaration, or marks a line as a possible
/// one; it is never reported as a resolved definition.
pub fn may_declare(path: &str, line: &str, name: &str) -> bool {
    let name = leaf(name);
    let extension = path.rsplit_once('.').map_or("", |(_, e)| e);
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let Some(at) = line.match_indices(name).map(|(at, _)| at).find(|&at| {
        !line[..at].chars().next_back().is_some_and(word)
            && !line[at + name.len()..].chars().next().is_some_and(word)
    }) else {
        return false;
    };
    // A declared name stands after its type, never after a `.`, `->` or `::` of a use.
    let spaced = line[..at].ends_with(|c: char| c.is_whitespace() || c == '*' || c == '&');
    let before = line[..at].trim();
    let after = line[at + name.len()..].trim_start();
    match extension {
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "m" | "mm" | "java" | "cs"
        | "dart" | "groovy" => {
            // One or more type or modifier words, then the name and its parameter list.
            // Every word is shaped like a type, a modifier or an annotation; an operator, a
            // comma or a `?` before the name makes the line an expression.
            let before = before.trim_end_matches(['*', '&']).trim_end();
            let type_like = |token: &str| {
                let token = token.trim_start_matches('@').trim_end_matches(['*', '&']);
                token
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '_')
                    && token.chars().all(|c| word(c) || "<>[].:".contains(c))
                    && !token.ends_with([':', '.'])
                    && !NOT_A_TYPE.contains(&token)
            };
            after.starts_with('(')
                && spaced
                && !before.is_empty()
                && before.split_whitespace().all(type_like)
        }
        "go" => {
            after.starts_with(['(', '[']) && before.starts_with("func") && before.ends_with(')')
        }
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => {
            // A method: only modifiers before the name, a parameter list that closes on the
            // line, and a body that opens after it. A call that takes a callback or an
            // object leaves its list open, or has an arrow or `function` inside.
            let closes = || {
                let list = after.trim_start_matches(|c: char| c != '(');
                let mut depth = 0usize;
                for (at, c) in list.char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                let rest = list[at + 1..].trim();
                                return rest == "{"
                                    || (rest.starts_with(':') && rest.ends_with('{'));
                            }
                        }
                        _ => {}
                    }
                }
                false
            };
            after.starts_with(['(', '<'])
                && !line.contains("=>")
                && !line.contains("function")
                && closes()
                && before.split_whitespace().all(|w| {
                    matches!(
                        w.trim_start_matches(['*', '#']),
                        "" | "public"
                            | "private"
                            | "protected"
                            | "static"
                            | "async"
                            | "readonly"
                            | "override"
                            | "abstract"
                            | "get"
                            | "set"
                            | "export"
                            | "default"
                    )
                })
        }
        "rs" => {
            before
                .split_whitespace()
                .next_back()
                .is_some_and(|last| matches!(last, "static" | "mut"))
                && before.split_whitespace().any(|w| w == "static")
        }
        _ => false,
    }
}

/// The line of `contents` that locates `name`: the first declaration by the lexical
/// definition pattern, else the first use outside an import, else the first use.
pub fn declaration_line(contents: &str, name: &str) -> Option<u32> {
    let name = leaf(name);
    if name.is_empty() {
        return None;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let uses = |line: &str| {
        line.match_indices(name).any(|(at, _)| {
            !line[..at].chars().next_back().is_some_and(word)
                && !line[at + name.len()..].chars().next().is_some_and(word)
        })
    };
    let number = |index: usize| u32::try_from(index + 1).ok();
    let declares = regex::Regex::new(&definition_pattern(name)).ok();
    let mut first_use = None;
    let mut first_import = None;
    for (index, line) in contents.lines().enumerate() {
        if !uses(line) {
            continue;
        }
        if declares
            .as_ref()
            .is_some_and(|re| reads_as_declaration(re, line))
        {
            return number(index);
        }
        if is_import(line) {
            first_import = first_import.or(Some(index));
        } else {
            first_use = first_use.or(Some(index));
        }
    }
    first_use.or(first_import).and_then(number)
}

/// Lexical answers for `sym`, `callers` and `impact` from `git grep`.
pub fn lexical(tool: &ToolSpec, probe: &Probe, roots: &Roots, q: &CodeQuery) -> Result<Outcome> {
    let name = leaf(&q.name).to_string();
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return Err(KbError::invalid_input("a symbol name has no whitespace"));
    }
    let mut outcome = Outcome::new(source(tool, probe, "git-grep", "working tree, lexical"));
    let mut found = scan(roots, &name, tool.timeout())?;
    if let Some(f) = &q.file {
        let selected = |path: &String| path.contains(f.as_str());
        found.hits.retain(|h| selected(&h.path));
        found.declarations.retain(|h| selected(&h.path));
        found.cut.retain(selected);
    }
    let Scan {
        hits: uses,
        declarations: defs,
        cut,
    } = found;
    let def_at: BTreeSet<(String, u32)> = defs.iter().map(|h| (h.path.clone(), h.line)).collect();
    match q.capability {
        Capability::Sym => {
            outcome.found = !defs.is_empty();
            outcome.items = defs
                .into_iter()
                .map(|h| {
                    Item::new("definition", &tool.id)
                        .name(name.clone())
                        .at(h.path, Some(h.line))
                        .detail(hit_detail(&h.text))
                        .confidence("lexical")
                })
                .collect();
        }
        Capability::Callers | Capability::Impact => {
            outcome.at_least = !cut.is_empty();
            let uses: Vec<Hit> = uses
                .into_iter()
                .filter(|h| !def_at.contains(&(h.path.clone(), h.line)))
                .collect();
            outcome.found = !defs.is_empty() || !uses.is_empty();
            if q.capability == Capability::Callers {
                outcome.items = uses.into_iter().map(|h| caller(h, &tool.id)).collect();
            } else {
                let files: BTreeSet<String> = uses
                    .iter()
                    .map(|h| h.path.clone())
                    .chain(defs.iter().map(|h| h.path.clone()))
                    .collect();
                let mut per_file: std::collections::BTreeMap<String, (u32, usize)> =
                    Default::default();
                for h in &uses {
                    let e = per_file.entry(h.path.clone()).or_insert((h.line, 0));
                    e.1 += 1;
                }
                outcome.items = per_file
                    .into_iter()
                    .map(|(path, (first, n))| {
                        let more = if cut.contains(&path) { "+" } else { "" };
                        Item::new("affected", &tool.id)
                            .at(path, Some(first))
                            .detail(format!("{n}{more} reference(s) to `{name}`"))
                            .confidence("lexical")
                    })
                    .collect();
                outcome.files = files.into_iter().collect();
                outcome
                    .notes
                    .push("lexical impact covers direct textual references only (depth 1)".into());
            }
        }
        _ => return Err(KbError::internal("git grep cannot answer this capability")),
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_use_is_not_a_declaration() {
        assert!(declares("sealed interface Clock {", "Clock"));
        assert!(declares("    val Clock = SystemClock()", "Clock"));
        assert!(declares("pub fn <T: Ord> sort(items: &mut [T])", "sort"));
        assert!(!declares("    val started: Clock = Clock.now()", "Clock"));
        assert!(!declares("fun tick(clock: Clock)", "Clock"));
        assert_eq!(
            declaration_line("val started: Clock = now()\nclass Clock\n", "Clock"),
            Some(2)
        );
    }

    #[test]
    fn hits_parse_from_both_tools() {
        let out = b"b.rs\x003\x00fn x() {}\na.rs\x0012:let y = x();\nbroken line\n";
        let hits = parse_hits(out);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "a.rs");
        assert_eq!(hits[0].line, 12);
        assert_eq!(hits[1].text, "fn x() {}");
    }

    #[test]
    fn filename_matches_rank_first_and_ties_use_path_order() {
        let hits = parse_hits(
            b"b/Row.kt\x001:Row\na/Row.kt\x001:Row\nz/RowDriver.kt\x009:Row\na/DriverRow.kt\x001:Row\na/Unrelated.kt\x001:Row\na/Row.kt\x003:Row\n",
        );
        let q = FindQuery {
            paths: Vec::new(),
            text: "Row".into(),
            regex: false,
            globs: Vec::new(),
            ignore_case: false,
            wanted: 30,
        };
        let files = rank_files(&hits, &q);
        let names: Vec<_> = files.iter().map(|rows| rows[0].path.as_str()).collect();
        assert_eq!(
            names,
            [
                "a/Row.kt",
                "b/Row.kt",
                "z/RowDriver.kt",
                "a/DriverRow.kt",
                "a/Unrelated.kt"
            ]
        );
        assert_eq!(files[0][1].line, 3);
        let q = FindQuery { regex: true, ..q };
        assert_eq!(rank_files(&hits, &q)[0][0].path, "a/DriverRow.kt");
    }

    #[test]
    fn a_name_is_ranked_by_what_a_line_says_of_it() {
        let hits = parse_hits(
            b"a/data.json\x001:\"Store\": 1\na/use.rs\x001:use lib::Store;\na/use.rs\x002:Store::open()\nb/store.rs\x007:Store::close()\nb/store.rs\x009:pub struct Store {\nc/other.rs\x003:trait Store {}\nd/doc.md\x001:The class Store\nd/mod.rs\x001:// the struct Store\n",
        );
        let mut q = FindQuery {
            paths: Vec::new(),
            text: "Store".into(),
            regex: false,
            globs: Vec::new(),
            ignore_case: false,
            wanted: 30,
        };
        let order = |q: &FindQuery| -> Vec<(String, u32)> {
            rank_hits(&hits, q)
                .iter()
                .map(|hit| (hit.path.clone(), hit.line))
                .collect()
        };
        let at = |path: &str, line| (path.to_string(), line);
        assert_eq!(
            order(&q),
            [
                at("b/store.rs", 9),
                at("c/other.rs", 3),
                at("b/store.rs", 7),
                at("a/use.rs", 2),
                at("d/doc.md", 1),
                at("d/mod.rs", 1),
                at("a/use.rs", 1),
                at("a/data.json", 1),
            ]
        );
        // A regular expression keeps the order of the files.
        q.regex = true;
        assert_eq!(order(&q)[0], at("a/data.json", 1));
    }

    #[test]
    fn files_with_more_hits_than_are_kept_are_named() {
        let hit = |path: &str, line| Hit {
            path: path.into(),
            line,
            text: String::new(),
        };
        let mut hits = vec![
            hit("a", 1),
            hit("a", 2),
            hit("b", 1),
            hit("b", 2),
            hit("b", 3),
        ];
        assert_eq!(cut_files(&mut hits, 2), ["b"]);
        assert_eq!(hits.len(), 4);
        assert!(cut_files(&mut hits, 2).is_empty());
    }

    #[test]
    fn matches_of_binary_files_are_dropped_wherever_the_nul_stands() {
        let dir = tempfile::tempdir().unwrap();
        let long = "beacon\n".repeat(20_000);
        let files: [(&str, Vec<u8>); 4] = [
            ("late", [long.as_bytes(), b"\0"].concat()),
            ("small", b"beacon\n\0".to_vec()),
            ("text", long.clone().into_bytes()),
            (
                "utf16",
                [b"\xff\xfe".as_slice(), &b"b\0".repeat(70_000)].concat(),
            ),
        ];
        let mut hits = Vec::new();
        for (path, bytes) in &files {
            std::fs::write(dir.path().join(path), bytes).unwrap();
            hits.push(Hit {
                path: path.to_string(),
                line: 1,
                text: "beacon".into(),
            });
        }
        let left = |named: bool| -> Vec<String> {
            let mut hits = hits.clone();
            drop_binary(&mut hits, dir.path(), named);
            hits.into_iter().map(|hit| hit.path).collect()
        };
        // ripgrep never prints a match of the small one, unless it is named.
        assert_eq!(left(false), ["small", "text", "utf16"]);
        assert_eq!(left(true), ["text", "utf16"]);
    }

    #[test]
    fn paths_and_globs_become_pathspecs() {
        let words =
            |words: &[&str]| -> Vec<String> { words.iter().map(|s| s.to_string()).collect() };
        assert_eq!(
            pathspecs(&words(&["app/[id]"]), &words(&["!*.md"])),
            [":(literal)app/[id]", ":(exclude,glob)**/*.md"]
        );
        assert_eq!(
            pathspecs(&words(&["app/[id]"]), &words(&["*.kt"])),
            [":(glob)app/\\[id\\]/**/*.kt"]
        );
        assert_eq!(pathspecs(&[], &words(&["/a.kt"])), [":(glob)a.kt"]);
    }

    #[test]
    fn the_statistics_of_ripgrep_tell_the_files_searched() {
        let out = b"./a.rs\x003:12 files searched\n\n1 matches\n1 matched lines\n1 files contained matches\n42 files searched\n10 bytes printed\n";
        assert_eq!(files_searched(out), Some(42));
        assert_eq!(parse_hits(out).len(), 1);
        assert_eq!(files_searched(b"./a.rs\x003:12 files searched\n"), None);
    }

    #[test]
    fn declarations_are_told_from_types_receivers_and_bounds() {
        assert!(declares("fun TokenStore.renew() {", "renew"));
        assert!(!declares("fun TokenStore.renew() {", "TokenStore"));
        assert!(declares(
            "class Pair(val left: Int, val right: String)",
            "right"
        ));
        assert!(!declares("val store: TokenStore = make()", "TokenStore"));
        assert!(!declares("fun <T : Limit> run()", "Limit"));
        assert!(!declares("class Sub extends Base {", "Base"));
        assert!(declares("class Sub extends Base {", "Sub"));
    }

    #[test]
    fn keyword_less_declarations_are_recognised_by_language() {
        for (path, line, name, expected) in [
            (
                "a.java",
                "    public Token rotate(String id) {",
                "rotate",
                true,
            ),
            ("a.java", "        return s.rotate(\"a\");", "rotate", false),
            ("a.java", "        return rotate(1);", "rotate", false),
            ("a.c", "static int rotate(struct buf *b) {", "rotate", true),
            ("a.c", "    x = ok ? a : rotate(b);", "rotate", false),
            ("a.c", "        first, rotate(b));", "rotate", false),
            ("a.ts", "  rotate(id: string): Token {", "rotate", true),
            ("a.ts", "  async rotate(id) {", "rotate", true),
            ("a.ts", "  rotate(id, () => {", "rotate", false),
            ("a.js", "rotate({", "rotate", false),
            (
                "a.go",
                "func (s *Store) Rotate(id string) error {",
                "Rotate",
                true,
            ),
            ("a.rs", "pub static ROTATION: u32 = 1;", "ROTATION", true),
            ("a.kt", "    rotate(id) {", "rotate", false),
            ("a.java", "    größe wert(int größe) {", "wert", true),
        ] {
            assert_eq!(may_declare(path, line, name), expected, "{path}: {line}");
        }
    }

    #[test]
    fn imports_of_several_languages_are_imports() {
        for line in [
            "import lib.Name",
            "from lib import Name",
            "pub use crate::lib::Name;",
            "pub(crate) use lib::Name;",
            "#include <name.h>",
            "using Lib.Name;",
        ] {
            assert!(is_import(line), "{line}");
        }
        assert!(!is_import("useful(Name)"));
        assert!(!is_import("fromage = Name()"));
    }

    #[test]
    fn definition_pattern_matches_declarations_only() {
        let re = regex::Regex::new(
            &definition_pattern("TokenRefresher::refresh")
                .replace("[:alnum:]", "a-zA-Z0-9")
                .replace("[:space:]", " \t"),
        )
        .unwrap();
        assert!(re.is_match("    suspend fun refresh(): Token {"));
        assert!(re.is_match("pub fn refresh(&self)"));
        assert!(re.is_match("def refresh(self):"));
        assert!(!re.is_match("val t = refresher.refresh()"));
        assert!(!re.is_match("fn refreshAll()"));
        assert_eq!(leaf("a::b.c"), "c");
        assert_eq!(escape_ere("a.b(c)"), "a\\.b\\(c\\)");
    }

    #[test]
    fn uses_are_searched_as_source_writes_the_name() {
        assert_eq!(written_as("Command.BeginQuery"), "Command.BeginQuery");
        assert_eq!(written_as("Screen.kt"), "Screen.kt");
        assert_eq!(written_as("TokenRefresher::refresh"), "refresh");
        assert_eq!(written_as("Type#member"), "member");
    }

    #[test]
    fn a_symbol_is_located_at_its_declaration_then_its_first_real_use() {
        let source =
            "import lib.Clock\n// Clock drives expiry\nval limit = Clock.now()\nclass Clock\n";
        assert_eq!(declaration_line(source, "lib.Clock"), Some(4));
        let uses = "import lib.Clock\nval started = Clock.now()\n";
        assert_eq!(declaration_line(uses, "Clock"), Some(2));
        assert_eq!(declaration_line("import lib.Clock\n", "Clock"), Some(1));
        assert_eq!(
            declaration_line("val clockwork = Clocks.now()\n", "Clock"),
            None
        );
    }
}
