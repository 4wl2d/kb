//! `kb find "<text>"`: search the code root's text through the `find` route (ripgrep, else
//! the built-in `git grep`). For a bare identifier the lines that declare it come before its
//! uses, and those before imports and data files, with one match per file in each round.
//!
//! Two answers carry what would otherwise be the next call: a text with a few matches
//! comes with the lines around them, and a declaration-shaped text that misses (`sealed
//! interface Name`) is answered for the name itself: where it is declared after all, or
//! that the checkout only uses it, or that it does not occur.

use std::path::Path;

use super::Ctx;
use super::agent;
use super::args::FindArgs;
use super::cmd_code::{self, Sighting};
use super::cmd_read;
use crate::answer::{Answer, EXCERPT_LINES, Item};
use crate::error::{KbError, Result};
use crate::model::tools::Capability;
use crate::output::CommandOutput;
use crate::tools::{self, grep};

pub fn run(ctx: &Ctx, args: &FindArgs) -> Result<CommandOutput> {
    if args.text.is_empty() || args.text.contains('\n') || args.text.contains('\0') {
        return Err(KbError::invalid_input(
            "search text must be one non-empty line",
        ));
    }
    let ws = agent::workspace(ctx)?;
    let (requested, unknown) = requested_scope(&ws.roots.code, args)?;
    let lines = agent::lines(args.answer.lines);
    let (mut query, mut outcome, mut searched, mut notes) =
        search(&ws, args, &requested, &args.text, args.regex, lines)?;
    let mut scope = requested.clone();
    // Globs that select no file are usually right about the name and wrong about its
    // case, or name a directory: look there instead of answering only that they were wrong.
    if !outcome.found && searched == Some(0) && requested.paths.is_empty() {
        for (globs, what) in glob_fallbacks(&requested.globs) {
            let candidate = Scope {
                globs,
                ..Scope::default()
            };
            let (q, o, n, mut more) = search(&ws, args, &candidate, &args.text, args.regex, lines)?;
            if o.found || n.is_some_and(|n| n > 0) {
                more.push(format!(
                    "the glob(s) select no file as written; searched {what}"
                ));
                (query, outcome, searched, notes) = (q, o, n, more);
                scope = candidate;
                break;
            }
        }
    }
    // A name or phrase that occurs nowhere as written is often a guess at how the code
    // words a thing: the lines that hold all of its words are the nearest answer.
    let mut loose = None;
    if !outcome.found
        && !args.regex
        && declared_name(args).is_none()
        && let Some(words) = loose_words(&args.text)
    {
        let (q, mut o, _, _) = search(&ws, args, &scope, &all_words(&words), true, lines)?;
        if o.found {
            o.notes.clear();
            o.at_least |= o.items.len() > NEAR_MATCHES;
            o.items.truncate(NEAR_MATCHES);
            (query, outcome) = (q, o);
            loose = Some(words);
        }
    }
    // A miss inside one file: its declarations say where to read instead.
    let mut outline = Vec::new();
    let mut outline_cut = false;
    if !outcome.found
        && searched == Some(1)
        && scope != Scope::default()
        && let Ok((_, o, _, _)) = search(&ws, args, &scope, OUTLINE, true, lines)
    {
        outline_cut = o.at_least;
        // The search ignores case and file type; the outline does not: a heading is a
        // line of a Markdown file, a declaration opens with the keyword as written.
        let keyword_led = regex::Regex::new(OUTLINE_CODE).ok();
        outline = o
            .items
            .into_iter()
            .filter(|item| {
                let text = item.detail.as_deref().unwrap_or_default();
                let markdown = item.path.as_deref().is_some_and(|path| {
                    [".md", ".markdown", ".mdx"]
                        .iter()
                        .any(|ext| path.to_ascii_lowercase().ends_with(ext))
                });
                if markdown {
                    text.starts_with('#')
                } else {
                    keyword_led.as_ref().is_some_and(|re| re.is_match(text))
                }
            })
            .collect();
    }
    let mut answer = Answer::new("find", format!("{:?}", args.text));
    answer.ranked =
        matches!(outcome.source.adapter.as_str(), "ripgrep" | "git-grep") && query.names_a_symbol();
    answer.at_least = outcome.at_least;
    answer.source(outcome.source.clone());
    if !unknown.is_empty() {
        answer.note(format!(
            "not searched, no such file or directory: {}",
            unknown.join(", ")
        ));
    }
    for n in notes.into_iter().chain(outcome.notes) {
        answer.note(n);
    }
    answer.items = outcome.items;
    if let Some(words) = &loose {
        answer.notes.insert(
            0,
            format!(
                "no line reads {:?}; these lines hold its words ({})",
                args.text,
                words.join(", ")
            ),
        );
    }
    let failure = if outcome.found {
        None
    } else {
        match declared_name(args) {
            Some(name) => declaration_miss(&ws, args, name, searched, &mut answer),
            None => Some(miss(args, searched)),
        }
    };
    if failure.is_some() && answer.items.is_empty() && !outline.is_empty() {
        answer.note(format!(
            "no line of the file reads {:?}; its declarations follow",
            args.text
        ));
        answer.at_least = outline_cut;
        answer.items = outline
            .into_iter()
            .map(|mut item| {
                item.kind = "declaration".into();
                item
            })
            .collect();
    }
    if failure.is_none() {
        surroundings(&ws, &mut answer, args.context);
    }
    Ok(agent::output(answer, args.answer.lines, failure))
}

