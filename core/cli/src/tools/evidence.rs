//! Which lines of a command's output an answer shows when it cannot show all of them.
//! Pure: `kb run` and `kb check` share it.
//!
//! A failed command is asked about its failure, so the lines that locate a problem come
//! first (compiler errors, panics, failed tests, each with the lines that belong to it),
//! then the end of the output. The patterns are heuristics: some of the end is always
//! shown. A command that succeeded shows its beginning and, mostly, its end. The shown
//! lines keep their order, and what is left out between them is counted.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::process::Stream;

/// Characters of one line that are kept.
pub const MAX_LINE: usize = 4000;
/// Lines after a diagnostic that may belong to it (a code frame, a diff).
const CONTEXT: usize = 12;

/// Printed lines that are not blank, in order, without control sequences.
#[derive(Debug, Default)]
pub struct Output {
    lines: Vec<Line>,
    /// Lines that were not kept in memory, by the index of the line they stood before.
    missing: BTreeMap<usize, usize>,
}

#[derive(Debug)]
struct Line {
    text: String,
    /// The first line after a blank one, or of its stream.
    starts: bool,
}

/// One entry of an excerpt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Line(String),
    /// This many lines are left out here.
    Omitted(usize),
}

/// One entry of an excerpt before its text is made.
enum Slot {
    Line(usize),
    Omitted(usize),
}

/// Whether `stream` holds no line an answer could show: it is empty, or all of it is blanks
/// and control sequences.
pub fn is_blank(stream: &Stream) -> bool {
    if stream.lines() == 0 {
        return true;
    }
    let (text, rest) = stream.kept();
    let text = String::from_utf8_lossy(&text);
    rest.is_none() && text.lines().all(|line| plain(line).trim().is_empty())
}

impl Output {
    /// The output of `streams`, one after the other: tools print their verdict last, on
    /// stdout or on stderr, and the order between the two is not reproducible.
    pub fn of(streams: &[&Stream]) -> Output {
        let mut output = Output::default();
        for stream in streams {
            let before = output.lines.len();
            let (head, tail) = stream.kept();
            output.add(&String::from_utf8_lossy(&head));
            if let Some(tail) = tail {
                let gap = output.lines.len();
                // The end starts in the middle of a line.
                let tail = String::from_utf8_lossy(&tail);
                output.add(tail.split_once('\n').map_or("", |(_, rest)| rest));
                let kept = output.lines.len() - before;
                output
                    .missing
                    .insert(gap, stream.lines().saturating_sub(kept));
            }
        }
        output
    }

    fn add(&mut self, text: &str) {
        let mut starts = true;
        for line in text.lines() {
            let text = plain(line);
            if text.trim().is_empty() {
                starts = true;
                continue;
            }
            self.lines.push(Line { text, starts });
            starts = false;
        }
    }

    /// Lines the command printed, those that were not kept included.
    pub fn total(&self) -> usize {
        self.lines.len() + self.missing.values().sum::<usize>()
    }

    /// Characters of the longest line.
    pub fn width(&self) -> usize {
        let widths = self.lines.iter().map(|line| line.text.chars().count());
        widths.max().unwrap_or(0)
    }

    /// Without progress lines and generic advice.
    pub fn useful(mut self) -> Output {
        self.lines.retain(|line| !is_noise(&line.text));
        self.missing.clear();
        self
    }

    /// The line that says most: of the first diagnostic, else the last one.
    pub fn headline(&self) -> Option<String> {
        let unit = self.units().into_iter().min_by_key(|unit| unit.rank);
        let first = unit.map(|unit| unit.lines[0]);
        let i = first.or_else(|| self.lines.len().checked_sub(1))?;
        Some(self.line(i))
    }

