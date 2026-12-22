//! `kb tools`: the tool registry, which tools are available on this machine, and which tool
//! answers each request. Routes first (what an agent needs), then the tools. `--brief`
//! names every project capability in one word list instead of a line each.
//!
//! Nothing here asks a tool about its index: whether one exists is read from its file, and
//! `kb doctor` checks its state.

use std::collections::BTreeMap;
use std::path::Path;

use super::Ctx;
use super::agent;
use super::args::ToolsArgs;
use crate::answer::{Answer, Item, MAX_COLUMNS, Source, clip};
use crate::corpus;
use crate::error::Result;
use crate::model::tools::{AdapterKind, Capability, ToolSpec};
use crate::output::CommandOutput;
use crate::source::WorkingTreeSource;
use crate::tools::{self, Probe, codegraph};

/// Width of the capability list of `--brief`.
const LIST_COLUMNS: usize = 110;

pub fn run(ctx: &Ctx, args: &ToolsArgs) -> Result<CommandOutput> {
    let ws = agent::workspace(ctx)?;
    let config = &ws.registry.config;
    let mut answer = Answer::new("tools", "");
    answer.source(Source {
        id: "registry".into(),
        adapter: "tools".into(),
        version: None,
        state: ws.registry.origin(),
    });
    let probes = tools::probe_all(&config.tools, &ws.roots);
    let probes: BTreeMap<&str, &Probe> = probes.iter().map(|p| (p.id.as_str(), p)).collect();
    // An available codegraph tool that will hand over: this code root has no index.
    let no_index = |t: &ToolSpec| {
        t.adapter == AdapterKind::Codegraph
            && probes[t.id.as_str()].available
            && !codegraph::index_present(t, &ws.roots)
    };
    let custom = config.custom_capabilities();
    let mut brief = Brief::default();
    for name in Capability::ROUTED
        .iter()
        .map(|c| c.as_str())
        .chain(custom.iter().copied())
    {
        let route = config.route_named(name);
        let order: Vec<&str> = route.iter().map(|t| t.id.as_str()).collect();
        let mut order = if order.is_empty() {
            "empty".to_string()
        } else {
            order.join(" → ")
        };
        for t in route.iter().filter(|t| no_index(t)) {
            order.push_str(&format!("; {}: no index", t.id));
        }
        let answering = route
            .iter()
            .find(|t| probes[t.id.as_str()].available && !no_index(t));
        let answers = match answering {
            Some(t) => format!("{} (route: {order})", t.id),
            None => {
                answer.note(format!("nothing available answers `{name}`"));
                format!("unavailable (route: {order})")
            }
        };
        let detail = if custom.contains(name) {
            let description = route.iter().find_map(|t| t.description.as_deref());
            if answering.is_some() {
                brief.capability(name, description);
            } else if config
                .tool(name)
                .is_none_or(|t| probes[t.id.as_str()].available)
            {
                // Otherwise the line of the missing tool names it, with the reason.
                brief.line(name, &answers);
            }
            let description = description.map(|d| format!(" · {d}")).unwrap_or_default();
            format!("{answers} · call: kb run {name} [args]{description}")
        } else {
            brief.line(name, &answers);
            answers
        };
        answer
            .items
            .push(Item::new("route", "registry").name(name).detail(detail));
    }
    let gaps = answer.notes.len();
    let records = if no_records(ctx).unwrap_or(false) {
        "; 0 records"
    } else {
        ""
    };
    let checks = config
        .tools
        .iter()
        .filter(|t| t.adapter == AdapterKind::Command)
        .count();
    for (name, detail) in [
        (
            "doc",
            format!(
                "knowledge (built in: feature records and the records scoped to the path{records})"
            ),
        ),
        (
            "check",
            format!(
                "{checks} command tool(s) by path, plus knowledge validation and declared probes"
            ),
        ),
    ] {
        brief.line(name, &detail);
        answer
            .items
            .push(Item::new("route", "registry").name(name).detail(detail));
    }
    for tool in &config.tools {
        let p = probes[tool.id.as_str()];
        let caps: Vec<&str> = if tool.adapter == AdapterKind::Exec {
            tool.capabilities.iter().map(String::as_str).collect()
        } else {
            tool.adapter
                .capabilities()
                .iter()
                .map(|c| c.as_str())
                .collect()
        };
        let mut detail = match &p.version {
            Some(v) => format!("{v} · "),
            None => String::new(),
        };
        detail.push_str(&format!(
            "adapter {} [{}]",
            tool.adapter.as_str(),
            caps.join(",")
        ));
        if tool.adapter == AdapterKind::Command {
            detail.push_str(&format!(" paths={}", tool.paths.join(",")));
        }
        if !p.available {
            let reason = format!("unavailable: {}", p.reason.as_deref().unwrap_or_default());
            detail.push_str(&format!(" · {reason}"));
            brief.line(&tool.id, &reason);
        } else if no_index(tool) {
            detail.push_str(" · no index · available");
            let program = Path::new(p.program.as_deref().unwrap_or_default());
            let create = codegraph::maintenance(&ws.registry, program, &ws.roots, "init");
            answer.note(format!("{}: create the index with `{create}`", tool.id));
        } else if tool.adapter == AdapterKind::Codegraph {
            detail.push_str(" · index present · available");
        } else {
            detail.push_str(" · available");
        }
        answer.items.push(
            Item::new("tool", "registry")
                .name(tool.id.clone())
                .detail(detail),
        );
    }
    answer.note(format!("code root: {}", ws.roots.code.display()));
    let meta = serde_json::to_value(&probes)?;
    let mut out = if args.brief {
        answer.total = answer.items.len();
        CommandOutput::new(answer.to_json(), brief.render(&answer.notes[gaps..]))
    } else {
        agent::output(answer, args.lines, None)
    };
    out.meta.insert("probes".into(), meta);
    Ok(out)
}

