//! A faithful numbered excerpt of one working-tree file. Keep its locator once so its
//! source can be cited without making each line repeat a path or kind. Several ranges may
//! be asked for in one call, which costs an agent one round trip instead of one per range.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

use serde_json::{Value, json};

use super::{Ctx, args::ReadArgs, session};
use crate::answer::{EXCERPT_LINES, Excerpt};
use crate::context::search::name_words;
use crate::error::{ErrorCode, KbError, Result};
use crate::git::Git;
use crate::output::CommandOutput;
use crate::source::{SourceTree, WorkingTreeSource};
use crate::util::{PathExt, check_rel_path, rel_string, safe_join};

const DEFAULT_LINES: u32 = 40;
/// Lines one call returns over all its ranges.
pub(super) const MAX_CALL_LINES: usize = 240;
/// Lines of each later range that a long range before it leaves room for.
const FAIR_LINES: usize = 80;
const MAX_RANGES: usize = 12;
const MAX_EXCERPT_BYTES: usize = 32 * 1024;
const MAX_LIST_BYTES: usize = 16 * 1024 * 1024;
/// Files larger than this are not opened for an answer's excerpt.
const MAX_ATTACH_BYTES: usize = 2 * 1024 * 1024;

struct Range {
    file: String,
    first: u32,
    last: u32,
}

impl Range {
    fn len(&self) -> usize {
        (self.last.saturating_sub(self.first) as usize).saturating_add(1)
    }
}

pub fn run(ctx: &Ctx, args: &ReadArgs) -> Result<CommandOutput> {
    let host = session::detect_host(ctx)?;
    let root = host.as_ref().map_or(ctx.env.kb_root.as_path(), |h| &h.root);
    let ranges = ranges(root, args)?;
    let most = args.lines.map_or(MAX_CALL_LINES, |n| n as usize);
    if let [r] = ranges.as_slice() {
        let max = most.min(MAX_CALL_LINES);
        let (value, text, _) = range(root, &r.file, r.first, r.last, max)?;
        return Ok(CommandOutput::new(value, text));
    }
    if ranges.len() > MAX_RANGES {
        return Err(KbError::invalid_input(format!(
            "one call reads at most {MAX_RANGES} ranges"
        )));
    }
    let mut text = String::new();
    let mut values = Vec::new();
    let mut left = MAX_CALL_LINES;
    let mut unread = Vec::new();
    let mut failure = None;
    for (index, r) in ranges.iter().enumerate() {
        if left == 0 {
            unread.push(format!("{} {} {}", r.file, r.first, r.last));
            continue;
        }
        let later: usize = ranges[index + 1..]
            .iter()
            .map(|r| r.len().min(FAIR_LINES))
            .sum();
        let room = left.saturating_sub(later).max(FAIR_LINES.min(left));
        match range(root, &r.file, r.first, r.last, most.min(room)) {
            Ok((value, part, shown)) => {
                left -= shown;
                text.push_str(&part);
                values.push(value);
            }
            // One bad range does not cost the others; the call fails only when all do.
            Err(e) => {
                let hint = e.hint.as_deref().map(|h| format!(" ({h})"));
                let _ = writeln!(
                    text,
                    "-- {} {} {}: {}{}",
                    r.file,
                    r.first,
                    r.last,
                    e.message,
                    hint.unwrap_or_default()
                );
                let mut value = json!({"path": r.file, "error": e.message});
                if let Some(hint) = &e.hint {
                    value["hint"] = json!(hint);
                }
                values.push(value);
                failure = failure.or(Some(e));
            }
        }
    }
    if !unread.is_empty() {
        let _ = writeln!(
            text,
            "-- not read, {MAX_CALL_LINES} lines per call: {}",
            unread.join("; ")
        );
    }
    let all_failed = values.iter().all(|v| v.get("error").is_some());
    let out = CommandOutput::new(
        json!({"source": "working-tree", "ranges": values, "unread": unread}),
        text,
    );
    Ok(match failure {
        Some(e) if all_failed => out.with_failure(e),
        _ => out,
    })
}