/// Where a request searches: these files and directories of the checkout (all of it when
/// there are none), restricted by the globs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Scope {
    paths: Vec<String>,
    globs: Vec<String>,
}

/// One pass over the `find` route in the given scope: the query, the first tool's
/// outcome, the number of files it covered when it missed, and the hand-over notes.
fn search(
    ws: &agent::Workspace,
    args: &FindArgs,
    scope: &Scope,
    text: &str,
    regex: bool,
    lines: usize,
) -> Result<(grep::FindQuery, tools::Outcome, Option<usize>, Vec<String>)> {
    let query = grep::FindQuery {
        text: text.to_owned(),
        regex,
        paths: scope.paths.clone(),
        globs: scope.globs.clone(),
        ignore_case: args.ignore_case,
        wanted: lines,
    };
    let mut notes = Vec::new();
    let mut result = None;
    let mut searched = None;
    for tool in tools::route_for(
        &ws.registry,
        Capability::Find.as_str(),
        args.answer.tool.as_deref(),
    )? {
        let exec = tool.adapter == crate::model::tools::AdapterKind::Exec;
        // The version labels the answer and tells a broken tool; a text search need not
        // wait for it.
        let located = tools::probe(tool, &ws.roots, exec);
        let (probe, found) = if exec || !located.available {
            (located, None)
        } else {
            std::thread::scope(|scope| {
                let version = scope.spawn(|| tools::probe(tool, &ws.roots, true));
                let found = grep::find(tool, &located, &ws.roots, &query);
                (version.join().unwrap_or(located.clone()), Some(found))
            })
        };
        if !probe.available {
            notes.push(format!(
                "{} skipped: {}",
                tool.id,
                probe.reason.unwrap_or_default()
            ));
            continue;
        }
        let found = found.unwrap_or_else(|| {
            for (given, option) in [(regex, "--regex"), (args.ignore_case, "--ignore-case")] {
                if given {
                    notes.push(format!(
                        "{} receives the text as given; {option} is up to the tool",
                        tool.id
                    ));
                }
            }
            tools::exec::query(
                tool,
                &probe,
                &ws.roots,
                &tools::exec::ExecRequest {
                    capability: "find".into(),
                    subject: text.to_owned(),
                    globs: scope.as_globs(&ws.roots.code),
                    limit: lines,
                    ..tools::exec::ExecRequest::default()
                },
            )
        });
        match found {
            Ok(mut outcome) => {
                outcome.source.version = probe.version.clone();
                if !outcome.found {
                    searched = outcome
                        .searched
                        .or_else(|| grep::searched_files(tool, &probe, &ws.roots, &query));
                }
                result = Some(outcome);
                break;
            }
            // The request is wrong, not the tool.
            Err(e) if grep::is_invalid_regex(&e) => return Err(e),
            Err(e) => notes.push(format!("{} failed: {}", tool.id, e.message)),
        }
    }
    let outcome =
        result.ok_or_else(|| tools::unavailable(Capability::Find.as_str(), notes.clone()))?;
    Ok((query, outcome, searched, notes))
}

