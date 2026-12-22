//! `kb integrate --generate`: render the canonical skill (`core/skills`) with the typed
//! project settings (`<profile>/skill-config/skill.toml`) and the profile config into the
//! committed bundle `<profile>/skill-config/generated/`.
//!
//! Bundle layout (paths relative to `generated/`):
//!
//! ```text
//! manifest.toml                   versions, harnesses, kb_path, sha256 of every other file
//! skills/kb/SKILL.md              querying kb (commands, answers, recovery), shared by every harness
//! skills/kb/references/*.md       lazily read references
//! skills/kb-change/SKILL.md       the universal code-change procedure
//! skills/kb-review/SKILL.md       reviewing a change against code and knowledge
//! skills/kb-document/SKILL.md     creating or updating feature documentation
//! blocks/AGENTS.md.block          managed block for AGENTS.md (codex, cursor)
//! blocks/CLAUDE.md.block          managed block for CLAUDE.md (claude)
//! ```

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::template::{Vars, render_dir, render_one, toml_string_array};
use super::{Action, Change, prune_empty_dirs};
use crate::corpus::load_config;
use crate::error::{ErrorCode, KbError, Result};
use crate::model::{Harness, ProfileConfig, ProfileLocation, SkillConfig, SkillSnapshot};
use crate::source::{SourceTree, WorkingTreeSource};
use crate::util::{atomic_write, safe_join, sha256_hex};
use crate::versions::{ENGINE_VERSION, MANIFEST_PATH, ReleaseManifest, SKILL_PROTOCOL};

/// Canonical skill sources (KB-root-relative).
pub const SKILL_SOURCE_DIR: &str = "core/skills/kb";
/// The skill set: installed name and source directory. `kb` comes first and is required.
pub const SKILLS: [(&str, &str); 4] = [
    ("kb", SKILL_SOURCE_DIR),
    ("kb-change", "core/skills/kb-change"),
    ("kb-review", "core/skills/kb-review"),
    ("kb-document", "core/skills/kb-document"),
];
pub const AGENTS_BLOCK_SOURCE: &str = "core/skills/blocks/agents.md.tmpl";
pub const CLAUDE_BLOCK_SOURCE: &str = "core/skills/blocks/claude.md.tmpl";

/// Bundle-relative paths.
pub const MANIFEST_FILE: &str = "manifest.toml";
pub const SKILL_PREFIX: &str = "skills/";
pub const SKILL_FILE: &str = "skills/kb/SKILL.md";
pub const AGENTS_BLOCK_FILE: &str = "blocks/AGENTS.md.block";
pub const CLAUDE_BLOCK_FILE: &str = "blocks/CLAUDE.md.block";

/// Host-relative install locations.
pub const CLAUDE_SKILL_DIR: &str = ".claude/skills/kb";
pub const AGENTS_SKILL_DIR: &str = ".agents/skills/kb";
pub const GROK_SKILL_DIR: &str = ".grok/skills/kb";
pub const PORTABLE_SKILL_DIR: &str = ".kbw/skills/kb";
pub const CURSOR_RULE_FILE: &str = "rules/cursor.mdc";
pub const CLAUDE_COMMAND_FILE: &str = "commands/claude-kb.md";
/// Mixed Claude installs: one short `.claude/commands/<skill>.md` alias per skill (bundle file,
/// host file, skill name).
pub const CLAUDE_COMMAND_FILES: [(&str, &str, &str); 4] = [
    (CLAUDE_COMMAND_FILE, ".claude/commands/kb.md", "kb"),
    (
        "commands/claude-kb-change.md",
        ".claude/commands/kb-change.md",
        "kb-change",
    ),
    (
        "commands/claude-kb-review.md",
        ".claude/commands/kb-review.md",
        "kb-review",
    ),
    (
        "commands/claude-kb-document.md",
        ".claude/commands/kb-document.md",
        "kb-document",
    ),
];

pub const BUNDLE_SCHEMA: u32 = 1;
pub const SKILL_CONFIG_SCHEMA: u32 = 1;
/// Maximum size of `notes` in skill.toml.
pub const MAX_NOTES_BYTES: usize = 8 * 1024;

/// `<profile>/skill-config/skill.toml`.
pub fn skill_config_path(loc: &ProfileLocation) -> String {
    format!("{}/skill.toml", loc.skill_config_dir())
}