    /// At most `room` entries for a command that succeeded: its beginning and its end.
    pub fn ends(&self, room: usize) -> Vec<Part> {
        if room < 2 {
            let last = self.lines.len().checked_sub(1).filter(|_| room == 1);
            return last.map(|i| Part::Line(self.line(i))).into_iter().collect();
        }
        let mut selected: BTreeSet<usize> = self.lines.len().checked_sub(1).into_iter().collect();
        for i in 0..self.lines.len().min(room / 4) {
            self.widen(&mut selected, &[i], room);
        }
        self.fill(&mut selected, room, |_| true);
        self.parts(&selected)
    }

    /// At most `room` entries for a command that failed: all of its output when that fits,
    /// else the diagnostics, then its end.
    pub fn diagnostics(&self, room: usize) -> Vec<Part> {
        if self.total() <= room {
            return self.parts(&(0..self.lines.len()).collect());
        }
        if room < 2 {
            let line = self.headline().filter(|_| room == 1);
            return line.map(Part::Line).into_iter().collect();
        }
        let mut units = self.units();
        // Compilers repeat a diagnostic per target. The same headline with other lines below
        // it is not a repetition: those lines may still be shown.
        let (mut seen, mut whole) = (HashSet::new(), HashSet::new());
        let mut repeated = HashSet::new();
        units.retain(|unit| {
            let text = |i: usize| self.lines[i].text.as_str();
            let all = || unit.lines.iter().copied().chain(unit.context.clone());
            if !whole.insert(all().map(text).collect::<Vec<_>>()) {
                repeated.extend(all());
            }
            seen.insert(unit.lines.iter().map(|i| text(*i)).collect::<Vec<_>>())
        });
        let failed = units.iter().any(|unit| unit.rank != Rank::Warning);
        units.retain(|unit| !failed || unit.rank != Rank::Warning);
        units.sort_by_key(|unit| unit.rank);
        let telling = |i: usize| !repeated.contains(&i) && !is_noise(&self.lines[i].text);

        let mut selected = BTreeSet::new();
        let (first, others) = units.split_at(units.len().min(1));
        for i in first.iter().flat_map(|unit| &unit.lines) {
            self.widen(&mut selected, &[*i], room);
        }
        // Some of the end in any case: the patterns may have missed what matters.
        let reserve = (room / 4).max(1);
        let end = (0..self.lines.len()).rev().filter(|i| telling(*i));
        for i in end.take(reserve) {
            self.widen(&mut selected, &[i], room);
        }
        self.fill(&mut selected, reserve, |_| true);
        for unit in others.iter().take(room) {
            self.widen(&mut selected, &unit.lines, room);
        }
        for unit in &units {
            let shown = selected.contains(&unit.lines[0]);
            for i in unit.context.clone().filter(|_| shown) {
                self.widen(&mut selected, &[i], room);
            }
        }
        self.fill(&mut selected, room, telling);
        self.parts(&selected)
    }

    /// Give the room that is left to the `wanted` lines nearest to the end.
    fn fill(&self, selected: &mut BTreeSet<usize>, room: usize, wanted: impl Fn(usize) -> bool) {
        for i in (0..self.lines.len()).rev().filter(|i| wanted(*i)) {
            if !selected.contains(&i) && !self.widen(selected, &[i], room) {
                break;
            }
        }
    }

    /// Add `lines` if the excerpt still fits in `room` entries.
    fn widen(&self, selected: &mut BTreeSet<usize>, lines: &[usize], room: usize) -> bool {
        let mut wider = selected.clone();
        wider.extend(lines);
        let fits = self.layout(&wider).len() <= room;
        if fits {
            *selected = wider;
        }
        fits
    }

    /// The excerpt that shows the `selected` lines.
    fn parts(&self, selected: &BTreeSet<usize>) -> Vec<Part> {
        let part = |slot| match slot {
            Slot::Line(i) => Part::Line(self.line(i)),
            Slot::Omitted(count) => Part::Omitted(count),
        };
        self.layout(selected).into_iter().map(part).collect()
    }

