//! `kb check [files] [--base REV]`: run the checks the configuration provides for changed
//! files. Three kinds, all optional:
//!
//! 1. `command` tools of the registry whose `paths` match a changed file (argv only, no
//!    shell, from the KB checkout that supplies the engine);
//! 2. knowledge validation when changed files include knowledge of this profile (code and
//!    documentation changes travel together);
//! 3. with `--base`, the static probes that knowledge records declare (`kb verify`), which
//!    never execute record text.
//!
//! Any failure is `CHECKS_FAILED` (46) with the result printed; `--plan` runs nothing.
//! The result of every check comes first, then the output of each failed one: the lines
//! that locate the problem and the end, as `kb run` shows them.

use std::path::Path;

use serde_json::json;

use super::Ctx;
use super::agent;
use super::args::{CheckArgs, CodeProviderArgs, VerifyArgs};
use super::cmd_code::shell_word;
use super::cmd_run::{name_log, output_items, recording_notes};
use crate::answer::{Answer, Item, MAX_LINES, Source};
use crate::error::{ErrorCode, KbError, Result};
use crate::git::Git;
use crate::impact::ChangeStatus;
use crate::model::ProfileLocation;
use crate::output::CommandOutput;
use crate::process::End;
use crate::source::WorkingTreeSource;
use crate::tools::evidence::Output;
use crate::tools::{self, command};
use crate::util::PathExt;

/// Lines every failed check may show, even where that exceeds `--lines`.
const LEAST: usize = 6;

/// What a failed check printed, or the findings of the knowledge validation.
enum Evidence {
    Printed(Box<Item>, Output),
    Findings(Vec<Item>),
}

impl Evidence {
    fn total(&self) -> usize {
        match self {
            Evidence::Printed(_, output) => output.total(),
            Evidence::Findings(items) => items.len(),
        }
    }

    fn items(self, room: usize) -> Vec<Item> {
        match self {
            Evidence::Printed(item, output) => output_items(output.diagnostics(room), &item),
            Evidence::Findings(items) => items.into_iter().take(room).collect(),
        }
    }
}