/// `<profile>/skill-config/generated`.
pub fn generated_dir(loc: &ProfileLocation) -> String {
    format!("{}/generated", loc.skill_config_dir())
}

/// Host-relative path of the KB checkout: relative, `/`-separated, and restricted to
/// characters that are safe to paste into shell commands (`[A-Za-z0-9._-]` segments).
pub fn check_kb_path(p: &str) -> std::result::Result<(), String> {
    crate::util::check_rel_path(p)?;
    if p.len() > 200 || p.ends_with('/') {
        return Err(format!(
            "kb_path `{p}` must be at most 200 bytes without a trailing `/`"
        ));
    }
    let ok = p.split('/').all(|seg| {
        !seg.starts_with('-')
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    });
    if !ok {
        return Err(format!(
            "kb_path `{p}` may only contain ASCII letters, digits, `.`, `_`, `-` and `/`, and no segment may start with `-`"
        ));
    }
    Ok(())
}

/// A project display name: 1..=100 characters, single line, no control characters.
pub fn check_display_name(name: &str) -> std::result::Result<(), String> {
    let n = name.chars().count();
    if name.trim().is_empty() || n > 100 || name.chars().any(char::is_control) {
        return Err("project name must be a single line of 1..=100 characters".into());
    }
    Ok(())
}

/// Parse and validate `skill.toml` strictly.
pub fn parse_skill_config(path: &str, bytes: &[u8]) -> Result<SkillConfig> {
    let invalid = |m: String| KbError::new(ErrorCode::ConfigInvalid, format!("`{path}`: {m}"));
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("not UTF-8".into()))?;
    let cfg: SkillConfig = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
    if cfg.schema != SKILL_CONFIG_SCHEMA {
        return Err(KbError::new(
            ErrorCode::UnsupportedSchemaVersion,
            format!(
                "`{path}` has schema {}; this engine supports {SKILL_CONFIG_SCHEMA}",
                cfg.schema
            ),
        ));
    }
    let mut problems = Vec::new();
    if cfg.harnesses.is_empty() {
        problems.push("harnesses must list at least one supported harness".to_string());
    }
    let mut sorted = cfg.harnesses.clone();
    sorted.sort();
    sorted.dedup();
    if sorted.len() != cfg.harnesses.len() {
        problems.push("harnesses must not repeat an entry".into());
    }
    if let Err(e) = check_kb_path(&cfg.kb_path) {
        problems.push(e);
    }
    if let Some(n) = &cfg.notes
        && n.len() > MAX_NOTES_BYTES
    {
        problems.push(format!("notes exceed {MAX_NOTES_BYTES} bytes"));
    }
    if !problems.is_empty() {
        return Err(invalid(problems.join("; ")));
    }
    Ok(cfg)
}

/// A managed block target in the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockTarget {
    /// Host-relative instruction file.
    pub host_file: &'static str,
    /// Bundle-relative block content file.
    pub bundle_file: &'static str,
    /// KB-root-relative block template.
    pub source: &'static str,
    /// Augment an existing overriding instruction file, but never create one that would
    /// mask pre-existing root instructions.
    pub only_if_exists: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileTarget {
    pub host_file: &'static str,
    pub bundle_file: &'static str,
    pub source: &'static str,
}

/// Where the skill and blocks go for a set of harnesses.
///
/// Exactly one full skill is selected: agents (Codex/Cursor), Claude, Grok, then portable.
/// Every enabled harness receives a native workflow/pointer target; mixed Claude keeps
/// a short `/kb` command alias instead of a second full skill. See the generated harness
/// reference for loading contracts, masking overrides, byte caps and runtime probe limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Host-relative skill directories, sorted.
    pub skill_dirs: Vec<&'static str>,
    /// Managed blocks, sorted by host file.
    pub blocks: Vec<BlockTarget>,
    pub files: Vec<FileTarget>,
    pub primary_source: &'static str,
}

