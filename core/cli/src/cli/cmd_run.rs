//! `kb run <capability> [args...]`: a request the project defines itself. Any command-line
//! tool connected as an `exec` entry of `tools.toml` declares the capabilities it answers;
//! kb routes the request like a built-in one (route order, availability, fallback) and
//! returns the same bounded answer. Skills never change when a capability is added: agents
//! discover them with `kb tools`.
//!
//! What the command printed is evidence, and running it again may take minutes: a failure
//! (`COMMAND_FAILED`) shows the lines that locate it and the end of the output, and the full
//! output stays in a log file, named whenever lines are left out.

use serde_json::{Value, json};

use super::Ctx;
use super::agent;
use super::args::RunArgs;
use crate::answer::{Answer, Item, MAX_COLUMNS, MAX_LINES, OMITTED};
use crate::error::{ErrorCode, KbError, Result};
use crate::model::tools::{Capability, OutputFormat, RESERVED_CAPABILITIES};
use crate::output::{CommandOutput, Format};
use crate::process::{End, Recorded};
use crate::tools::evidence::{MAX_LINE, Output, Part, is_blank};
use crate::tools::exec::{ExecRequest, Execution, item_kind};
use crate::tools::{self, Answered};

pub fn run(ctx: &Ctx, args: &RunArgs) -> Result<CommandOutput> {
    let cap = args.capability.as_str();
    if Capability::routed(cap).is_some() || RESERVED_CAPABILITIES.contains(&cap) {
        return Err(KbError::invalid_input(format!(
            "`{cap}` is a kb command; run `kb {cap} ...` instead of `kb run {cap}`"
        )));
    }
    let ws = agent::workspace(ctx)?;
    let declared = ws.registry.config.custom_capabilities();
    if !declared.contains(cap) {
        let known: Vec<&str> = declared.into_iter().collect();
        return Err(KbError::invalid_input(format!(
            "no tool in {} declares the capability `{cap}`",
            ws.registry.origin()
        ))
        .with_details(json!({ "capability": cap, "declared": known }))
        .with_hint(if known.is_empty() {
            "add an exec tool with `capabilities = [\"<name>\"]` to tools.toml (docs/agent-cli.md)"
                .to_string()
        } else {
            format!(
                "declared capabilities: {}; `kb tools` lists them",
                known.join(", ")
            )
        }));
    }
    let lines = args
        .answer
        .lines
        .or(args.detail.then_some(MAX_LINES as u64));
    let request = ExecRequest {
        capability: cap.to_string(),
        subject: args.args.join(" "),
        args: args.args.clone(),
        depth: 2,
        limit: agent::lines(lines),
        ..ExecRequest::default()
    };
    let Answered {
        mut execution,
        notes,
    } = tools::answer_exec(
        &ws.registry,
        &ws.roots,
        &request,
        args.answer.tool.as_deref(),
        &ctx.env.cache_dir,
    )?;
    let subject = std::iter::once(cap.to_string())
        .chain(args.args.iter().cloned())
        .collect::<Vec<_>>()
        .join(" ");
    let mut answer = Answer::new("run", subject);
    answer.bare = args.detail;
    answer.source(execution.outcome.source.clone());
    for n in notes.iter().chain(&execution.outcome.notes) {
        answer.note(n.clone());
    }
    for n in recording_notes(&execution.recorded) {
        answer.note(n);
    }
    let failure = match execution.accepted {
        Some(code) => {
            answer.items = std::mem::take(&mut execution.outcome.items);
            // Text answers cut a line at their width, the other views much later.
            let whole = args.detail || ctx.format == Format::Json;
            let width = if whole { MAX_LINE } else { MAX_COLUMNS };
            show_success(cap, code, &execution, (lines, width), &mut answer);
            None
        }
        None => {
            show_failure(&execution, lines, &mut answer);
            Some(failure(cap, &execution))
        }
    };
    let mut out = agent::output(answer, lines, failure);
    if args.detail && ctx.format != Format::Json {
        out.text = plain(&out, &format!("{cap} {}", execution.verdict()));
    }
    Ok(out)
}

