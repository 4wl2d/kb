//! `command` adapter: run a configured check for the files that trigger it. The argv comes
//! only from the registry of the KB checkout that supplies the engine; it is started
//! without a shell, in the code root, under the tool's deadline.

use std::path::Path;

use super::{Probe, Roots, ToolSpec, run_recorded};
use crate::error::Result;
use crate::process::Recorded;
use crate::runlog::RunLog;

/// The whole argument of `run` that stands for the matched files.
pub const FILES: &str = "{files}";

/// What the check looks at: a tool that is not given the files covers the whole project.
pub fn coverage(tool: &ToolSpec, files: &[String]) -> String {
    if tool.run.iter().any(|a| a == FILES) {
        format!("{} file(s)", files.len())
    } else {
        "the whole project".into()
    }
}

/// Expand `run`: the whole argument `{files}` becomes the matched files; leading `{kb}` /
/// `{host}` become the KB and code roots.
pub fn argv(tool: &ToolSpec, roots: &Roots, files: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for a in &tool.run {
        if a == FILES {
            out.extend(files.iter().cloned());
        } else if let Some(rest) = a.strip_prefix("{kb}") {
            out.push(format!("{}{rest}", roots.kb.display()));
        } else if let Some(rest) = a.strip_prefix("{host}") {
            out.push(format!("{}{rest}", roots.code.display()));
        } else {
            out.push(a.clone());
        }
    }
    out
}

/// Run the check and keep what it printed. An error means that it could not be started.
pub fn run(
    tool: &ToolSpec,
    probe: &Probe,
    roots: &Roots,
    files: &[String],
    cache_dir: &Path,
) -> Result<Recorded> {
    let program = Path::new(probe.program.as_deref().unwrap_or_default());
    let args = argv(tool, roots, files);
    let log = RunLog::new(cache_dir, &tool.id);
    run_recorded(program, &args, roots, tool.timeout(), &tool.env, log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tools::AdapterKind;

    #[test]
    fn argv_expands_placeholders() {
        let tool = ToolSpec {
            id: "lint".into(),
            adapter: AdapterKind::Command,
            program: Some("eslint".into()),
            run: vec![
                "--config".into(),
                "{kb}/lint.json".into(),
                "{files}".into(),
                "x{files}".into(),
            ],
            paths: vec!["**/*.ts".into()],
            ..ToolSpec::default()
        };
        let roots = Roots {
            kb: "/k".into(),
            code: "/c".into(),
            repo: None,
            kb_mount: None,
        };
        assert_eq!(
            argv(&tool, &roots, &["a.ts".into(), "b.ts".into()]),
            ["--config", "/k/lint.json", "a.ts", "b.ts", "x{files}"]
        );
    }
}