pub fn layout(harnesses: &[Harness]) -> Layout {
    let claude = harnesses.contains(&Harness::Claude);
    let codex = harnesses.contains(&Harness::Codex);
    let cursor = harnesses.contains(&Harness::Cursor);
    let grok = harnesses.contains(&Harness::Grok);
    let copilot = harnesses.contains(&Harness::Copilot);
    let junie = harnesses.contains(&Harness::Junie);
    // Exactly one physical skill, even when a harness discovers several compatibility
    // directories. Every instruction target names this canonical path explicitly.
    let skill_dirs = vec![if codex || cursor {
        AGENTS_SKILL_DIR
    } else if claude {
        CLAUDE_SKILL_DIR
    } else if grok {
        GROK_SKILL_DIR
    } else {
        PORTABLE_SKILL_DIR
    }];
    let mut blocks = Vec::new();
    if codex || grok || junie {
        blocks.push(BlockTarget {
            host_file: "AGENTS.md",
            bundle_file: AGENTS_BLOCK_FILE,
            source: AGENTS_BLOCK_SOURCE,
            only_if_exists: false,
        });
    }
    if claude {
        blocks.push(BlockTarget {
            host_file: "CLAUDE.md",
            bundle_file: CLAUDE_BLOCK_FILE,
            source: CLAUDE_BLOCK_SOURCE,
            only_if_exists: false,
        });
    }
    if codex {
        blocks.push(BlockTarget {
            host_file: "AGENTS.override.md",
            bundle_file: "blocks/AGENTS.override.md.block",
            source: AGENTS_BLOCK_SOURCE,
            only_if_exists: true,
        });
    }
    if junie {
        blocks.push(BlockTarget {
            host_file: ".junie/AGENTS.md",
            bundle_file: "blocks/JUNIE.md.block",
            source: AGENTS_BLOCK_SOURCE,
            only_if_exists: true,
        });
    }
    if copilot {
        blocks.push(BlockTarget {
            host_file: ".github/copilot-instructions.md",
            bundle_file: "blocks/COPILOT.md.block",
            source: AGENTS_BLOCK_SOURCE,
            only_if_exists: false,
        });
    }
    let primary_source = if codex || grok || junie {
        "AGENTS.md"
    } else if claude {
        "CLAUDE.md"
    } else if copilot {
        ".github/copilot-instructions.md"
    } else {
        ".cursor/rules/kb.mdc"
    };
    let mut files = if cursor {
        vec![FileTarget {
            host_file: ".cursor/rules/kb.mdc",
            bundle_file: CURSOR_RULE_FILE,
            source: "core/skills/blocks/cursor.mdc.tmpl",
        }]
    } else {
        Vec::new()
    };
    if claude && skill_dirs[0] != CLAUDE_SKILL_DIR {
        for (bundle_file, host_file, _) in CLAUDE_COMMAND_FILES {
            files.push(FileTarget {
                host_file,
                bundle_file,
                source: "core/skills/blocks/claude-command.md.tmpl",
            });
        }
    }
    blocks.sort_by_key(|b| b.host_file);
    Layout {
        skill_dirs,
        blocks,
        files,
        primary_source,
    }
}

/// Conservative kb budgets, not claims about a vendor's complete prompt allowance.
pub fn instruction_byte_cap(path: &str) -> usize {
    match path {
        ".github/copilot-instructions.md" => 4000,
        ".cursor/rules/kb.mdc" => 8000,
        _ => 16 * 1024,
    }
}

/// `generated/manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleManifest {
    pub schema: u32,
    pub skill_protocol: u32,
    pub engine_version: String,
    pub harnesses: Vec<Harness>,
    pub kb_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<super::core::CoreBundle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_source: Option<String>,
    #[serde(default, rename = "file")]
    pub files: Vec<BundleFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleFile {
    pub path: String,
    pub sha256: String,
}

impl BundleManifest {
    pub fn to_toml(&self) -> Result<String> {
        let body = toml::to_string(self)
            .map_err(|e| KbError::internal(format!("cannot serialize bundle manifest: {e}")))?;
        Ok(format!(
            "# Generated by `kb integrate --generate`; do not edit. Reviewed and committed with the KB.\n{body}"
        ))
    }
}

/// A rendered skill bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    pub manifest: BundleManifest,
    /// Bundle-relative path → bytes (without `manifest.toml`).
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Bundle {
    /// All files including `manifest.toml`.
    pub fn all_files(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut all = self.files.clone();
        all.insert(
            MANIFEST_FILE.to_string(),
            self.manifest.to_toml()?.into_bytes(),
        );
        Ok(all)
    }

    pub fn layout(&self) -> Layout {
        layout(&self.manifest.harnesses)
    }
}