/// Line numbers as one word of the command line.
#[derive(Clone, Copy)]
enum Lines {
    One(u32),
    Span(u32, u32),
}

/// `12`, `12-40` or `12-` (to the end); `None` for a word that is no line number, which
/// names a file. A number no file has lines for is the largest there is.
fn line_numbers(word: &str) -> Option<Lines> {
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<u32>().unwrap_or(u32::MAX))
    };
    match word.split_once('-') {
        Some((first, "")) => Some(Lines::Span(number(first)?, u32::MAX)),
        Some((first, last)) => Some(Lines::Span(number(first)?, number(last)?)),
        None => number(word).map(Lines::One),
    }
}

/// The ranges of a call: a file with its lines (`FILE [FIRST [LAST]]`, `FILE FIRST-LAST`,
/// `FILE:FIRST`, `FILE:FIRST-LAST`), then more of them, or the lines of another range of
/// the file named last (`FIRST LAST`, `FIRST-LAST`). A word of digits is therefore always
/// a line number, except as the first word; elsewhere such a file is read by its path
/// (`./7`).
fn ranges(root: &Path, args: &ReadArgs) -> Result<Vec<Range>> {
    let mut ranges = Vec::new();
    let mut file = String::new();
    let mut next = Some(args.file.as_str());
    let mut rest = args.ranges.as_slice();
    loop {
        let mut lines = None;
        if let Some(word) = next.take() {
            let (path, named) = located(root, word);
            file = path.to_owned();
            lines = named;
        }
        if lines.is_none() {
            let words: Vec<Lines> = rest.iter().map_while(|w| line_numbers(w)).take(2).collect();
            let used = match words.as_slice() {
                [Lines::One(first), Lines::One(last)] => {
                    lines = Some((*first, Some(*last)));
                    2
                }
                [Lines::Span(first, last), ..] => {
                    lines = Some((*first, Some(*last)));
                    1
                }
                [Lines::One(first), ..] => {
                    lines = Some((*first, None));
                    1
                }
                [] => 0,
            };
            rest = &rest[used..];
        }
        let (first, last) = lines.unwrap_or((1, None));
        if first == 0 || last == Some(0) {
            return Err(KbError::invalid_input("lines are numbered from 1"));
        }
        let count = args.lines.unwrap_or(DEFAULT_LINES);
        ranges.push(Range {
            file: file.clone(),
            first,
            last: last.unwrap_or(first.saturating_add(count - 1)),
        });
        match rest {
            [] => return Ok(ranges),
            // A further range of the same file names both of its ends: a lone number is
            // more likely one that was forgotten.
            [word, after @ ..] => match (line_numbers(word), after.first()) {
                (None, _) => {
                    next = Some(word);
                    rest = after;
                }
                (Some(Lines::Span(..)), _) => {}
                (Some(Lines::One(_)), Some(last))
                    if matches!(line_numbers(last), Some(Lines::One(_))) => {}
                _ => {
                    return Err(KbError::invalid_input(
                        "each further range is FILE FIRST LAST, or FIRST LAST for the same file",
                    ));
                }
            },
        }
    }
}

/// The file of a location as kb and other tools print it, with the lines it names:
/// `path:12`, `path:12-40` or `path:12:5` (line and column). A file whose own name reads
/// like that is taken as it is.
fn located<'a>(root: &Path, word: &'a str) -> (&'a str, Option<(u32, Option<u32>)>) {
    let split = |word: &'a str| {
        let (path, lines) = word.rsplit_once(':')?;
        Some((path, line_numbers(lines)?)).filter(|(path, _)| !path.is_empty())
    };
    let Some((path, lines)) = split(word).filter(|_| !root.join(word).is_file()) else {
        return (word, None);
    };
    match lines {
        Lines::Span(first, last) => (path, Some((first, Some(last)))),
        Lines::One(number) => match split(path) {
            Some((path, Lines::One(line))) => (path, Some((line, None))),
            _ => (path, Some((number, None))),
        },
    }
}