/// What the reader must know about the recording itself.
pub(super) fn recording_notes(recorded: &Recorded) -> Vec<String> {
    let mut notes = Vec::new();
    notes.extend(recorded.log.problem().map(str::to_string));
    for (name, stream) in [("stdout", &recorded.stdout), ("stderr", &recorded.stderr)] {
        if !stream.is_whole() {
            let part = tools::KEPT_BYTES / 2 / 1024 / 1024;
            notes.push(format!(
                "kb read only the first and last {part} MiB of {name}"
            ));
        }
    }
    if recorded.held {
        notes.push(
            "a process it left running still holds its output; kb stopped reading".to_string(),
        );
    }
    notes
}

/// Name the log of `recorded` in `answer`, if there is one.
pub(super) fn name_log(answer: &mut Answer, tool: &str, recorded: &Recorded) {
    if let Some(path) = recorded.log.path() {
        answer
            .logs
            .push((tool.to_string(), path.display().to_string()));
    }
}

/// `parts` as items of `kind`, the counts of omitted lines between them.
pub(super) fn output_items(parts: Vec<Part>, item: &Item) -> Vec<Item> {
    let item_of = |part| match part {
        Part::Line(line) => item.clone().detail(line).verbatim(),
        Part::Omitted(count) => Item {
            kind: OMITTED.into(),
            confidence: None,
            ..item.clone()
        }
        .detail(match count {
            1 => "… 1 line omitted".to_string(),
            n => format!("… {n} lines omitted"),
        }),
    };
    parts.into_iter().map(item_of).collect()
}

fn show_failure(execution: &Execution, lines: Option<u64>, answer: &mut Answer) {
    let recorded = &execution.recorded;
    name_log(answer, &execution.tool.id, recorded);
    let output = Output::of(&[&recorded.stdout, &recorded.stderr]);
    answer.items = output_items(
        output.diagnostics(agent::room(answer, lines)),
        &Item::new("output", &execution.tool.id),
    );
    answer.total = output.total();
}

fn failure(cap: &str, execution: &Execution) -> KbError {
    let recorded = &execution.recorded;
    let mut details = json!({ "capability": cap, "tool": execution.tool.id });
    let mut hint = "the log holds the full output: search it for the cause before running the \
                    command again";
    match recorded.end {
        End::Exited(code) => details["exit_code"] = json!(code),
        End::Signaled(signal) | End::Interrupted(signal) => details["signal"] = json!(signal),
        End::Deadline => {
            details["timeout_seconds"] = json!(execution.tool.timeout());
            hint = "the output ends where the command was stopped; `timeout_seconds` of the \
                    tool in tools.toml sets the deadline";
        }
    }
    if recorded.end != End::Deadline && recorded.log.problem().is_some() {
        hint = "the log does not hold all of the output; `--detail` shows more lines";
    }
    let silent = is_blank(&recorded.stdout) && is_blank(&recorded.stderr);
    if silent && recorded.end != End::Deadline {
        hint = "the command printed nothing; its exit status is all it reports";
    }
    KbError::new(
        ErrorCode::CommandFailed,
        format!(
            "`{}` {}{}",
            execution.tool.id,
            execution.verdict(),
            if silent { " without output" } else { "" }
        ),
    )
    .with_details(details)
    .with_hint(hint)
}