/// How agents in the host call kb: plain `kb` finds a KB checkout mounted at `.kb` from
/// anywhere in the host; any other mount path is named with `--root`.
pub fn kb_command(kb_path: &str) -> String {
    if kb_path == crate::launcher::resolve::MOUNT {
        "kb".to_string()
    } else {
        format!("kb --root {kb_path}")
    }
}

/// The engine version a bundle names: the one the KB checkout pins, so that checkouts
/// without engine sources generate the same bundle with every kb that serves them.
fn pinned_engine_version(kb_root: &Path) -> String {
    std::fs::read_to_string(kb_root.join(MANIFEST_PATH))
        .ok()
        .and_then(|text| ReleaseManifest::parse(&text).ok())
        .map_or_else(|| ENGINE_VERSION.to_string(), |m| m.engine_version)
}

fn skill_vars(
    config: &ProfileConfig,
    skill: &SkillConfig,
    layout: &Layout,
    engine_version: &str,
) -> Vars {
    let snapshot_arg = match skill.snapshot {
        SkillSnapshot::Auto => "",
        SkillSnapshot::Latest => " --snapshot latest",
        SkillSnapshot::Pinned => " --snapshot pinned",
    };
    let agents_dir = layout.skill_dirs[0];
    let notes = skill
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or("No project notes are configured (`notes` in project/skill-config/skill.toml).");
    let mut v = Vars::new();
    v.text("project_name", config.project.name.clone())
        .text("namespace", config.project.namespace.clone())
        .text("kb_path", skill.kb_path.clone())
        .text("kb", kb_command(&skill.kb_path))
        .text("skill_protocol", SKILL_PROTOCOL.to_string())
        .text("engine_version", engine_version)
        .text("default_intent", skill.default_intent.as_str())
        .text("notes", notes)
        .text("agents_skill_path", format!("{agents_dir}/SKILL.md"))
        .text("claude_skill_path", format!("{agents_dir}/SKILL.md"))
        .text("skills_dir", skills_root(agents_dir))
        .text("core_source", layout.primary_source)
        .fragment("snapshot_arg", snapshot_arg);
    v
}