/// The text of `kb tools --brief`.
#[derive(Default)]
struct Brief {
    lines: Vec<String>,
    capabilities: Vec<String>,
}

impl Brief {
    fn line(&mut self, name: &str, text: &str) {
        self.lines
            .push(clip(&format!("{name}  {text}"), MAX_COLUMNS));
    }

    /// An available capability joins the word list. Its description gets a line only when
    /// it states a condition for the call: a registered target, a device lease.
    fn capability(&mut self, name: &str, description: Option<&str>) {
        self.capabilities.push(name.to_string());
        if let Some(text) = description.filter(|d| states_condition(d)) {
            self.line(name, text);
        }
    }

    fn render(mut self, notes: &[String]) -> String {
        for note in notes {
            self.lines.push(clip(&format!("note: {note}"), MAX_COLUMNS));
        }
        if !self.capabilities.is_empty() {
            self.lines.push("kb run <capability> -- <args>".into());
            self.lines.extend(wrap(&self.capabilities, LIST_COLUMNS));
        }
        self.lines.push(
            "For descriptions use kb tools --lines 200. Preview checks with kb check --plan."
                .into(),
        );
        self.lines.join("\n") + "\n"
    }
}

fn states_condition(description: &str) -> bool {
    description
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .any(|word| {
            ["registered", "lease", "simlock"]
                .iter()
                .any(|w| word.starts_with(w))
        })
}

/// `words` two spaces apart on lines of at most `width` characters. Capability names are
/// ASCII.
fn wrap(words: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in words {
        match lines.last_mut() {
            Some(line) if line.len() + 2 + word.len() <= width => {
                line.push_str("  ");
                line.push_str(word);
            }
            _ => lines.push(word.clone()),
        }
    }
    lines
}

/// Does the working tree of the KB hold no knowledge record at all? Looks for file names
/// only and stops at the first one.
fn no_records(ctx: &Ctx) -> Result<bool> {
    let loc = ctx.location()?;
    let root = &ctx.env.kb_root;
    let config = corpus::load_config(&WorkingTreeSource::new(root), &loc)?;
    let mut dirs: Vec<_> = loc
        .knowledge_roots(&config)
        .iter()
        .map(|dir| root.join(dir))
        .collect();
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                dirs.push(entry.path());
            } else if corpus::is_record_path(&entry.file_name().to_string_lossy()) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_lists_wrap_between_names() {
        let words: Vec<String> = ["alpha", "beta-two", "gamma"].map(String::from).into();
        assert_eq!(wrap(&words, 15), ["alpha  beta-two", "gamma"]);
        assert_eq!(wrap(&words, 14), ["alpha", "beta-two", "gamma"]);
        assert_eq!(wrap(&words, 3), ["alpha", "beta-two", "gamma"]);
        assert!(wrap(&[], 10).is_empty());
    }

    #[test]
    fn only_conditions_of_a_call_are_spelled_out() {
        for text in [
            "Run on a registered device",
            "needs a lease",
            "Leases a target",
            "uses SimLock",
        ] {
            assert!(states_condition(text), "{text}");
        }
        for text in ["Build the release archive", "Please pass a path", ""] {
            assert!(!states_condition(text), "{text}");
        }
    }
}