    /// The selected lines with a count of what is left out before, between and after them.
    fn layout(&self, selected: &BTreeSet<usize>) -> Vec<Slot> {
        let mut slots = Vec::new();
        let mut next = 0;
        for i in selected.iter().copied().chain([self.lines.len()]) {
            let missing: usize = self.missing.range(next..=i).map(|(_, n)| n).sum();
            match i - next + missing {
                0 => {}
                // A marker would take as much room as the line.
                1 if missing == 0 => slots.push(Slot::Line(next)),
                omitted => slots.push(Slot::Omitted(omitted)),
            }
            if i < self.lines.len() {
                slots.push(Slot::Line(i));
            }
            next = i + 1;
        }
        slots
    }

    /// The text of a shown line. Not for deciding which to show: a line can be megabytes long.
    fn line(&self, i: usize) -> String {
        let text = crate::git::redact(&self.lines[i].text);
        crate::answer::clip(&text, MAX_LINE)
    }

    /// Every diagnostic with the lines that belong to it.
    fn units(&self) -> Vec<Unit> {
        let mut units = Vec::new();
        let mut i = 0;
        while i < self.lines.len() {
            let Some((rank, shape)) = classify(&self.lines[i].text) else {
                i += 1;
                continue;
            };
            let mut lines = vec![i];
            // The paragraph the headline opens: up to a blank line or the next headline.
            let limit = self.lines.len().min(i + 1 + 4 + CONTEXT);
            let end = (i + 1..limit)
                .find(|j| self.lines[*j].starts || classify(&self.lines[*j].text).is_some())
                .unwrap_or(limit);
            let rest = i + 1..end;
            let text = |j: &usize| self.lines[*j].text.trim_start();
            match shape {
                Shape::Line => {}
                Shape::Located => {
                    lines.extend(rest.clone().take(4).find(|j| text(j).starts_with("--> ")));
                }
                Shape::Following(count) => lines.extend(rest.clone().take(count).take_while(|j| {
                    !is_noise(&self.lines[*j].text) && !text(j).starts_with("stack backtrace")
                })),
                Shape::Indented => {
                    lines.extend(
                        rest.clone()
                            .take(1)
                            .filter(|j| self.lines[*j].text.starts_with(' ')),
                    );
                }
                Shape::Traceback => {
                    let frame = (i.saturating_sub(8)..i)
                        .rev()
                        .find(|j| text(j).starts_with("File \""));
                    lines.extend(frame);
                    lines.sort_unstable();
                }
            }
            let after = lines.last().map_or(i, |last| last + 1).max(i + 1);
            units.push(Unit {
                rank,
                lines,
                context: after.min(end)..end.min(after + CONTEXT),
            });
            i += 1;
        }
        units
    }
}

/// How much a line says about the cause of a failure, most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    /// Names a cause, usually with its place.
    Error,
    /// Names something that failed.
    Failure,
    Warning,
}

/// The lines that belong to a headline.
#[derive(Debug, Clone, Copy)]
enum Shape {
    Line,
    /// The `--> path:line` below it.
    Located,
    /// Up to this many lines below it: a panic's message and its left and right values.
    Following(usize),
    /// The next line when it is indented: where a JVM test failed.
    Indented,
    /// The stack frame above it: Python prints the exception last.
    Traceback,
}

#[derive(Debug)]
struct Unit {
    rank: Rank,
    lines: Vec<usize>,
    context: std::ops::Range<usize>,
}

/// `path:line: message` or `path:line:column: message`.
static LOCATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z]:)?[^\s:]*\.[A-Za-z][A-Za-z0-9]*:\d+(?::\d+)?:(.*)")
        .expect("a valid pattern")
});
/// `path(line,column): error ...` as TypeScript and MSBuild print it.
static BRACKETED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\S[^()]*\(\d+(?:,\d+)*\)\s*:\s*(.*)").expect("a valid pattern"));
/// The last line of a Python or JVM exception.
static EXCEPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:Caused by: |Exception in thread \S+ )?[A-Za-z_][\w.$]*(?:Error|Exception)(?::|$)",
    )
    .expect("a valid pattern")
});
/// `In script.sh line 3:` of ShellCheck.
static SHELLCHECK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^In .+ line \d+:$").expect("a valid pattern"));