/// Render the bundle for a profile config and skill settings.
pub fn render_bundle(
    kb_root: &Path,
    config: &ProfileConfig,
    skill: &SkillConfig,
    loc: &ProfileLocation,
) -> Result<Bundle> {
    check_display_name(&config.project.name)
        .map_err(|e| KbError::new(ErrorCode::ConfigInvalid, format!("project.name: {e}")))?;
    let mut harnesses = skill.harnesses.clone();
    harnesses.sort();
    harnesses.dedup();
    let layout = layout(&harnesses);
    let engine_version = pinned_engine_version(kb_root);
    let mut vars = skill_vars(config, skill, &layout, &engine_version);
    let source = WorkingTreeSource::new(kb_root);
    let core = if source.read_path(&loc.config)?.is_some() {
        let corpus = crate::corpus::load_corpus(&source, loc)?;
        if corpus.diagnostics.iter().any(|d| d.is_error()) {
            return Err(KbError::new(
                ErrorCode::ValidationFailed,
                "cannot render a core from an invalid corpus",
            )
            .with_diagnostics(corpus.diagnostics));
        }
        super::core::build(corpus.records().map(|(_, parsed)| &parsed.record))?
    } else {
        None
    };
    vars.fragment(
        "core_lines",
        core.as_ref().map(|c| c.text()).unwrap_or_default(),
    )
    .fragment(
        "core_arg",
        core.as_ref()
            .map(|c| {
                format!(
                    " --core-receipt {} --core-source {}",
                    c.digest, layout.primary_source
                )
            })
            .unwrap_or_default(),
    );
    let workflow = render_one(kb_root, "core/skills/blocks/workflow.md.tmpl", &vars)?.bytes;
    let workflow = String::from_utf8(workflow)
        .map_err(|_| KbError::internal("workflow template is not UTF-8"))?;
    let mut files = BTreeMap::new();
    for (name, dir) in SKILLS {
        for f in render_dir(kb_root, dir, &vars)? {
            files.insert(format!("{SKILL_PREFIX}{name}/{}", f.path), f.bytes);
        }
        let skill_file = format!("{SKILL_PREFIX}{name}/SKILL.md");
        match files.get(&skill_file) {
            None => {
                return Err(KbError::new(
                    ErrorCode::NotFound,
                    format!("`{dir}` has no SKILL.md template"),
                ));
            }
            Some(bytes) if bytes.len() > 16 * 1024 => {
                return Err(KbError::invalid_input(format!(
                    "generated `{skill_file}` exceeds the 16 KiB cap; shorten project notes or use lazy references"
                )));
            }
            Some(_) => {}
        }
    }
    for b in &layout.blocks {
        let mut block_vars = vars.clone();
        block_vars.fragment("managed_instructions", if b.host_file == layout.primary_source { workflow.clone() } else { format!("## Code, knowledge and tools (kb)\n\nRead `{}` for the kb workflow and any always-on core before working. It is the single instruction source shared by the configured harnesses.\n", layout.primary_source) });
        let r = render_one(kb_root, b.source, &block_vars)?;
        check_size(b.host_file, &r.bytes)?;
        files.insert(
            b.bundle_file.to_string(),
            super::blocks::normalize_content(&r.bytes),
        );
    }
    for f in &layout.files {
        let mut rule_vars = vars.clone();
        rule_vars.fragment("managed_instructions", if f.host_file == layout.primary_source { workflow.clone() } else if let Some((_, _, skill)) = CLAUDE_COMMAND_FILES.iter().find(|(b, _, _)| *b == f.bundle_file) { format!("Read `{}` and follow `{}/{skill}/SKILL.md` for this task.\n", layout.primary_source, skills_root(layout.skill_dirs[0])) } else { format!("Read `{}` for the kb workflow and always-on core. Consult it once; do not load another copy of the kb skill.\n", layout.primary_source) });
        let rendered = render_one(kb_root, f.source, &rule_vars)?;
        check_size(f.host_file, &rendered.bytes)?;
        files.insert(f.bundle_file.into(), rendered.bytes);
    }
    let manifest = BundleManifest {
        schema: BUNDLE_SCHEMA,
        skill_protocol: SKILL_PROTOCOL,
        engine_version,
        harnesses,
        kb_path: skill.kb_path.clone(),
        core_source: core.as_ref().map(|_| layout.primary_source.into()),
        core,
        files: files
            .iter()
            .map(|(p, b)| BundleFile {
                path: p.clone(),
                sha256: sha256_hex(b),
            })
            .collect(),
    };
    Ok(Bundle { manifest, files })
}

pub fn check_size(path: &str, bytes: &[u8]) -> Result<()> {
    let cap = instruction_byte_cap(path);
    if bytes.len() > cap {
        return Err(KbError::invalid_input(format!(
            "{path} needs {} bytes; kb's instruction-file cap is {cap}; split or shorten the instructions without dropping obligations",
            bytes.len()
        )));
    }
    Ok(())
}

/// Is `path` a file kb may install from a bundle?
fn allowed_bundle_path(path: &str) -> bool {
    crate::util::check_rel_path(path).is_ok()
        && !path.ends_with('/')
        && (path.starts_with(SKILL_PREFIX)
            || path == AGENTS_BLOCK_FILE
            || path == CLAUDE_BLOCK_FILE
            || matches!(
                path,
                "blocks/AGENTS.override.md.block"
                    | "blocks/JUNIE.md.block"
                    | "blocks/COPILOT.md.block"
                    | CURSOR_RULE_FILE
            )
            || CLAUDE_COMMAND_FILES.iter().any(|(b, _, _)| *b == path))
}