/// Lines kept of a loose match: enough to see how the code words the thing.
const NEAR_MATCHES: usize = 10;

/// Lines that open a declaration with one of the listed keywords, and Markdown headings,
/// for the outline of a file whose text missed. Lower case, so that both search tools
/// match it without regard to case. Declarations written without such a keyword (a
/// constant, a method in a language of the C family) are not part of the outline.
const OUTLINE: &str = "^[[:space:]]*((public|private|internal|protected|override|suspend|inline|data|sealed|abstract|open|export|pub|pub\\([a-z ]*\\)|static|final|async|actual|expect|annotation|value|companion)[[:space:]]+)*(fn|def|class|struct|enum|trait|interface|func|function|fun|object|protocol|module|impl|typealias|record)[[:space:]]|^#{1,6}[[:space:]]";

/// The keyword-led part of [`OUTLINE`], matched with regard to case against a line that
/// the search returned (already trimmed).
const OUTLINE_CODE: &str = "^((public|private|internal|protected|override|suspend|inline|data|sealed|abstract|open|export|pub|pub\\([a-z ]*\\)|static|final|async|actual|expect|annotation|value|companion)\\s+)*(fn|def|class|struct|enum|trait|interface|func|function|fun|object|protocol|module|impl|typealias|record)\\s";

impl Scope {
    /// The scope as globs alone, for a project tool that takes nothing else.
    fn as_globs(&self, root: &Path) -> Vec<String> {
        let (excluded, selected): (Vec<&String>, Vec<&String>) =
            self.globs.iter().partition(|glob| glob.starts_with('!'));
        let mut globs = Vec::new();
        for path in &self.paths {
            let glob = path_glob(root, path);
            if selected.is_empty() {
                globs.push(glob);
            } else {
                globs.extend(selected.iter().map(|name| format!("{glob}/{name}")));
            }
        }
        if self.paths.is_empty() {
            globs.extend(selected.into_iter().cloned());
        }
        globs.extend(excluded.into_iter().cloned());
        for glob in &mut globs {
            *glob = glob.trim_start_matches('/').to_owned();
        }
        globs
    }
}

/// An existing file or directory as the glob that selects it, or the files below it.
fn path_glob(root: &Path, path: &str) -> String {
    let below = if root.join(path).is_dir() { "/**" } else { "" };
    format!("/{}{below}", grep::literal_glob(path))
}

/// A PATH of a request.
enum Place {
    /// The checkout itself: no restriction.
    Whole,
    /// A file or directory by its exact path.
    Here(String),
    /// A glob.
    Pattern(String),
    /// Nothing of that name; it may be right without regard to case, or at another depth.
    Unknown(String),
}

fn place(root: &Path, given: &str) -> Result<Place> {
    let path = cmd_read::in_checkout(root, given);
    if path.is_empty() && !given.is_empty() {
        return Ok(Place::Whole);
    }
    let path = path.trim_end_matches('/');
    if is_here(root, path) {
        return Ok(Place::Here(path.to_owned()));
    }
    let glob = below(root, given).unwrap_or_default();
    crate::glob::RepoGlob::parse(&glob).map_err(KbError::invalid_input)?;
    Ok(if glob.contains(['*', '?', '[', '{']) {
        Place::Pattern(glob)
    } else {
        Place::Unknown(glob)
    })
}

/// Is `path` a file or directory of the checkout, written as the checkout writes it and
/// reached through no symbolic link? Git's own directory is none.
fn is_here(root: &Path, path: &str) -> bool {
    if path
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
        || !crate::util::safe_join(root, path).is_ok_and(|p| p.exists())
    {
        return false;
    }
    // A file system that ignores case finds it under another spelling as well.
    let mut dir = root.to_path_buf();
    path.split('/').all(|part| {
        let listed = std::fs::read_dir(&dir)
            .is_ok_and(|mut names| names.any(|e| e.is_ok_and(|e| e.file_name() == part)));
        dir.push(part);
        listed
    })
}