/// `file` as the checkout names it: its own absolute path is dropped, `.` and inner `..`
/// are resolved. What stays absolute or leaves the checkout is refused by the path check.
pub(super) fn in_checkout(root: &Path, file: &str) -> String {
    // Both separators name a path on Windows, where other tools print the other one.
    let slashed = cfg!(windows).then(|| file.replace('\\', "/"));
    let file = slashed.as_deref().unwrap_or(file);
    let path = Path::new(file);
    let inside = path.is_absolute().then(|| {
        rel_string(root, path).or_else(|| {
            // The checkout may be named through a link, as `/tmp` is on macOS.
            let root = root.canonical().ok()?;
            if path.canonical().is_ok_and(|path| path == root) {
                return Some(String::new());
            }
            let parent = path.parent()?.canonical().ok()?;
            rel_string(&root, &parent.join(path.file_name()?))
        })
    });
    let file = inside.flatten().unwrap_or_else(|| file.to_owned());
    if file.starts_with('/') {
        return file;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in file.split('/') {
        match part {
            "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// One range: its JSON, its text and the number of lines shown.
fn range(
    root: &Path,
    file: &str,
    first: u32,
    last: u32,
    max_lines: usize,
) -> Result<(Value, String, usize)> {
    let source = WorkingTreeSource::new(root);
    if last < first {
        return Err(KbError::invalid_input("LAST must be at or after FIRST"));
    }
    let selector = in_checkout(root, file);
    let selector = selector.as_str();
    check_rel_path(selector).map_err(|e| {
        KbError::unsafe_path(e)
            .with_hint("kb reads the files of this checkout, by their path in it")
    })?;
    if selector
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return Err(KbError::unsafe_path(
            "Git metadata is outside the source tree",
        ));
    }

    let (path, bytes) = match source.read_path(selector)? {
        Some(bytes) => (selector.to_owned(), bytes),
        None => {
            let path = match_path(root, selector)?;
            let bytes = source.read_path(&path)?.ok_or_else(|| missing(&path))?;
            (path, bytes)
        }
    };
    let contents = std::str::from_utf8(&bytes)
        .map_err(|_| KbError::invalid_input(format!("`{path}` is not UTF-8 text")))?;
    excerpt(&path, contents, first, last, max_lines)
}

/// Lines `first..=end` of a code-root file for an answer's excerpt, at most `max`.
/// `None` when the file is missing, unsafe, large or not plain text: the excerpt is a
/// convenience on an answer that already holds.
pub(super) fn attach(root: &Path, path: &str, first: u32, end: u32, max: usize) -> Option<Excerpt> {
    check_rel_path(path).ok()?;
    if path
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return None;
    }
    let bytes = WorkingTreeSource::new(root).read_path(path).ok()??;
    if bytes.len() > MAX_ATTACH_BYTES {
        return None;
    }
    let contents = std::str::from_utf8(&bytes).ok()?;
    let total = u32::try_from(contents.lines().count()).ok()?;
    let first = first.max(1);
    let end = end.min(total);
    if first > end {
        return None;
    }
    let lines: Vec<String> = contents
        .lines()
        .skip((first - 1) as usize)
        .take(((end - first + 1) as usize).min(max))
        .map(str::to_owned)
        .collect();
    // An excerpt is as large as one `read` may be, in JSON too: a minified file whose
    // few lines run to megabytes is named by its item and read on request.
    if lines
        .iter()
        .any(|line| line.chars().any(|c| c.is_control() && c != '\t'))
        || lines.iter().map(|line| line.len() + 12).sum::<usize>() > MAX_EXCERPT_BYTES
    {
        return None;
    }
    let shown_last = first + lines.len() as u32 - 1;
    Some(Excerpt {
        path: path.to_owned(),
        first_line: first,
        lines,
        next_line: (shown_last < end).then_some(shown_last + 1),
    })
}

/// Excerpts for several located spans `(path, first, end)`: spans of one file that touch
/// are merged, files keep the order in which they were first named, and all excerpts
/// together hold at most [`EXCERPT_LINES`] lines. Spans beyond that are left out; the
/// items that located them still name their lines.
pub(super) fn attach_spans(root: &Path, spans: &[(String, u32, u32)]) -> Vec<Excerpt> {
    let mut files: Vec<(&str, Vec<(u32, u32)>)> = Vec::new();
    for (path, first, end) in spans {
        let span = ((*first).max(1), (*end).max(*first).max(1));
        match files.iter_mut().find(|(p, _)| p == path) {
            Some((_, list)) => list.push(span),
            None => files.push((path, vec![span])),
        }
    }
    let mut left = EXCERPT_LINES;
    let mut bytes = MAX_EXCERPT_BYTES;
    let mut excerpts = Vec::new();
    for (path, mut list) in files {
        list.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (first, end) in list {
            match merged.last_mut() {
                Some(last) if first <= last.1.saturating_add(1) => last.1 = last.1.max(end),
                _ => merged.push((first, end)),
            }
        }
        for (first, end) in merged {
            if left == 0 {
                return excerpts;
            }
            if let Some(excerpt) = attach(root, path, first, end, left) {
                // The excerpts of one answer are together as large as one `read` may be.
                let size: usize = excerpt.lines.iter().map(|line| line.len() + 12).sum();
                if size > bytes {
                    continue;
                }
                bytes -= size;
                left -= excerpt.lines.len();
                excerpts.push(excerpt);
            }
        }
    }
    excerpts
}

fn missing(selector: &str) -> KbError {
    KbError::new(ErrorCode::NotFound, format!("no file matches `{selector}`"))
}

/// The files `read` covers: tracked and untracked files of the work tree that are not
/// ignored, sorted. Empty outside a Git work tree.
pub(super) fn listed_files(root: &Path) -> Result<Vec<String>> {
    if crate::git::toplevel(root).is_none() {
        return Ok(Vec::new());
    }
    let files = Git::new(root).run_bytes_limited(
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
        ],
        MAX_LIST_BYTES,
    )?;
    let mut listed: Vec<String> = files
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .filter_map(|p| std::str::from_utf8(p).ok())
        .map(str::to_owned)
        .collect();
    listed.sort_unstable();
    listed.dedup();
    Ok(listed)
}

/// The one listed file that `selector` names by the end of its path or by its stem, as
/// written or else without regard to letter case.
fn match_path(root: &Path, selector: &str) -> Result<String> {
    if crate::git::toplevel(root).is_none() {
        return Err(missing(selector));
    }
    let listed = listed_files(root)?;
    let named = |selector: &str, any_case: bool| -> Vec<&String> {
        listed
            .iter()
            .filter(|path| {
                let lower = any_case.then(|| path.to_lowercase());
                let path = Path::new(lower.as_ref().unwrap_or(path));
                path.ends_with(selector)
                    || (!selector.contains('/') && path.file_stem() == Some(selector.as_ref()))
            })
            .filter(|path| safe_join(root, path).is_ok_and(|p| p.is_file()))
            .collect()
    };
    let mut matches = named(selector, false);
    if matches.is_empty() {
        matches = named(&selector.to_lowercase(), true);
    }
    match matches.as_slice() {
        // The whole listing was checked: another spelling of the name will not find it.
        [] => {
            let error = KbError::new(
                ErrorCode::NotFound,
                format!(
                    "no file matches `{selector}` among the {} file(s) of this checkout",
                    listed.len()
                ),
            );
            let near = similar(root, selector, &listed);
            Err(if near.is_empty() {
                error
            } else {
                error.with_hint(format!("similar: {}", near.join(", ")))
            })
        }
        [path] => Ok((*path).clone()),
        _ => {
            let shown: Vec<&str> = matches.iter().take(6).map(|p| p.as_str()).collect();
            Err(KbError::invalid_input(format!(
                "`{selector}` matches {} paths: {}",
                matches.len(),
                shown.join(", ")
            ))
            .with_hint("pass a longer suffix or the exact path"))
        }
    }
}

/// Up to three files that a path which names none may have meant: files whose path holds
/// every word of the requested file name, because the file was moved (`ui/panel.rs`),
/// split (`panel/main.rs`) or named from memory. Those that share more of the requested
/// path, then those with fewer other words, come first.
fn similar(root: &Path, selector: &str, listed: &[String]) -> Vec<String> {
    let words = |path: &Path| -> BTreeSet<String> {
        name_words(&path.with_extension("").to_string_lossy())
            .into_iter()
            .collect()
    };
    let requested = Path::new(selector);
    let name: BTreeSet<String> = requested
        .file_stem()
        .map(|stem| name_words(&stem.to_string_lossy()))
        .unwrap_or_default()
        .into_iter()
        .collect();
    let all = words(requested);
    if !name.iter().any(|word| word.chars().count() >= 3) {
        return Vec::new();
    }
    // A word also counts when one spelling begins the other (`config`, `configuration`).
    let holds = |held: &BTreeSet<String>, word: &String| {
        held.contains(word)
            || held.iter().any(|other| {
                word.len().min(other.len()) >= 4
                    && (other.starts_with(word.as_str()) || word.starts_with(other.as_str()))
            })
    };
    let mut near: Vec<(usize, bool, usize, &String)> = listed
        .iter()
        .filter_map(|path| {
            let file = Path::new(path);
            let held = words(file);
            name.iter().all(|word| holds(&held, word)).then(|| {
                (
                    all.difference(&held).count(),
                    requested.extension().is_some() && file.extension() != requested.extension(),
                    held.difference(&all).count(),
                    path,
                )
            })
        })
        .collect();
    near.sort_unstable();
    // Git also lists the files that were deleted without staging it.
    near.into_iter()
        .map(|(_, _, _, path)| path)
        .filter(|path| safe_join(root, path).is_ok_and(|p| p.is_file()))
        .take(3)
        .cloned()
        .collect()
}

fn excerpt(
    path: &str,
    contents: &str,
    first: u32,
    last: u32,
    max_lines: usize,
) -> Result<(Value, String, usize)> {
    let mut text = format!("{path}\n");
    let mut lines = Vec::new();
    let mut next_line = None;
    for (index, body) in (1..=last).zip(contents.lines()).skip((first - 1) as usize) {
        if lines.len() == max_lines || text.len() + body.len() + 12 > MAX_EXCERPT_BYTES {
            if lines.is_empty() {
                return Err(KbError::invalid_input(format!(
                    "`{path}:{index}` exceeds the {MAX_EXCERPT_BYTES}-byte excerpt limit"
                )));
            }
            next_line = Some(index);
            break;
        }
        if body.chars().any(|c| c.is_control() && c != '\t') {
            return Err(KbError::invalid_input(format!(
                "`{path}:{index}` contains non-text control characters"
            )));
        }
        let _ = writeln!(text, "{index}:{body}");
        lines.push(body);
    }
    let total = u32::try_from(contents.lines().count()).unwrap_or(u32::MAX);
    if lines.is_empty() {
        return Err(KbError::new(
            ErrorCode::NotFound,
            format!("`{path}` ends at line {total}; there is no line {first}"),
        ));
    }
    let shown_last = first + (lines.len() - 1) as u32;
    // Say where the file ends, so the next read neither overlaps nor runs past it.
    if let Some(next) = next_line {
        let end = if last >= total { " (end of file)" } else { "" };
        let _ = writeln!(
            text,
            "-- truncated; resume at line {next} through {}{end}",
            last.min(total)
        );
    } else if shown_last == total {
        let lines = if total == 1 { "line" } else { "lines" };
        let _ = writeln!(text, "-- end of file ({total} {lines})");
    }
    let shown = lines.len();
    Ok((
        json!({
            "source": "working-tree",
            "path": path,
            "first_line": first,
            "last_line": shown_last,
            "next_line": next_line,
            "total_lines": total,
            "lines": lines,
        }),
        text,
        shown,
    ))
}