/// Load the committed bundle of a profile and verify every file against its manifest.
pub fn load_bundle(kb_root: &Path, loc: &ProfileLocation) -> Result<Bundle> {
    let src = WorkingTreeSource::new(kb_root);
    let dir = generated_dir(loc);
    let manifest_path = format!("{dir}/{MANIFEST_FILE}");
    let bytes = src.read_path(&manifest_path)?.ok_or_else(|| {
        KbError::new(
            ErrorCode::NotFound,
            format!("no generated skill bundle: `{manifest_path}` does not exist"),
        )
        .with_hint("in the KB checkout run `kb integrate --generate --apply` and commit the result")
    })?;
    let stale = |m: String| {
        KbError::new(ErrorCode::DriftDetected, m).with_hint(
            "regenerate the bundle in the KB checkout with `kb integrate --generate --apply` and commit it",
        )
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| stale(format!("`{manifest_path}` is not UTF-8")))?;
    let manifest: BundleManifest =
        toml::from_str(text).map_err(|e| stale(format!("`{manifest_path}`: {e}")))?;
    if manifest.schema != BUNDLE_SCHEMA {
        return Err(stale(format!(
            "`{manifest_path}` has bundle schema {}; this engine installs schema {BUNDLE_SCHEMA}",
            manifest.schema
        )));
    }
    if manifest.skill_protocol != SKILL_PROTOCOL {
        return Err(stale(format!(
            "the bundle was generated for skill protocol {}, this engine serves {SKILL_PROTOCOL}",
            manifest.skill_protocol
        )));
    }
    check_kb_path(&manifest.kb_path).map_err(|e| stale(format!("`{manifest_path}`: {e}")))?;
    let mut files = BTreeMap::new();
    for f in &manifest.files {
        if !allowed_bundle_path(&f.path) {
            return Err(KbError::unsafe_path(format!(
                "`{manifest_path}` lists an unexpected path `{}`",
                f.path
            )));
        }
        let p = format!("{dir}/{}", f.path);
        let b = src
            .read_path(&p)?
            .ok_or_else(|| stale(format!("bundle file `{p}` is missing")))?;
        if sha256_hex(&b) != f.sha256 {
            return Err(stale(format!(
                "bundle file `{p}` does not match its manifest (edited by hand?)"
            )));
        }
        if files.insert(f.path.clone(), b).is_some() {
            return Err(stale(format!("`{manifest_path}` lists `{}` twice", f.path)));
        }
    }
    if !files.contains_key(SKILL_FILE) {
        return Err(stale(format!("the bundle has no `{SKILL_FILE}`")));
    }
    Ok(Bundle { manifest, files })
}

/// Load `skill.toml` and the profile config of a KB working tree.
pub fn load_settings(
    kb_root: &Path,
    loc: &ProfileLocation,
) -> Result<(ProfileConfig, SkillConfig)> {
    let src = WorkingTreeSource::new(kb_root);
    let config = load_config(&src, loc)?;
    let path = skill_config_path(loc);
    let bytes = src.read_path(&path)?.ok_or_else(|| {
        KbError::new(ErrorCode::ConfigInvalid, format!("`{path}` does not exist")).with_hint(
            "`kb init` creates it; see core/templates/project/skill-config/skill.toml.tmpl",
        )
    })?;
    Ok((config, parse_skill_config(&path, &bytes)?))
}

/// Planned regeneration of `<profile>/skill-config/generated/`.
#[derive(Debug, Clone)]
pub struct GeneratePlan {
    /// KB-root-relative changes, sorted by path.
    pub changes: Vec<Change>,
    pub bundle: Bundle,
    writes: Vec<(String, Vec<u8>)>,
    removals: Vec<String>,
}

impl GeneratePlan {
    /// True when the committed bundle already matches.
    pub fn is_clean(&self) -> bool {
        self.changes.iter().all(|c| c.action == Action::Unchanged)
    }
}

/// Compare the rendered bundle with `generated/` on disk.
pub fn plan_generate(kb_root: &Path, loc: &ProfileLocation) -> Result<GeneratePlan> {
    let (config, skill) = load_settings(kb_root, loc)?;
    let bundle = render_bundle(kb_root, &config, &skill, loc)?;
    let dir = generated_dir(loc);
    let src = WorkingTreeSource::new(kb_root);
    let (existing, issues) = src.list(std::slice::from_ref(&dir))?;
    if let Some(i) = issues.first() {
        return Err(KbError::unsafe_path(format!("`{}`: {}", i.path, i.message)));
    }
    let mut on_disk: BTreeMap<String, String> = existing
        .into_iter()
        .map(|e| (e.path, e.content_id))
        .collect();
    let mut changes = Vec::new();
    let mut writes = Vec::new();
    for (rel, bytes) in bundle.all_files()? {
        let path = format!("{dir}/{rel}");
        let want = format!("sha256:{}", sha256_hex(&bytes));
        let action = match on_disk.remove(&path) {
            None => Action::Create,
            Some(have) if have == want => Action::Unchanged,
            Some(_) => Action::Update,
        };
        if action != Action::Unchanged {
            writes.push((path.clone(), bytes));
        }
        changes.push(Change::file(path, action));
    }
    let removals: Vec<String> = on_disk.into_keys().collect();
    for p in &removals {
        changes.push(
            Change::file(p.clone(), Action::Remove).with_reason("not part of the rendered bundle"),
        );
    }
    changes.sort();
    Ok(GeneratePlan {
        changes,
        bundle,
        writes,
        removals,
    })
}