/// A command that succeeded: its items, or the lines of its stdout, and what it said on
/// stderr, where warnings go and where some tools print everything they have to say.
fn show_success(
    cap: &str,
    code: i32,
    execution: &Execution,
    (lines, width): (Option<u64>, usize),
    answer: &mut Answer,
) {
    let recorded = &execution.recorded;
    let tool = &execution.tool;
    let silent = is_blank(&recorded.stdout);
    if silent && is_blank(&recorded.stderr) {
        answer.note(if code == 0 {
            format!("{cap} finished with exit 0 and no output")
        } else {
            "the tool returned nothing".to_string()
        });
        return;
    }
    if silent {
        answer.note(format!(
            "{cap} finished with exit {code}; it printed only on stderr"
        ));
    }
    if tool.output.unwrap_or_default() == OutputFormat::Lines {
        show_lines(cap, execution, (lines, width), answer);
        return;
    }
    // Structured items stay free of text lines.
    if answer.items.is_empty() && !silent {
        answer.note("the tool returned nothing");
    }
    let stderr = Output::of(&[&recorded.stderr]);
    let printed = stderr.total();
    let last = stderr.headline().filter(|_| silent);
    let line = stderr.useful().headline().or(last);
    let unread = execution.unread || printed > usize::from(line.is_some());
    if let Some(line) = line {
        answer.note(format!("{} on stderr: {line}", tool.id));
    }
    if unread || answer.items.len() > agent::room(answer, lines) {
        name_log(answer, &tool.id, recorded);
    }
}

fn show_lines(
    cap: &str,
    execution: &Execution,
    (lines, width): (Option<u64>, usize),
    answer: &mut Answer,
) {
    let recorded = &execution.recorded;
    let tool = &execution.tool;
    let aside = Item::new("stderr", &tool.id);
    let stdout = Output::of(&[&recorded.stdout]);
    let stderr = Output::of(&[&recorded.stderr]);
    let printed = stderr.total();
    let last = stderr.headline();
    let stderr = stderr.useful();
    let total = stdout.total() + stderr.total();
    if total == 0 {
        // Only progress: its last line says how the command ended.
        answer.items = last
            .map(|line| aside.detail(line).verbatim())
            .into_iter()
            .collect();
        if printed > 1 {
            name_log(answer, &tool.id, recorded);
        }
        return;
    }
    let unread = printed > stderr.total();
    let mut item = Item::new(&item_kind(tool, cap), &tool.id);
    item.confidence = tool.confidence.clone();
    // What stands beside the text of a line: its kind and confidence.
    let beside = [Some(&item.kind), item.confidence.as_ref()]
        .into_iter()
        .flatten();
    let beside: usize = beside.map(|text| text.chars().count() + 4).sum();
    let fits = total <= agent::room(answer, lines);
    if unread || !fits || stdout.width().max(stderr.width()) + beside > width {
        name_log(answer, &tool.id, recorded);
    }
    let room = agent::room(answer, lines);
    // Next to stdout, a few lines of stderr are enough.
    let few = if fits || stdout.total() == 0 {
        room
    } else {
        room / 5
    };
    let stderr = output_items(stderr.diagnostics(few), &aside);
    answer.items = output_items(stdout.ends(room - stderr.len()), &item);
    answer.items.extend(stderr);
    answer.total = total;
}

/// The `--detail` view: the lines as the command printed them, then what kb has to say.
fn plain(out: &CommandOutput, verdict: &str) -> String {
    let result = &out.result;
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut text = Vec::new();
    for item in list(&result["items"]) {
        let place = item["path"].as_str().map(|path| match &item["line"] {
            Value::Number(line) => format!("{path}:{line}"),
            _ => path.to_string(),
        });
        let field = |name: &str| item[name].as_str().map(str::to_string);
        let fields = [place, field("name"), field("detail")];
        text.push(fields.into_iter().flatten().collect::<Vec<_>>().join("  "));
    }
    for note in list(&result["notes"]) {
        text.push(format!("note: {}", note.as_str().unwrap_or_default()));
    }
    for log in list(out.meta.get("logs").unwrap_or(&Value::Null)) {
        text.push(format!(
            "full output of {}: {}",
            log["name"].as_str().unwrap_or_default(),
            log["path"].as_str().unwrap_or_default()
        ));
    }
    if result["truncated"] == true {
        text.push(format!(
            "-- {} of {} lines; {verdict}",
            result["shown"], result["total"]
        ));
    }
    text.join("\n")
}