/// What the headline of a diagnostic announces, or `None` for any other line.
fn classify(line: &str) -> Option<(Rank, Shape)> {
    let text = line.trim_start();
    // The rest of a very long line is data.
    let text = &text[..text.floor_char_boundary(MAX_LINE)];
    let lower = text
        .chars()
        .take(200)
        .collect::<String>()
        .to_ascii_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| lower.starts_with(p));
    let severity = |message: &str| {
        let message = message.trim_start().to_ascii_lowercase();
        if ["warning", "note", "info", "style", "hint", "help"]
            .iter()
            .any(|p| message.starts_with(p))
        {
            Rank::Warning
        } else {
            Rank::Error
        }
    };
    if text.contains("panicked at ") {
        return Some((Rank::Error, Shape::Following(4)));
    }
    // Cargo's and rustc's closing lines name no cause.
    if starts(&[
        "error: test failed, to rerun",
        "error: could not compile",
        "error: aborting due to",
        "error: process didn't exit successfully",
    ]) {
        return Some((Rank::Failure, Shape::Line));
    }
    if starts(&[
        "error:",
        "error[",
        "error ",
        "fatal:",
        "fatal error",
        "panic:",
        "[error]",
    ]) {
        return Some((Rank::Error, Shape::Located));
    }
    if text.starts_with("e: ") || text.starts_with("E  ") {
        return Some((Rank::Error, Shape::Line));
    }
    if text.starts_with("Diff in ") || text.starts_with("FAIL: ") || text.starts_with("--- FAIL: ")
    {
        return Some((Rank::Error, Shape::Line));
    }
    if text.starts_with("* What went wrong:") {
        return Some((Rank::Error, Shape::Following(4)));
    }
    if SHELLCHECK.is_match(text) {
        return Some((Rank::Error, Shape::Following(3)));
    }
    if let Some(found) = LOCATED.captures(text).or_else(|| BRACKETED.captures(text)) {
        return Some((severity(&found[1]), Shape::Line));
    }
    if lower.contains(": error:") || lower.contains(": fatal error:") {
        return Some((Rank::Error, Shape::Line));
    }
    if EXCEPTION.is_match(text) {
        return Some((Rank::Error, Shape::Traceback));
    }
    if starts(&["warning:", "warning[", "w: "]) && !is_noise(text) {
        return Some((Rank::Warning, Shape::Located));
    }
    if text.contains("FAILED") || text.starts_with("not ok ") {
        return Some((Rank::Failure, Shape::Indented));
    }
    None
}

/// Cargo's and Gradle's progress, passed tests and advice that is the same for every failure.
/// Only what a tool prints in exactly this form: `Checking foreign keys: 3 orphans` is not
/// Cargo's `    Checking demo v0.1.0`.
fn is_noise(line: &str) -> bool {
    const ADVICE: [&str; 11] = [
        "* Try:",
        "> Run with --",
        "> Get more help at ",
        "* Get more help at ",
        "note: run with `RUST_BACKTRACE",
        "For more information about this error, try ",
        "Some errors have detailed explanations",
        "warning: build failed, waiting for other jobs",
        "npm error A complete log of this run",
        "npm ERR! A complete log of this run",
        "=== RUN ",
    ];
    const PROGRESS: [&str; 13] = [
        "Compiling",
        "Checking",
        "Finished",
        "Running",
        "Doc-tests",
        "Executable",
        "Downloading",
        "Downloaded",
        "Updating",
        "Locking",
        "Blocking",
        "Fresh",
        "Building",
    ];
    let text = line.trim_start();
    let word = text.split(' ').next().unwrap_or_default();
    // Cargo aligns its verbs to the right of a column of twelve.
    let aligned = line.len() - text.len() + word.len() == 12;
    (aligned && PROGRESS.contains(&word))
        || ADVICE.iter().any(|a| text.starts_with(a))
        || text.ends_with(" ... ok")
        || (text.starts_with("> Task ") && !text.contains("FAILED"))
}