pub fn run(ctx: &Ctx, args: &CheckArgs) -> Result<CommandOutput> {
    let ws = agent::workspace(ctx)?;
    let loc = ctx.location()?;
    let cwd = ctx
        .env
        .cwd
        .canonical()
        .unwrap_or_else(|_| ctx.env.cwd.clone());
    // Nothing to run a check on, but knowledge may still refer to a deleted record.
    let mut deleted = Vec::new();
    let (files, subject) = if args.files.is_empty() {
        let base = args.base.as_deref().unwrap_or("HEAD");
        let diff = crate::impact::host_diff(
            &ws.roots.code,
            base,
            None,
            true,
            ws.roots.kb_mount.as_deref(),
        )?;
        let (gone, changed): (Vec<_>, Vec<_>) = diff
            .files
            .into_iter()
            .partition(|f| f.status == ChangeStatus::Deleted);
        deleted.extend(gone.into_iter().map(|f| f.path));
        let files: Vec<String> = changed.into_iter().map(|f| f.path).collect();
        (files, format!("changes since {base}"))
    } else {
        let mut named = Vec::new();
        for f in &args.files {
            let below_cwd =
                super::cmd_context::host_relative(f, &cwd, Some(ws.roots.code.as_path()))?;
            named.push((below_cwd, f.as_str()));
        }
        let files;
        (files, deleted) = existing(&ws.roots.code, named)?;
        (files, format!("{} file(s)", args.files.len()))
    };
    let mut answer = Answer::new("check", subject);
    if !args.files.is_empty() && !deleted.is_empty() {
        answer.note(format!(
            "skipped, deleted from the work tree: {}",
            deleted.join(", ")
        ));
    }
    answer.source(Source {
        id: "registry".into(),
        adapter: "tools".into(),
        version: None,
        state: ws.registry.origin(),
    });

    // Knowledge of this profile among the changes: in the code root when the KB is the code
    // root or mounted in it, plus uncommitted changes of a separate KB checkout.
    let content = content_prefixes(&ctx.env.kb_root, &loc);
    let is_content = |p: &str| {
        content.iter().any(|prefix| {
            p.strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };
    let in_profile = |p: &str| -> bool {
        match &ws.roots.kb_mount {
            Some(m) => p.strip_prefix(&format!("{m}/")).is_some_and(is_content),
            None => ws.roots.code == ws.roots.kb && is_content(p),
        }
    };
    let mut knowledge_changed = files.iter().chain(&deleted).any(|f| in_profile(f));
    if !knowledge_changed
        && ws.roots.code != ws.roots.kb
        && args.files.is_empty()
        && let Ok(kb_diff) = crate::impact::host_diff(&ws.roots.kb, "HEAD", None, true, None)
    {
        knowledge_changed = kb_diff.files.iter().any(|f| is_content(&f.path));
    }

    let checks = ws
        .registry
        .config
        .checks_for(ws.roots.repo.as_deref(), &files);
    if checks.is_empty() {
        answer.note(format!(
            "no command check in {} matches the {} changed file(s)",
            ws.registry.origin(),
            files.len()
        ));
    }
    let mut failed = Vec::new();
    let mut evidence = Vec::new();
    let mut unsaved = false;
    for (tool, matched) in &checks {
        let label = tool.description.clone().unwrap_or_else(|| {
            let mut argv = vec![tool.program.clone().unwrap_or_default()];
            argv.extend(command::argv(
                tool,
                &ws.roots,
                &[command::FILES.to_string()],
            ));
            argv.join(" ")
        });
        let coverage = command::coverage(tool, matched);
        if args.plan {
            answer.items.push(
                Item::new("check", "registry")
                    .name(tool.id.clone())
                    .detail(format!("would run for {coverage}: {label}")),
            );
            continue;
        }
        let probe = tools::probe(tool, &ws.roots, false);
        if !probe.available {
            failed.push(tool.id.clone());
            answer.items.push(
                Item::new("check", "registry")
                    .name(tool.id.clone())
                    .detail(format!("not run: {}", probe.reason.unwrap_or_default())),
            );
            continue;
        }
        ctx.env.progress(format!("check: {} ({coverage})", tool.id));
        let status = match command::run(tool, &probe, &ws.roots, matched, &ctx.env.cache_dir) {
            Ok(run) => {
                for note in recording_notes(&run) {
                    answer.note(format!("{}: {note}", tool.id));
                }
                let status = match run.end {
                    End::Exited(0) => "passed".to_string(),
                    End::Exited(code) => format!("failed (exit {code})"),
                    end => format!("error: {}", end.describe(tool.timeout())),
                };
                if run.end != End::Exited(0) {
                    failed.push(tool.id.clone());
                    name_log(&mut answer, &tool.id, &run);
                    unsaved |= run.log.problem().is_some();
                    evidence.push(Evidence::Printed(
                        Box::new(Item::new("output", "registry").name(tool.id.clone())),
                        Output::of(&[&run.stdout, &run.stderr]),
                    ));
                }
                status
            }
            Err(e) => {
                failed.push(tool.id.clone());
                format!("error: {}", e.message)
            }
        };
        answer.items.push(
            Item::new("check", "registry")
                .name(tool.id.clone())
                .detail(format!("{status} · {label}")),
        );
    }

    if knowledge_changed && args.plan {
        answer.source(knowledge_source());
        answer.items.push(
            Item::new("check", "knowledge")
                .name("knowledge")
                .detail(format!("would validate {}", loc.dir)),
        );
    } else if knowledge_changed {
        let corpus = crate::corpus::load_corpus(&WorkingTreeSource::new(&ctx.env.kb_root), &loc)?;
        let report = crate::validate::validate_corpus(&corpus);
        // A KB without records has nothing to report on.
        if report.records + report.errors + report.warnings > 0 {
            answer.source(knowledge_source());
            answer.items.push(
                Item::new("check", "knowledge")
                    .name("knowledge")
                    .detail(format!(
                        "{} · {} records, {} error(s), {} warning(s)",
                        if report.errors > 0 {
                            "failed"
                        } else {
                            "passed"
                        },
                        report.records,
                        report.errors,
                        report.warnings
                    )),
            );
        }
        let findings: Vec<Item> = report
            .diagnostics
            .iter()
            .filter(|d| d.severity != crate::diag::Severity::Info)
            .map(|d| {
                let item = Item::new("output", "knowledge")
                    .name(d.code.clone())
                    .detail(d.message.clone());
                match &d.path {
                    Some(p) => item.at(p.clone(), None),
                    None => item,
                }
            })
            .collect();
        if report.errors > 0 {
            failed.push("knowledge".into());
        }
        if !findings.is_empty() {
            evidence.push(Evidence::Findings(findings));
        }
    }

    if let Some(base) = &args.base {
        if ws.host.is_some() {
            probes(ctx, base, args.plan, &mut answer, &mut failed);
        } else {
            answer.note("declared probes need a host repository; skipped (pass --host)");
        }
    } else if failed.is_empty() {
        answer.next("kb check --base <target> (adds the probes knowledge declares)");
    }
    if unsaved && agent::lines(args.lines) < MAX_LINES {
        // Running the checks again is the last resort: normally the log has all of it.
        answer.next(rerun(args));
    }
    if files.is_empty() && !knowledge_changed {
        answer.note("no changed files");
    }
    let lines = show_evidence(evidence, args.lines, &mut answer);
    let failure = (!failed.is_empty()).then(|| {
        KbError::new(
            ErrorCode::ChecksFailed,
            format!("{} check(s) failed: {}", failed.len(), failed.join(", ")),
        )
        .with_details(json!({ "failed": failed }))
    });
    Ok(agent::output(answer, lines, failure))
}

/// The same check with more lines. Without its files or base it would check something else
/// and could succeed.
fn rerun(args: &CheckArgs) -> String {
    let base = args.base.iter().flat_map(|base| ["--base", base]);
    let words = base.chain(args.files.iter().map(String::as_str));
    let words: String = words.map(|word| format!(" {}", shell_word(word))).collect();
    format!("kb check --lines {MAX_LINES}{words}")
}

/// Split `files`, each with the name as it was given, into those of the work tree (with the
/// `repo:path` names of other repositories, which only their globs can judge) and those
/// deleted since `HEAD`. Below the root a name is relative to the current directory, or else
/// one from the root, as kb prints it. A name that is neither is a mistake: checking nothing
/// for it would read as a success.
fn existing(root: &Path, files: Vec<(String, &str)>) -> Result<(Vec<String>, Vec<String>)> {
    let git = Git::new(root);
    let (mut present, mut deleted, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    'files: for (file, given) in files {
        if crate::glob::split_repo(&file).0.is_some() {
            present.push(file);
            continue;
        }
        let from_root = super::cmd_read::in_checkout(root, given);
        let leaves = from_root.starts_with('/') || from_root.split('/').any(|part| part == "..");
        for name in [Some(&file), (!leaves).then_some(&from_root)]
            .into_iter()
            .flatten()
        {
            let path = name.trim_end_matches('/');
            if root.join(path).symlink_metadata().is_ok() {
                present.push(name.clone());
                continue 'files;
            }
            if git
                .output(&["cat-file", "-e", &format!("HEAD:{path}")])?
                .ok()
            {
                deleted.push(name.clone());
                continue 'files;
            }
        }
        missing.push(file);
    }
    for list in [&mut present, &mut deleted, &mut missing] {
        list.sort();
        list.dedup();
    }
    if missing.is_empty() {
        return Ok((present, deleted));
    }
    Err(agent::not_found(format!(
        "neither in the work tree nor at HEAD: {}",
        missing.join(", ")
    ))
    .with_details(json!({ "missing": missing }))
    .with_hint(
        "name files relative to the current directory or to the root of the checkout; without FILE kb checks the changed ones",
    ))
}

/// The parts of the profile that validation reads: not `tools.toml`, which every command
/// checks when it loads it.
fn content_prefixes(kb_root: &Path, loc: &ProfileLocation) -> Vec<String> {
    match crate::corpus::load_config(&WorkingTreeSource::new(kb_root), loc) {
        Ok(config) => loc.content_prefixes(&config),
        // Validation has to report the broken configuration.
        Err(_) => vec![loc.dir.clone()],
    }
}

fn knowledge_source() -> Source {
    Source {
        id: "knowledge".into(),
        adapter: "knowledge".into(),
        version: None,
        state: "working tree".into(),
    }
}

/// Append the output of the failed checks, which share the lines that are left. Returns the
/// line limit of the answer: `requested`, or more when the shares would otherwise be too
/// small to be of use.
fn show_evidence(
    evidence: Vec<Evidence>,
    requested: Option<u64>,
    answer: &mut Answer,
) -> Option<u64> {
    let totals: Vec<usize> = evidence.iter().map(Evidence::total).collect();
    let status = answer.items.len();
    answer.total = status + totals.iter().sum::<usize>();
    let room = agent::room(answer, requested).saturating_sub(status);
    for (part, share) in evidence.into_iter().zip(shares(&totals, room)) {
        answer.items.extend(part.items(share));
    }
    let excess = answer
        .items
        .len()
        .saturating_sub(agent::room(answer, requested));
    if excess == 0 {
        return requested;
    }
    Some((agent::lines(requested) + excess).min(MAX_LINES) as u64)
}

/// Divide `room` lines evenly among parts that need `totals` lines; what a short part leaves
/// goes to the others, and none gets less than [`LEAST`].
fn shares(totals: &[usize], room: usize) -> Vec<usize> {
    let mut shares: Vec<usize> = totals.iter().map(|total| LEAST.min(*total)).collect();
    let mut left = room.saturating_sub(shares.iter().sum());
    while left > 0 && shares != totals {
        for (share, total) in shares.iter_mut().zip(totals) {
            if left > 0 && *share < *total {
                *share += 1;
                left -= 1;
            }
        }
    }
    shares
}

/// Whether the KB checkout declares any knowledge; also true when that cannot be read.
fn has_records(ctx: &Ctx) -> bool {
    let source = WorkingTreeSource::new(&ctx.env.kb_root);
    let corpus = ctx
        .location()
        .and_then(|loc| crate::corpus::load_corpus(&source, &loc));
    corpus.map_or(true, |corpus| !corpus.entries.is_empty())
}

/// Declared static probes over `base`..work tree, through `kb verify`.
fn probes(ctx: &Ctx, base: &str, plan: bool, answer: &mut Answer, failed: &mut Vec<String>) {
    if plan {
        answer.items.push(
            Item::new("check", "knowledge")
                .name("probes")
                .detail(format!("would evaluate declared probes against {base}")),
        );
        return;
    }
    let verify = VerifyArgs {
        diff: base.to_string(),
        head: None,
        staged: false,
        index_file: None,
        repo: None,
        ids: Vec::new(),
        commit_message: None,
        branch: None,
        only: Vec::new(),
        applicable: Vec::new(),
        change_types: Vec::new(),
        host_versions: Vec::new(),
        strict: false,
        code: CodeProviderArgs {
            provider: None,
            provider_args: Vec::new(),
            provider_files: Vec::new(),
            provider_timeout: 30,
        },
    };
    match super::cmd_verify::run(ctx, &verify) {
        Ok(out) => {
            let counts = &out.result["verification"]["counts"];
            let n = |k: &str| counts[k].as_u64().unwrap_or(0);
            let evaluated = n("passed") + n("failed") + n("unverifiable") + n("skipped");
            if out.failure.is_none() && evaluated == 0 && !has_records(ctx) {
                return;
            }
            let state = match &out.failure {
                Some(f) => {
                    failed.push("probes".into());
                    format!("failed ({})", f.code.as_str())
                }
                None => "passed".into(),
            };
            answer.items.push(
                Item::new("check", "knowledge")
                    .name("probes")
                    .detail(format!(
                        "{state} · {} passed, {} failed, {} unverifiable, {} skipped",
                        n("passed"),
                        n("failed"),
                        n("unverifiable"),
                        n("skipped")
                    )),
            );
        }
        Err(e) if e.code == ErrorCode::ProjectNotInitialized => {
            answer.note("probes skipped: the project knowledge is not initialized");
        }
        Err(e) => {
            failed.push("probes".into());
            answer.items.push(
                Item::new("check", "knowledge")
                    .name("probes")
                    .detail(format!("error: {}", e.message)),
            );
        }
    }
}