/// Where a request searches, and the PATHs that name nothing while others do. A file has to
/// match a PATH and a `--glob` when both are given.
fn requested_scope(root: &Path, args: &FindArgs) -> Result<(Scope, Vec<String>)> {
    let mut globs = Vec::new();
    for glob in &args.globs {
        if let Some(glob) = below(root, glob) {
            crate::glob::RepoGlob::parse(glob.strip_prefix('!').unwrap_or(&glob))
                .map_err(KbError::invalid_input)?;
            globs.push(glob);
        }
    }
    let mut paths = Vec::new();
    let mut patterns = Vec::new();
    let mut unknown = Vec::new();
    let mut whole = false;
    for path in &args.paths {
        match place(root, path)? {
            Place::Whole => whole = true,
            Place::Here(path) => paths.push(path),
            Place::Pattern(glob) => patterns.push(glob),
            Place::Unknown(glob) => unknown.push(glob),
        }
    }
    if whole {
        return Ok((
            Scope {
                paths: Vec::new(),
                globs,
            },
            unknown,
        ));
    }
    if paths.is_empty() && patterns.is_empty() {
        // Nothing else says where to look: another reading of the names may.
        patterns.append(&mut unknown);
    }
    if !patterns.is_empty() {
        // The tools take either paths or globs as the files to search.
        patterns.extend(paths.drain(..).map(|path| path_glob(root, &path)));
    }
    let (excluded, selected): (Vec<String>, Vec<String>) =
        globs.into_iter().partition(|glob| glob.starts_with('!'));
    let below_directories = patterns.iter().all(|glob| glob.ends_with("/**"))
        && paths.iter().all(|path| root.join(path).is_dir());
    let mut globs = if patterns.is_empty() && paths.is_empty() || selected.is_empty() {
        patterns.extend(selected);
        patterns
    } else if !below_directories || selected.iter().any(|glob| glob.contains('/')) {
        return Err(KbError::invalid_input(
            "a PATH goes together with a --glob only when the PATH is a directory and the glob has no `/`",
        )
        .with_hint("write one glob for both, such as --glob 'src/**/*.kt'"));
    } else if patterns.is_empty() {
        selected
    } else {
        patterns
            .iter()
            .flat_map(|path| selected.iter().map(move |glob| format!("{path}/{glob}")))
            .collect()
    };
    globs.extend(excluded);
    Ok((Scope { paths, globs }, unknown))
}

/// One glob of a request: `./` and the checkout's own absolute path are dropped, and a
/// directory stands for the files below it. `None` when it names the whole checkout.
fn below(root: &Path, glob: &str) -> Option<String> {
    let (not, given) = match glob.strip_prefix('!') {
        Some(path) => ("!", path),
        None => ("", glob),
    };
    let absolute = Path::new(given).is_absolute();
    let inside = absolute.then(|| cmd_read::in_checkout(root, given));
    let mut path = inside.as_deref().unwrap_or(given);
    if absolute && path.is_empty() {
        path = ".";
    }
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    let dir = path.trim_end_matches('/');
    let whole = matches!(dir, "" | ".") && !path.starts_with('/') && !glob.is_empty();
    if whole && not.is_empty() {
        return None;
    }
    let literal = !path.contains(['*', '?', '[', '{']);
    if whole || dir.is_empty() || (path == dir && !(literal && root.join(dir).is_dir())) {
        Some(format!("{not}{path}"))
    } else if path == dir && !dir.contains('/') {
        // A glob without a `/` selects a name in every directory.
        Some(format!("{not}**/{dir}/**"))
    } else {
        Some(format!("{not}{dir}/**"))
    }
}