/// `line` as a terminal shows it: without color and cursor sequences, without what a
/// carriage return overwrites, without trailing blanks. Tabs and indentation stay.
fn plain(line: &str) -> String {
    let line = line.trim_end();
    if !line.contains(|c: char| c.is_control() && c != '\t') {
        return line.to_string();
    }
    let mut text = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                // Parameters, then one final byte.
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            '\r' => text.clear(),
            '\t' => text.push(c),
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    text.truncate(text.trim_end().len());
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn output(texts: &[&str]) -> Output {
        let streams: Vec<Stream> = texts
            .iter()
            .map(|text| {
                let mut stream = Stream::new(1024 * 1024);
                stream.push(text.as_bytes());
                stream
            })
            .collect();
        Output::of(&streams.iter().collect::<Vec<_>>())
    }

    fn text(parts: &[Part]) -> Vec<String> {
        let text = |part: &Part| match part {
            Part::Line(line) => line.clone(),
            Part::Omitted(count) => format!("<{count}>"),
        };
        parts.iter().map(text).collect()
    }

    /// Lines shown and lines counted as omitted.
    fn counted(parts: &[Part]) -> usize {
        let count = |part: &Part| match part {
            Part::Line(_) => 1,
            Part::Omitted(count) => *count,
        };
        parts.iter().map(count).sum()
    }

    fn numbered(count: usize) -> String {
        (1..=count).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn no_excerpt_exceeds_its_room_or_loses_count() {
        let mut long = numbered(40);
        long.push_str("error[E0001]: synthetic\n  --> src/a.rs:1:2\n   |\n 1 | x\n\n");
        long.push_str(&numbered(40));
        long.push_str("thread 'a' panicked at src/b.rs:3:4:\nassertion failed\n");
        long.push_str(&numbered(9));
        let noise = "   Compiling demo v0.1.0\ntest a ... ok\n* Try:\n> Run with --info\n";
        let repeated = "error: a\n  why\n\nerror: a\n  why\n\nerror: a\n  other\n";
        let mixed = [&long, noise, repeated].concat();
        let sources = [
            "",
            "one\n",
            "one\ntwo\n",
            "error: a\nerror: b\n",
            noise,
            repeated,
            &long,
            &mixed,
        ];
        for source in sources {
            let output = output(&[source]);
            for room in 0..=output.total() + 1 {
                for parts in [output.ends(room), output.diagnostics(room)] {
                    assert!(parts.len() <= room, "room {room}: {parts:?}");
                    if room > 1 {
                        assert_eq!(counted(&parts), output.total(), "room {room}: {parts:?}");
                    }
                    assert_eq!(parts.is_empty(), room == 0 || output.total() == 0);
                }
            }
            let all = text(&output.ends(output.total()));
            assert_eq!(
                all,
                text(&output.diagnostics(output.total())),
                "all of it fits"
            );
        }
    }

    #[test]
    fn a_success_shows_a_quarter_from_the_beginning_and_the_end() {
        let output = output(&[&numbered(100)]);
        assert_eq!(
            text(&output.ends(9)),
            [
                "line 1", "line 2", "<92>", "line 95", "line 96", "line 97", "line 98", "line 99",
                "line 100"
            ]
        );
        // A marker for one line would take the room of the line.
        let output = self::output(&["a\nb\nc\nd\n"]);
        assert_eq!(text(&output.ends(4)), ["a", "b", "c", "d"]);
    }

    #[test]
    fn a_failure_shows_its_causes_in_order_and_some_of_the_end() {
        let mut log = numbered(50);
        log.push_str("src/a.c:3:1: error: first\n\n");
        log.push_str(&numbered(50));
        log.push_str("src/b.c:4:1: error: second\n\n");
        log.push_str(&numbered(50));
        let shown = text(&output(&[&log]).diagnostics(8));
        assert_eq!(
            shown,
            [
                "<50>",
                "src/a.c:3:1: error: first",
                "<50>",
                "src/b.c:4:1: error: second",
                "<47>",
                "line 48",
                "line 49",
                "line 50"
            ]
        );
        // Without any known pattern the end is what there is.
        let shown = text(&output(&[&numbered(50)]).diagnostics(3));
        assert_eq!(shown, ["<48>", "line 49", "line 50"]);
    }

    #[test]
    fn a_repeated_headline_does_not_hide_what_is_new_below_it() {
        let mut log = numbered(50);
        for reason in ["disk full", "disk full", "no such table"] {
            writeln!(log, "error: step failed\n  {reason}\n").unwrap();
        }
        let shown = text(&output(&[&log]).diagnostics(8));
        assert_eq!(
            shown[shown.len() - 5..],
            [
                "error: step failed",
                "  disk full",
                "<2>",
                "error: step failed",
                "  no such table"
            ]
        );
    }

    #[test]
    fn a_line_is_noise_only_in_the_form_a_known_tool_prints_it() {
        let mut log = numbered(60);
        log.push_str("Checking foreign keys: 3 orphans in orders\nrolled back\n");
        let output = output(&[&log]);
        let shown = text(&output.diagnostics(10));
        assert!(shown.contains(&"Checking foreign keys: 3 orphans in orders".to_string()));
        assert_eq!(output.useful().total(), 62);
    }

    #[test]
    fn selecting_lines_does_not_depend_on_how_long_they_are() {
        // Making the text of every candidate for every trial would take minutes.
        let long = "x".repeat(20_000);
        let mut stream = Stream::new(16 * 1024 * 1024);
        for i in 0..150 {
            stream.push(format!("src/a.c:{i}:1: error: {long}\n{long}\n").as_bytes());
        }
        let shown = Output::of(&[&stream]).diagnostics(200);
        assert_eq!(shown.len(), 200);
        assert_eq!(counted(&shown), 300);
    }

    #[test]
    fn a_stream_of_control_sequences_is_blank() {
        let blank = |text: &str| {
            let mut stream = Stream::new(1024);
            stream.push(text.as_bytes());
            is_blank(&stream)
        };
        let nothing = [
            "",
            " \n\n",
            "\u{1b}[0m\n",
            "50%\r\u{1b}[K\n",
            &"\n".repeat(2000),
        ];
        assert!(nothing.iter().all(|text| blank(text)));
        assert!(!blank("\u{1b}[1mdone\u{1b}[0m\n"));
    }

    #[test]
    fn errors_come_before_failures_and_warnings() {
        let mut log = String::from("warning: unused\n --> src/a.rs:1:1\n\n");
        log.push_str(&numbered(20));
        log.push_str("error: test failed, to rerun pass `--lib`\n");
        assert_eq!(
            output(&[&log]).headline().unwrap(),
            "error: test failed, to rerun pass `--lib`"
        );
        log.push_str("thread 'x' panicked at src/a.rs:9:9:\nboom\n");
        let output = output(&[&log]);
        assert_eq!(
            output.headline().unwrap(),
            "thread 'x' panicked at src/a.rs:9:9:"
        );
        // No warning takes the room of a failure.
        let shown = text(&output.diagnostics(6));
        assert!(
            !shown.iter().any(|line| line.contains("unused")),
            "{shown:?}"
        );
        assert!(shown.contains(&"boom".to_string()));
    }

    #[test]
    fn headlines_of_common_tools_are_recognized() {
        let errors = [
            "error: expected `;`",
            "error[E0425]: cannot find value `x` in this scope",
            "e: file:///work/Foo.kt:12:3 Unresolved reference",
            "src/main.c:10:5: error: expected expression",
            "src/app.py:3: undefined name 'x'",
            "C:/work/app/Main.kt:7:1: broken",
            "src/app.ts(3,7): error TS2322: Type mismatch",
            "* What went wrong:",
            "thread 'main' panicked at src/main.rs:2:5:",
            "Diff in /work/src/lib.rs:12:",
            "FAIL: test_add (tests.test_math.TestMath.test_add)",
            "--- FAIL: TestAdd (0.00s)",
            "In release.sh line 3:",
            "AssertionError: 3 != 4",
            "Caused by: java.lang.IllegalStateException: closed",
            "fatal: not a git repository",
        ];
        for line in errors {
            let rank = classify(line).map(|(rank, _)| rank);
            assert_eq!(rank, Some(Rank::Error), "{line}");
        }
        for line in [
            "test parse::rejects_empty ... FAILED",
            "> Task :app:compileDebugKotlin FAILED",
            "error: could not compile `demo` (lib) due to 1 previous error",
            "not ok 3 - parses",
        ] {
            let rank = classify(line).map(|(rank, _)| rank);
            assert_eq!(rank, Some(Rank::Failure), "{line}");
        }
        for line in [
            "warning: unused import",
            "w: deprecated",
            "a.sh:1:2: note: quote this",
        ] {
            let rank = classify(line).map(|(rank, _)| rank);
            assert_eq!(rank, Some(Rank::Warning), "{line}");
        }
        for line in [
            "",
            "running 3 tests",
            "0 errors, 0 warnings",
            "listening on 127.0.0.1:8080",
            "12:30:01: started",
            "test errors::are_reported ... ok",
            "warning: build failed, waiting for other jobs to finish...",
        ] {
            assert!(classify(line).is_none(), "{line}");
        }
    }

    #[test]
    fn progress_is_noise_only_where_a_tool_prints_it_as_such() {
        for line in [
            "   Compiling demo v0.1.0",
            "    Finished `dev` profile in 0.4s",
            "    Blocking waiting for file lock on package cache",
            " Downloading crates ...",
            "test a::b ... ok",
            "> Task :app:preBuild UP-TO-DATE",
            "* Try:",
            "> Run with --stacktrace option to get the stack trace.",
        ] {
            assert!(is_noise(line), "{line}");
        }
        for line in [
            "  Compiling the list took too long",
            "    Running late",
            "Running migration 0041_add_index",
            "Updating index: 3 rows skipped, checksum mismatch",
            "test a::b ... FAILED",
            "> Task :app:compileKotlin FAILED",
            "* What went wrong:",
        ] {
            assert!(!is_noise(line), "{line}");
        }
    }

    #[test]
    fn a_line_is_shown_as_a_terminal_shows_it() {
        assert_eq!(plain("\u{1b}[1m\u{1b}[31merror\u{1b}[0m: x  "), "error: x");
        assert_eq!(plain("10%\r50%\rdone\r"), "done");
        assert_eq!(plain("\t  indented\u{7}"), "\t  indented");
        let long = "x".repeat(MAX_LINE + 10);
        let Part::Line(line) = &output(&[&long]).ends(1)[0] else {
            panic!("one line")
        };
        assert_eq!(line.chars().count(), MAX_LINE);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn output_that_was_not_kept_is_counted() {
        let mut stream = Stream::new(64);
        stream.push(numbered(1000).as_bytes());
        let output = Output::of(&[&stream]);
        assert_eq!(output.total(), 1000);
        let shown = output.ends(20);
        assert_eq!(counted(&shown), 1000);
        let shown = text(&shown);
        assert_eq!(shown[0], "line 1");
        assert_eq!(shown.last().unwrap(), "line 1000");
        assert!(shown.iter().any(|line| line.starts_with('<')), "{shown:?}");
    }
}