/// Write the planned bundle (atomic per file) and remove stale bundle files.
pub fn apply_generate(kb_root: &Path, plan: &GeneratePlan) -> Result<()> {
    for (path, bytes) in &plan.writes {
        atomic_write(&safe_join(kb_root, path)?, bytes)?;
    }
    for path in &plan.removals {
        let abs = safe_join(kb_root, path)?;
        std::fs::remove_file(&abs).map_err(|e| KbError::io(abs.display(), e))?;
        prune_empty_dirs(kb_root, &abs);
    }
    Ok(())
}

/// A TOML array of harness names, e.g. `["claude", "codex"]`.
pub fn harness_array(harnesses: &[Harness]) -> String {
    let names: Vec<&str> = harnesses.iter().map(|h| h.as_str()).collect();
    toml_string_array(&names)
}

/// Host directory that holds the skill set (the parent of a `.../skills/kb` directory).
pub fn skills_root(skill_dir: &str) -> &str {
    skill_dir
        .rsplit_once('/')
        .map_or(skill_dir, |(root, _)| root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_avoids_duplicate_skill_dirs() {
        use Harness::*;
        let l = layout(&[Claude, Cursor]);
        assert_eq!(l.skill_dirs, vec![AGENTS_SKILL_DIR]);
        let files: Vec<_> = l.blocks.iter().map(|b| b.host_file).collect();
        assert_eq!(files, vec!["CLAUDE.md"]);
        assert_eq!(l.files[0].host_file, ".cursor/rules/kb.mdc");
        assert_eq!(layout(&[Cursor]).skill_dirs, vec![AGENTS_SKILL_DIR]);
        assert_eq!(layout(&[Codex]).skill_dirs, vec![AGENTS_SKILL_DIR]);
        assert_eq!(
            layout(&[Claude, Codex, Cursor]).skill_dirs,
            vec![AGENTS_SKILL_DIR]
        );
        let claude_only = layout(&[Claude]);
        assert_eq!(claude_only.blocks.len(), 1);
        assert_eq!(claude_only.blocks[0].host_file, "CLAUDE.md");
    }

    #[test]
    fn kb_path_rules() {
        for ok in [".kb", "tools/kb", "third_party/kb-2"] {
            assert!(check_kb_path(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "/abs", "../kb", "a b", "kb;rm", ".kb/", "-kb", "a/$(x)", "a\\b",
        ] {
            assert!(check_kb_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn skill_config_is_strict() {
        let ok = b"schema = 1\nharnesses = [\"claude\"]\nkb_path = \".kb\"\n";
        let cfg = parse_skill_config("s.toml", ok).unwrap();
        assert_eq!(cfg.harnesses, vec![Harness::Claude]);
        for bad in [
            "schema = 1\nharnesses = []\nkb_path = \".kb\"\n",
            "schema = 1\nharnesses = [\"claude\", \"claude\"]\nkb_path = \".kb\"\n",
            "schema = 1\nharnesses = [\"vim\"]\nkb_path = \".kb\"\n",
            "schema = 1\nharnesses = [\"claude\"]\nkb_path = \"a b\"\n",
            "schema = 1\nharnesses = [\"claude\"]\nkb_path = \".kb\"\nsurprise = 1\n",
        ] {
            assert!(
                parse_skill_config("s.toml", bad.as_bytes()).is_err(),
                "{bad}"
            );
        }
        let e = parse_skill_config(
            "s.toml",
            b"schema = 2\nharnesses = [\"claude\"]\nkb_path = \".kb\"\n",
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::UnsupportedSchemaVersion);
    }
}