/// Other readings of globs that select no file, most literal first: the same globs
/// without regard to case, then every pathless glob as "below the directories of that
/// name" (`*tokenStore*` becomes `**/*[tT][oO]...*/**`), then every path as the end of a
/// longer one.
fn glob_fallbacks(globs: &[String]) -> Vec<(Vec<String>, &'static str)> {
    let caseless = |glob: &String| -> String {
        if glob.starts_with('!') {
            return glob.clone();
        }
        let mut out = String::new();
        let mut class = false;
        for c in glob.chars() {
            match c {
                '[' => class = true,
                ']' => class = false,
                _ => {}
            }
            if c.is_ascii_alphabetic() && !class {
                out.push('[');
                out.push(c.to_ascii_lowercase());
                out.push(c.to_ascii_uppercase());
                out.push(']');
            } else {
                out.push(c);
            }
        }
        out
    };
    let any_case: Vec<String> = globs.iter().map(caseless).collect();
    let mut pathless = false;
    let below: Vec<String> = any_case
        .iter()
        .map(|glob| {
            if glob.starts_with('!') || glob.contains('/') {
                glob.clone()
            } else {
                pathless = true;
                format!("**/{glob}/**")
            }
        })
        .collect();
    let mut rooted = false;
    let anywhere: Vec<String> = any_case
        .iter()
        .map(|glob| {
            if glob.starts_with(['!', '/', '*']) || !glob.contains('/') {
                glob.clone()
            } else {
                rooted = true;
                format!("**/{glob}")
            }
        })
        .collect();
    let mut fallbacks = Vec::new();
    if any_case != globs {
        fallbacks.push((any_case, "without regard to case"));
    }
    if pathless {
        fallbacks.push((below, "below the directories of that name"));
    }
    if rooted {
        fallbacks.push((anywhere, "at any depth"));
    }
    fallbacks
}

/// The words of a text that is worth a loose search: a name of two or three words
/// (`refreshDelay`), or a phrase of two or three (`rotation window`). Longer names and
/// anything with punctuation are searched as written only.
fn loose_words(text: &str) -> Option<Vec<String>> {
    if !text
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == ' ')
    {
        return None;
    }
    let words: Vec<String> = crate::context::search::name_words(text)
        .into_iter()
        .filter(|word| word.chars().count() >= 3 && word.chars().all(char::is_alphabetic))
        .collect();
    let all = crate::context::search::name_words(text).len();
    ((2..=3).contains(&words.len()) && words.len() == all).then_some(words)
}

/// A pattern for the lines that hold every word, in any order.
fn all_words(words: &[String]) -> String {
    let mut orders: Vec<Vec<usize>> = vec![Vec::new()];
    for _ in words {
        orders = orders
            .into_iter()
            .flat_map(|order| {
                (0..words.len())
                    .filter(|i| !order.contains(i))
                    .map(|i| [order.as_slice(), &[i]].concat())
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    orders
        .iter()
        .map(|order| {
            order
                .iter()
                .map(|&i| words[i].as_str())
                .collect::<Vec<_>>()
                .join(".*")
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Lines after a single match that are shown with it.
const TRAIL_LINES: u32 = 20;

/// The few places a text occurs are what gets read next, so show them with the matches:
/// a single match with more of what follows it, several with the lines around each. A
/// requested `context` decides instead: that many lines around every match, or none.
fn surroundings(ws: &agent::Workspace, answer: &mut Answer, context: Option<u32>) {
    let (lead, trail) = match (context, answer.items.len()) {
        (Some(0), _) => return,
        (Some(n), _) => (n, n),
        (None, 1) => (cmd_code::LEAD_LINES, TRAIL_LINES),
        (None, n) if n <= cmd_code::FEW_PLACES => (cmd_code::LEAD_LINES, cmd_code::TRAIL_LINES),
        _ => return,
    };
    cmd_code::attach_places(ws, answer, lead, trail);
    let shown: usize = answer.excerpts.iter().map(|e| e.lines.len()).sum();
    if context.is_some() && shown >= EXCERPT_LINES {
        answer.note(format!(
            "the lines around the matches end after {EXCERPT_LINES} lines; the other matches are listed only"
        ));
    }
}

/// The identifier a declaration-shaped text names: `sealed interface Name`, `fun name(`.
/// Such a text misses on any difference in keywords, so its miss says little by itself.
fn declared_name(args: &FindArgs) -> Option<&str> {
    const WORDS: &[&str] = &[
        "abstract",
        "actual",
        "annotation",
        "async",
        "class",
        "companion",
        "const",
        "data",
        "def",
        "enum",
        "expect",
        "export",
        "final",
        "fn",
        "fun",
        "func",
        "function",
        "impl",
        "inline",
        "interface",
        "internal",
        "lateinit",
        "let",
        "module",
        "namespace",
        "object",
        "open",
        "override",
        "private",
        "protected",
        "protocol",
        "pub",
        "public",
        "record",
        "sealed",
        "static",
        "struct",
        "suspend",
        "trait",
        "type",
        "typealias",
        "val",
        "value",
        "var",
    ];
    // The words that introduce a declaration; a modifier alone (`private`, `open`) does not.
    const DEFINERS: &[&str] = &[
        "class",
        "const",
        "def",
        "enum",
        "fn",
        "fun",
        "func",
        "function",
        "impl",
        "interface",
        "namespace",
        "protocol",
        "struct",
        "trait",
        "typealias",
        "val",
        "var",
    ];
    // Further definers, kept apart only because they are everyday words as well.
    const EVERYDAY: &[&str] = &["let", "module", "object", "record", "type"];
    if args.regex {
        return None;
    }
    let mut tokens = args.text.split_whitespace();
    let last = tokens.next_back()?;
    let end = last
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(last.len());
    let (name, rest) = last.split_at(end);
    let code_like = name
        .chars()
        .any(|c| c.is_uppercase() || c.is_numeric() || c == '_');
    let mut keywords = 0;
    let mut definer = false;
    for token in tokens {
        if !WORDS.contains(&token) {
            return None;
        }
        definer |= DEFINERS.contains(&token) || EVERYDAY.contains(&token);
        keywords += 1;
    }
    // Declaration punctuation after the name settles it; without any, the name has to be
    // written like code: `class action` and `open file` are prose.
    (keywords > 0
        && !WORDS.contains(&name)
        && ((definer && code_like) || !rest.is_empty())
        && name.chars().next().is_some_and(|c| !c.is_numeric())
        && rest.chars().all(|c| "(<:{=".contains(c)))
    .then_some(name)
}

/// Answer the miss of a declaration-shaped text for the name: `None` when the name is
/// declared after all, with its declaration lines as the answer.
fn declaration_miss(
    ws: &agent::Workspace,
    args: &FindArgs,
    name: &str,
    searched: Option<usize>,
    answer: &mut Answer,
) -> Option<KbError> {
    // The name is looked up in the whole checkout; the text was only searched in the
    // files the globs select, and the note says no more than that.
    let scope = if args.globs.is_empty() && args.paths.is_empty() {
        "no line"
    } else {
        "no line of the files the glob(s) select"
    };
    let (hits, confidence, verb) = match cmd_code::sighting(ws, name) {
        Sighting::Unknown => return Some(miss(args, searched)),
        Sighting::Absent(files) => return Some(cmd_code::absent(ws, name, files, answer)),
        Sighting::Used(found) => return Some(cmd_code::used(ws, name, &found, answer)),
        Sighting::Declared(hits) => (hits, "lexical", "is declared as shown"),
        Sighting::Possible(hits) => (hits, "possible", "may be declared as shown"),
    };
    answer.source(cmd_code::lexical_source());
    answer.note(format!("{scope} reads {:?}; `{name}` {verb}", args.text));
    answer.items = hits
        .into_iter()
        .map(|hit| {
            Item::new("definition", cmd_code::LEXICAL)
                .name(name)
                .at(hit.path, Some(hit.line))
                .detail(grep::hit_detail(&hit.text))
                .confidence(confidence)
        })
        .collect();
    None
}

/// A miss names what was searched, so an absent text is not asked for again in other words:
/// the whole checkout, the files the globs select, or globs that select nothing.
fn miss(args: &FindArgs, searched: Option<usize>) -> KbError {
    let text = &args.text;
    let restricted = !args.globs.is_empty() || !args.paths.is_empty();
    let directory_glob = args
        .globs
        .iter()
        .any(|g| !g.starts_with('!') && !g.contains(['/', '.']));
    let error = match searched {
        Some(0) if restricted => {
            agent::not_found(format!("no match for {text:?}: the glob(s) select no file"))
        }
        Some(n) if !restricted => agent::not_found(format!(
            "no match for {text:?} in the {n} file(s) of this checkout"
        )),
        Some(n) => agent::not_found(format!(
            "no match for {text:?} in the {n} file(s) the glob(s) select"
        )),
        None => agent::not_found(format!("no match for {text:?}")),
    };
    if directory_glob {
        error.with_hint("to search below a directory, use a glob such as `--glob '**/DIR/**'`")
    } else {
        error
    }
}
