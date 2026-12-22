//! Command-line interface definition. Option names are part of the documented contract.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "kb",
    version,
    about = "One CLI between coding agents, the code, the project knowledge and the code tools",
    long_about = "Routes code lookups (sym, callers, impact, find, check) to the connected tools,\n\
                  reads numbered source lines (read),\n\
                  returns feature documentation (doc) and task-scoped obligations (context)\n\
                  from a typed knowledge base, all in bounded answers that name their source.\n\
                  Each KB checkout is read by the engine it pins (see `kb engine info`).",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOpts,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Args)]
pub struct GlobalOpts {
    /// KB root (default: $KB_ROOT, else the nearest directory upwards that has core/release.toml
    /// or mounts a KB checkout at .kb)
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Profile config file override (KB-root-relative)
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<String>,
    /// Knowledge profile
    #[arg(long, global = true, value_enum, default_value_t = ProfileArg::Project)]
    pub profile: ProfileArg,
    /// Output format
    #[arg(long, global = true, value_enum)]
    pub format: Option<FormatArg>,
    /// Shorthand for --format json
    #[arg(long, global = true, conflicts_with = "format")]
    pub json: bool,
    /// Skip the remote freshness check (result is marked freshness=unverified)
    #[arg(long, global = true)]
    pub offline: bool,
    /// Snapshot selection: auto, latest, pinned, working-tree, or a revision
    #[arg(long, global = true, value_name = "SELECTION")]
    pub snapshot: Option<String>,
    /// Host repository root (defaults to detection from the current directory)
    #[arg(long, global = true, value_name = "DIR")]
    pub host: Option<PathBuf>,
    /// Suppress progress output on stderr
    #[arg(long, short, global = true)]
    pub quiet: bool,
    /// Skill protocol the caller was written for; a mismatch fails with SKILL_OUTDATED
    #[arg(long, global = true, value_name = "N")]
    pub skill_protocol: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProfileArg {
    Project,
    Maintainer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    /// Compact text for agents (default)
    Compact,
    /// Minimal tiered context; preserves every typed obligation and defers Markdown bodies
    Terse,
    /// Verbose text for people
    Human,
    /// Versioned JSON protocol (kb.cli.v1)
    Json,
}

impl From<FormatArg> for crate::output::Format {
    fn from(value: FormatArg) -> Self {
        match value {
            FormatArg::Compact => Self::Compact,
            FormatArg::Terse => Self::Terse,
            FormatArg::Human => Self::Human,
            FormatArg::Json => Self::Json,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum IntentArg {
    Implement,
    Refactor,
    Debug,
    Review,
    Explain,
    Diagnose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BudgetUnitArg {
    TokensEst,
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SectionsArg {
    None,
    Mandatory,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HarnessArg {
    Claude,
    Codex,
    Cursor,
    Grok,
    Copilot,
    Junie,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Find the definition of a symbol (bounded answer from the routed code tool)
    Sym(SymArgs),
    /// Find the code that calls or references a symbol
    Callers(CallersArgs),
    /// What a change affects: a symbol's dependents and the knowledge that governs them, or
    /// (with --base/--working-tree) the knowledge and coverage a diff touches
    Impact(ImpactArgs),
    /// Feature documentation for a path or symbol: purpose, entry points, invariants, limits
    Doc(DocArgs),
    /// Search the repository text
    Find(FindArgs),
    /// Read a bounded, numbered source excerpt from the working tree
    Read(ReadArgs),
    /// Run the configured checks for changed files (and validate changed knowledge)
    Check(CheckArgs),
    /// Run a project capability an exec tool declares in tools.toml (see `kb tools`)
    Run(RunArgs),
    /// Show the tool registry, the routes and which tools are available here
    Tools(ToolsArgs),
    /// Check environment, configuration, tools, runtime, Git binding and index
    Doctor(DoctorArgs),
    /// Create the project structure from templates (dry-run unless --apply)
    Init(InitArgs),
    /// Validate records, references, policies, schemas and routing fixtures
    Validate(ValidateArgs),
    /// Deterministic routing and retrospective change-scope evaluation
    #[command(subcommand)]
    Eval(EvalCommand),
    /// Build or update the derived index
    Index(IndexArgs),
    /// Assemble task-scoped context
    Context(ContextArgs),
    /// Inventory of context ids, reasons and token costs, capped at 2000 estimated tokens
    Outline(ContextArgs),
    /// Rank host modules needing domain knowledge using tracked files and Git history
    Coverage(CoverageArgs),
    /// Create a change work order or validate/submit a knowledge draft
    #[command(subcommand)]
    Propose(ProposeCommand),
    /// Capture a reported decision, gap, quirk or scenario as a draft
    Capture(CaptureArgs),
    /// Stamp or check Git-backed provenance anchors
    #[command(subcommand)]
    Anchors(AnchorsCommand),
    /// Queue changed or unverifiable anchored knowledge by owner
    Drift(DriftArgs),
    /// Report support for normative statements and sample drafts for human audit
    Ledger(LedgerArgs),
    /// Evaluate declared commit/branch/import/naming/API probes against a host diff
    Verify(VerifyArgs),
    /// Inspect private local context-delivery observations
    #[command(subcommand)]
    Usage(UsageCommand),
    /// Search records (not a substitute for `context`)
    Search(SearchArgs),
    /// Show a record or one of its sections
    Show(ShowArgs),
    /// Fetch the approved ref into the isolated cache (never touches working files)
    Sync(SyncArgs),
    /// Generate or check harness integrations (dry-run unless --apply)
    Integrate(IntegrateArgs),
    /// Show or apply supported schema migrations (dry-run unless --apply)
    Migrate(MigrateArgs),
    /// Check or prepare an explicit upstream engine update
    #[command(subcommand)]
    Update(UpdateCommand),
    /// Export or check the generated JSON Schemas
    Schema(SchemaArgs),
    /// Print engine and contract versions
    Version,
    /// Engine runtimes of KB checkouts: info, fingerprint, bootstrap, install, package
    Engine(EngineArgs),
    /// Manage the installed kb command (update)
    #[command(name = "self")]
    SelfCmd(SelfArgs),
}

#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    /// Write files (default is a dry-run plan)
    #[arg(long)]
    pub apply: bool,
    /// Project display name
    #[arg(long)]
    pub name: Option<String>,
    /// Record id namespace (lowercase kebab-case)
    #[arg(long)]
    pub namespace: Option<String>,
    /// Git remote name of the approved source
    #[arg(long, default_value = "origin")]
    pub remote: String,
    /// Approved ref (trust boundary)
    #[arg(long, default_value = "refs/heads/main")]
    pub approved_ref: String,
    /// Host-relative path where host repositories mount this KB
    #[arg(long, default_value = ".kb")]
    pub kb_path: String,
    /// Harnesses to integrate (repeatable)
    #[arg(long = "harness", value_enum)]
    pub harnesses: Vec<HarnessArg>,
    /// Upstream repository URL recorded in project/upstream.toml
    #[arg(long)]
    pub upstream_url: Option<String>,
    /// Materialize a synthetic example instead of an empty project (demo/testing only)
    #[arg(long, value_name = "NAME")]
    pub example: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Also check the remote approved ref (network)
    #[arg(long)]
    pub online: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ValidateArgs {
    /// Warn when accepted verification is older than this many days at --on (or HEAD date)
    #[arg(long)]
    pub stale: Option<u32>,
    /// Calendar reference YYYY-MM-DD; defaults to the host/KB commit date, never the clock
    #[arg(long)]
    pub on: Option<String>,
    /// Skip routing fixtures
    #[arg(long)]
    pub no_routing: bool,
    /// Compare against a base revision (historical ids must stay addressable)
    #[arg(long, value_name = "REV")]
    pub base: Option<String>,
    /// Validate shipped templates and examples (upstream check)
    #[arg(long)]
    pub templates: bool,
    /// Treat warnings as errors
    #[arg(long)]
    pub strict: bool,
}

#[derive(Debug, Clone, Args)]
pub struct IndexArgs {
    /// Drop the cache database and rebuild
    #[arg(long)]
    pub rebuild: bool,
    /// Remove old snapshots from the cache
    #[arg(long)]
    pub gc: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EvalCommand {
    /// Run routing fixtures with recall, applicability and response-size metrics
    Routing(EvalRoutingArgs),
    /// Evaluate first-parent host changes, including squashed merge commits
    History(EvalHistoryArgs),
}

#[derive(Debug, Clone, Args)]
pub struct EvalRoutingArgs {
    #[arg(long)]
    pub strict: bool,
    /// Evaluate a shipped synthetic example instead of the selected profile
    #[arg(long)]
    pub example: Option<String>,
    /// Renderer measured inside each context case; independent of the report's --format
    #[arg(long, value_enum, default_value = "compact")]
    pub context_format: FormatArg,
}

#[derive(Debug, Clone, Args)]
pub struct EvalHistoryArgs {
    /// Inclusive end, exclusive start: BASE..HEAD (a linear first-parent history)
    #[arg(long)]
    pub range: String,
    #[command(flatten)]
    pub hosts: HostRootsArgs,
    /// Optional kb.history-labels.v1 JSON export of merged MR descriptions by commit
    #[arg(long)]
    pub labels: Option<String>,
    /// Filter records at each change's first parent; requires historical validity metadata
    #[arg(long)]
    pub as_of: bool,
    /// Reject longer ranges instead of silently sampling them
    #[arg(long, default_value_t = 200)]
    pub max_changes: usize,
    /// Fail when context or historical inputs are incomplete
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Clone, Default, Args)]
pub struct HostRootsArgs {
    /// Registry identity of --host (otherwise detected from the host binding/remotes)
    #[arg(long)]
    pub repo: Option<String>,
    /// Additional host repository checkout, REPO=DIR (repeatable)
    #[arg(long = "repo-root")]
    pub repo_roots: Vec<String>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct KnowledgeScopeArgs {
    #[command(flatten)]
    pub hosts: HostRootsArgs,
    /// Record ids (default accepted records; repeatable)
    #[arg(long = "id")]
    pub ids: Vec<String>,
    #[arg(long)]
    pub include_drafts: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum AnchorsCommand {
    /// Plan source stamps for explicit records; preserve content, status and comments
    Stamp(AnchorStampArgs),
    /// Check declared anchors against immutable Git objects
    Check(AnchorCheckArgs),
}

#[derive(Debug, Clone, Args)]
pub struct AnchorStampArgs {
    #[command(flatten)]
    pub hosts: HostRootsArgs,
    #[command(flatten)]
    pub code: CodeProviderArgs,
    #[arg(long = "id", required = true)]
    pub ids: Vec<String>,
    /// Host revision; --host remains the checkout directory
    #[arg(long, default_value = "HEAD")]
    pub at: String,
    /// Explicitly reported human review date; never inferred from byte checks
    #[arg(long)]
    pub verified_at: Option<String>,
    #[arg(long)]
    pub review_by: Option<String>,
    #[arg(long)]
    pub apply: bool,
}

#[derive(Debug, Clone, Args)]
pub struct AnchorCheckArgs {
    #[command(flatten)]
    pub scope: KnowledgeScopeArgs,
    #[arg(long, default_value = "HEAD")]
    pub at: String,
    /// Also require anchors on every selected record and stamps on every path anchor
    #[arg(long)]
    pub strict: bool,
}

#[derive(Debug, Clone, Args)]
pub struct DriftArgs {
    #[command(flatten)]
    pub scope: KnowledgeScopeArgs,
    /// Baseline host revision/date, or each record's own verified evidence
    #[arg(long, default_value = "verified")]
    pub since: String,
    #[arg(long, default_value = "HEAD")]
    pub at: String,
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Clone, Args)]
pub struct LedgerArgs {
    #[command(flatten)]
    pub scope: KnowledgeScopeArgs,
    /// Host revision to inspect; --snapshot independently selects the KB revision
    #[arg(long, default_value = "HEAD")]
    pub at: String,
    #[arg(long)]
    pub on: Option<String>,
    #[arg(long)]
    pub stale: Option<u32>,
    /// Number of draft records to select reproducibly for a human audit
    #[arg(long, default_value_t = 10)]
    pub sample: usize,
    #[arg(long, default_value = "0")]
    pub seed: String,
    /// Fail when accepted statements are stale or unverifiable
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProbeKindArg {
    CommitMessage,
    BranchName,
    ForbiddenImport,
    Naming,
    BannedApi,
}

impl ProbeKindArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CommitMessage => "commit-message",
            Self::BranchName => "branch-name",
            Self::ForbiddenImport => "forbidden-import",
            Self::Naming => "naming",
            Self::BannedApi => "banned-api",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct VerifyArgs {
    #[arg(long, default_value = "HEAD")]
    pub diff: String,
    /// Verify a committed target (required for import graphs); default is the work tree
    #[arg(long, conflicts_with = "staged")]
    pub head: Option<String>,
    /// Verify the staged index, not unstaged edits (commit-msg hook)
    #[arg(long)]
    pub staged: bool,
    /// Index file to read for --staged; a commit hook passes $GIT_INDEX_FILE (`commit -a`)
    #[arg(long, requires = "staged", value_name = "FILE")]
    pub index_file: Option<PathBuf>,
    #[arg(long)]
    pub repo: Option<String>,
    #[arg(long = "id")]
    pub ids: Vec<String>,
    /// Pending message file supplied by a commit-msg hook; treated only as text
    #[arg(long)]
    pub commit_message: Option<PathBuf>,
    /// Actual source branch supplied by CI when checking a detached commit
    #[arg(long)]
    pub branch: Option<String>,
    #[arg(long, value_enum)]
    pub only: Vec<ProbeKindArg>,
    /// Assert this record#statement's conditions hold and no exception applies
    #[arg(long)]
    pub applicable: Vec<String>,
    #[arg(long = "change-type")]
    pub change_types: Vec<String>,
    #[arg(long = "host-version")]
    pub host_versions: Vec<String>,
    /// Make advisory-level probe failures and unavailable evidence blocking too
    #[arg(long)]
    pub strict: bool,
    #[command(flatten)]
    pub code: CodeProviderArgs,
}

#[derive(Debug, Clone, Subcommand)]
pub enum UsageCommand {
    Report(UsageReportArgs),
}

#[derive(Debug, Clone, Args)]
pub struct UsageReportArgs {
    #[arg(long, default_value = "HEAD")]
    pub diff: String,
    /// Committed final target; otherwise include current work-tree changes
    #[arg(long)]
    pub head: Option<String>,
    #[arg(long)]
    pub repo: Option<String>,
    /// Restrict to these receipts; default is all local calls for this KB/host/profile
    #[arg(long = "receipt")]
    pub receipts: Vec<String>,
    #[arg(long = "change-type")]
    pub change_types: Vec<String>,
    #[arg(long = "host-version")]
    pub host_versions: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct CodeProviderArgs {
    /// One-shot kb.code.v1 provider program (never invoked through a shell)
    #[arg(long, conflicts_with = "provider_files")]
    pub provider: Option<PathBuf>,
    #[arg(
        long = "provider-arg",
        requires = "provider",
        allow_hyphen_values = true
    )]
    pub provider_args: Vec<String>,
    /// Pinned provider JSON response (repeat for base/head commits)
    #[arg(long = "provider-file", conflicts_with = "provider")]
    pub provider_files: Vec<PathBuf>,
    #[arg(long, default_value_t = 30)]
    pub provider_timeout: u64,
}

#[derive(Debug, Clone, Args)]
pub struct CoverageArgs {
    #[command(flatten)]
    pub code: CodeProviderArgs,
    #[command(flatten)]
    pub hosts: HostRootsArgs,
    /// History window relative to the host HEAD date, or an ISO start date
    #[arg(long, default_value = "180d")]
    pub since: String,
    /// Maximum ranked modules to return
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ProposeCommand {
    /// Emit a work order from a Git revision range or an exported MR JSON file
    Begin(ProposeBeginArgs),
    /// Validate a draft and preview its proposal-overlay write (requires --apply to write)
    Submit(ProposeSubmitArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ProposeBeginArgs {
    #[command(flatten)]
    pub code: CodeProviderArgs,
    /// BASE..HEAD or a kb.change.v1 JSON export path
    #[arg(long, value_name = "RANGE|JSON")]
    pub from_change: String,
    #[command(flatten)]
    pub hosts: HostRootsArgs,
}

#[derive(Debug, Clone, Args)]
pub struct ProposeSubmitArgs {
    #[command(flatten)]
    pub code: CodeProviderArgs,
    /// Add provider-derived consumer candidates to a contract draft (review still required)
    #[arg(long)]
    pub fill_consumers: bool,
    pub file: PathBuf,
    #[command(flatten)]
    pub hosts: HostRootsArgs,
    /// Write the validated draft; accepted status is always rejected
    #[arg(long)]
    pub apply: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CaptureKind {
    Decision,
    Gap,
    Quirk,
    Scenario,
}

#[derive(Debug, Clone, Args)]
pub struct CaptureArgs {
    #[arg(value_enum)]
    pub kind: CaptureKind,
    #[arg(long)]
    pub title: String,
    /// Caller-supplied observation or decision (not inferred by the engine)
    #[arg(long)]
    pub text: String,
    /// Stable record id (default: deterministic id from the capture content)
    #[arg(long)]
    pub id: Option<String>,
    /// Registry owner (can be omitted only with a single registered owner)
    #[arg(long)]
    pub owner: Option<String>,
    #[command(flatten)]
    pub hosts: HostRootsArgs,
    #[arg(long = "module")]
    pub modules: Vec<String>,
    #[arg(long = "feature")]
    pub features: Vec<String>,
    #[arg(long = "change-type")]
    pub change_types: Vec<String>,
    /// Explicit product-wide scope
    #[arg(long)]
    pub product: bool,
    /// Source provenance, REPO:PATH[@REV][#SYMBOL] (repeatable; default REV is HEAD). A PATH
    /// containing '@' is read whole at HEAD unless the text after its last '@' resolves as a
    /// revision; give such a PATH an explicit @REV (for example @HEAD) to be unambiguous
    #[arg(long = "anchor")]
    pub anchors: Vec<String>,
    /// Test-source provenance, using the same syntax as --anchor
    #[arg(long = "test-anchor")]
    pub test_anchors: Vec<String>,
    /// Command reported by the caller; recorded verbatim and never executed
    #[arg(long = "test")]
    pub tests: Vec<String>,
    /// Why the decision was chosen (repeatable; required for decisions)
    #[arg(long = "reason")]
    pub reasons: Vec<String>,
    /// Prior situation for a decision, or scenario preconditions
    #[arg(long)]
    pub given: Option<String>,
    /// Expected scenario outcome (required for scenarios)
    #[arg(long)]
    pub expect: Option<String>,
    /// Explicit validity evidence, date or host commit
    #[arg(long)]
    pub introduced: Option<String>,
    #[arg(long)]
    pub apply: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ContextArgs {
    /// Warn when accepted verification is older than this many days at --on (or host HEAD date)
    #[arg(long)]
    pub stale: Option<u32>,
    /// Explicit calendar reference YYYY-MM-DD for review deadlines and age checks
    #[arg(long)]
    pub on: Option<String>,
    /// Reuse unchanged units from this explicitly supplied receipt in the same session
    #[arg(long, value_name = "ID")]
    pub since_receipt: Option<String>,
    /// A loaded managed core block's receipt; verified against this snapshot and host
    #[arg(long, value_name = "ID", requires = "core_source")]
    pub core_receipt: Option<String>,
    /// Host-relative instruction file from which the core receipt was loaded
    #[arg(long, value_name = "FILE", requires = "core_receipt")]
    pub core_source: Option<String>,
    #[command(flatten)]
    pub code: CodeProviderArgs,
    /// Add optional, budgeted code evidence from an explicit provider
    #[arg(long)]
    pub with_code: bool,
    /// Task intent
    #[arg(long, value_enum)]
    pub intent: IntentArg,
    /// Task description (natural language, any script)
    #[arg(long)]
    pub task: Option<String>,
    /// Registry repo id (repeatable; default: detected host repo)
    #[arg(long = "repo")]
    pub repos: Vec<String>,
    /// Host-relative path, or `repo:path` (repeatable)
    #[arg(long = "path")]
    pub paths: Vec<String>,
    /// Registry module id (repeatable)
    #[arg(long = "module")]
    pub modules: Vec<String>,
    /// Registry feature id (repeatable)
    #[arg(long = "feature")]
    pub features: Vec<String>,
    /// Registry concept id (repeatable)
    #[arg(long = "concept")]
    pub concepts: Vec<String>,
    /// Explicit change category (repeatable); unknown categories never silently prune rules
    #[arg(long = "change-type")]
    pub change_types: Vec<String>,
    /// Scope context to a host diff (default without --base: local changes since HEAD)
    #[arg(long)]
    pub changed: bool,
    /// Diff base; uses the merge-base with the selected head
    #[arg(long, requires = "changed", value_name = "REV")]
    pub base: Option<String>,
    /// Diff head (default HEAD)
    #[arg(
        long,
        requires = "changed",
        conflicts_with = "working_tree",
        value_name = "REV"
    )]
    pub head: Option<String>,
    /// Include staged, unstaged and untracked files in --changed
    #[arg(long, requires = "changed")]
    pub working_tree: bool,
    /// Withhold records not valid at this ISO date or host revision
    #[arg(long, value_name = "REV|DATE", conflicts_with = "include_proposals")]
    pub as_of: Option<String>,
    /// Numeric budget
    #[arg(long)]
    pub budget: Option<u64>,
    /// Budget unit
    #[arg(long, value_enum)]
    pub budget_unit: Option<BudgetUnitArg>,
    /// Include local proposals (committed-unmerged, staged, unstaged, untracked) as a labeled overlay
    #[arg(long)]
    pub include_proposals: bool,
    /// Show the explain receipt (reasons, excluded candidates, anchors)
    #[arg(long)]
    pub explain: bool,
    /// Include optional Markdown sections
    #[arg(long, value_enum, default_value_t = SectionsArg::None)]
    pub sections: SectionsArg,
    /// Maximum number of supplementary records
    #[arg(long)]
    pub max_supplementary: Option<usize>,
    /// Host code version `repo=x.y.z` (repeatable)
    #[arg(long = "host-version", value_name = "REPO=VERSION")]
    pub host_versions: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct SearchArgs {
    /// Query text
    pub query: String,
    /// Restrict to kinds (repeatable)
    #[arg(long = "kind")]
    pub kinds: Vec<String>,
    /// Maximum results
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    /// Include proposals
    #[arg(long)]
    pub include_proposals: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Show all deferred Markdown sections without repeating the typed record
    #[arg(long, conflicts_with_all = ["section", "raw"])]
    pub sections: bool,
    /// Record id, optionally `id#section`
    pub id: String,
    /// Section id
    #[arg(long)]
    pub section: Option<String>,
    /// Print the authoritative file bytes
    #[arg(long)]
    pub raw: bool,
    /// Look up proposals too
    #[arg(long)]
    pub include_proposals: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SyncArgs {}

#[derive(Debug, Clone, Args)]
pub struct ImpactArgs {
    /// Symbol mode: the symbol whose change to analyse (omit for diff mode)
    #[arg(value_name = "SYMBOL", conflicts_with_all = ["base", "head", "working_tree", "statement", "check", "deep", "repo"])]
    pub symbol: Option<String>,
    /// Symbol mode: narrow definitions to files whose path contains this text
    #[arg(long, value_name = "TEXT", requires = "symbol")]
    pub file: Option<String>,
    #[command(flatten)]
    pub answer: AnswerArgs,
    #[command(flatten)]
    pub code: CodeProviderArgs,
    #[arg(long)]
    pub deep: bool,
    /// Incoming code-reference depth (symbol mode and --deep), 1..4
    #[arg(long, default_value_t = 2)]
    pub depth: u32,
    /// Explicit registry identity of the host
    #[arg(long)]
    pub repo: Option<String>,
    /// Base revision in the host repository (diff uses the merge-base with head)
    #[arg(long, value_name = "REV")]
    pub base: Option<String>,
    /// Head revision (default HEAD)
    #[arg(long, value_name = "REV")]
    pub head: Option<String>,
    /// Include staged, unstaged and untracked local changes
    #[arg(long, alias = "changed")]
    pub working_tree: bool,
    /// File containing the MR description with a `kb-impact` block
    #[arg(long, value_name = "FILE")]
    pub statement: Option<PathBuf>,
    /// Fail when affected knowledge or unknown coverage is not acknowledged
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Clone, Args)]
pub struct IntegrateArgs {
    /// Verify installed files and emit a challenge for a separate real harness load probe
    #[arg(long, conflicts_with_all = ["generate", "apply", "check", "force"])]
    pub probe: bool,
    /// Render the KB-level skill bundle into project/skill-config/generated
    #[arg(long)]
    pub generate: bool,
    /// Exit non-zero on drift
    #[arg(long, conflicts_with = "apply")]
    pub check: bool,
    /// Write changes
    #[arg(long)]
    pub apply: bool,
    /// Overwrite user-modified generated files (explicit)
    #[arg(long, requires = "apply")]
    pub force: bool,
}

#[derive(Debug, Clone, Args)]
pub struct MigrateArgs {
    /// Write changes
    #[arg(long)]
    pub apply: bool,
    /// Target document schema version (default: current)
    #[arg(long)]
    pub to: Option<u32>,
}

#[derive(Debug, Subcommand)]
pub enum UpdateCommand {
    /// Check compatibility of an upstream ref with this downstream
    Check(UpdateSourceArgs),
    /// Prepare a reviewable update branch in an isolated worktree
    Prepare(UpdatePrepareArgs),
    /// Report engine-owned paths that diverge from the recorded upstream base
    Divergence,
    /// Remove an update worktree and branch created by `update prepare` (dry-run unless --apply)
    Abandon(UpdateAbandonArgs),
}

#[derive(Debug, Clone, Args)]
pub struct UpdateSourceArgs {
    /// Upstream repository URL or local path
    #[arg(long)]
    pub upstream: String,
    /// Upstream tag or commit
    #[arg(long = "ref")]
    pub reference: String,
}

#[derive(Debug, Clone, Args)]
pub struct UpdatePrepareArgs {
    #[command(flatten)]
    pub source: UpdateSourceArgs,
    /// Branch name for the prepared update; must start with `kb-update/` (default kb-update/<ref>)
    #[arg(long)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct UpdateAbandonArgs {
    /// Branch created by `update prepare`
    pub branch: String,
    /// Remove the worktree and delete the branch (default: dry-run)
    #[arg(long)]
    pub apply: bool,
    /// Also discard uncommitted, untracked or conflicted files in the worktree (explicit)
    #[arg(long, requires = "apply")]
    pub force: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SchemaArgs {
    /// Fail if core/schemas differs from the generated schemas
    #[arg(long, conflicts_with = "write")]
    pub check: bool,
    /// Write generated schemas to core/schemas
    #[arg(long)]
    pub write: bool,
}

#[derive(Debug, Clone, Args)]
pub struct EngineArgs {
    #[command(subcommand)]
    pub command: EngineCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EngineCommand {
    /// Which engine serves the KB checkout here, and where its runtime is
    Info,
    /// Print the engine fingerprint of the KB checkout
    Fingerprint,
    /// Make sure a runtime serves the checkout, building its engine from source (pinned
    /// toolchain) when none does; prints the runtime directory
    Bootstrap,
    /// Verify a release archive of the checkout's engine and install it as its runtime
    /// (default: the release of the checkout's engine_version)
    Install(EngineInstallArgs),
    /// Build the checkout's engine and write kb-<version>-<target>.tar.gz and its .sha256
    Package(EnginePackageArgs),
}

#[derive(Debug, Clone, Args)]
pub struct EngineInstallArgs {
    /// Archive path or https URL (default: download the release archive)
    #[arg(value_name = "ARCHIVE")]
    pub archive: Option<String>,
    /// Expected SHA-256 of the archive
    #[arg(long, value_name = "HEX", conflicts_with = "sha256_file")]
    pub sha256: Option<String>,
    /// Checksum file (sha256sum format) with an entry for the archive
    #[arg(long, value_name = "FILE")]
    pub sha256_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct EnginePackageArgs {
    /// Directory for the archive and its .sha256 file
    #[arg(value_name = "OUT_DIR")]
    pub out_dir: PathBuf,
    /// Rust target to build for (default: rustc's host)
    #[arg(long, value_name = "TRIPLE")]
    pub target: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct SelfArgs {
    #[command(subcommand)]
    pub command: SelfCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SelfCommand {
    /// Replace this kb with a release (default: the latest), verified before the swap
    Update(SelfUpdateArgs),
}

#[derive(Debug, Clone, Args)]
pub struct SelfUpdateArgs {
    /// Release to install, e.g. 0.2.0 (default: the latest release)
    #[arg(long, value_name = "VERSION")]
    pub version: Option<String>,
    /// Only report whether another release is available
    #[arg(long)]
    pub check: bool,
    /// Reinstall even when that version is already installed
    #[arg(long)]
    pub force: bool,
}

/// Options shared by the bounded agent commands.
#[derive(Debug, Clone, Args)]
pub struct AnswerArgs {
    /// Maximum lines of text output (minimum 5, capped at 200, default 30)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(5..))]
    pub lines: Option<u64>,
    /// Answer with this registry tool instead of the configured route
    #[arg(long, value_name = "ID")]
    pub tool: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct SymArgs {
    /// Symbol name, optionally qualified (`Type::name`, `pkg.name`)
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Only symbols of this kind (function, method, class, ...)
    #[arg(long)]
    pub kind: Option<String>,
    /// Only definitions in files whose path contains this text
    #[arg(long, value_name = "TEXT")]
    pub file: Option<String>,
    #[command(flatten)]
    pub answer: AnswerArgs,
}

#[derive(Debug, Clone, Args)]
pub struct CallersArgs {
    #[arg(value_name = "SYMBOL")]
    pub symbol: String,
    /// Narrow the definitions to files whose path contains this text
    #[arg(long, value_name = "TEXT")]
    pub file: Option<String>,
    #[command(flatten)]
    pub answer: AnswerArgs,
}

#[derive(Debug, Clone, Args)]
pub struct DocArgs {
    /// A path (host-relative or `repo:path`) or a symbol name
    #[arg(value_name = "PATH|SYMBOL")]
    pub subject: String,
    #[command(flatten)]
    pub answer: AnswerArgs,
}

#[derive(Debug, Clone, Args)]
pub struct FindArgs {
    /// Text to search for (fixed string, smart case)
    #[arg(value_name = "TEXT")]
    pub text: String,
    /// Search only these files, or below these directories
    #[arg(value_name = "PATH")]
    pub paths: Vec<String>,
    /// Treat TEXT as a regular expression
    #[arg(long)]
    pub regex: bool,
    /// Ignore letter case also when TEXT holds an upper-case letter
    #[arg(long, short = 'i')]
    pub ignore_case: bool,
    /// Restrict to paths matching this glob; a directory selects the files below it,
    /// `!glob` excludes (repeatable)
    #[arg(long = "glob", short = 'g', value_name = "GLOB")]
    pub globs: Vec<String>,
    /// Show N lines above and below each match (at most 80 lines in all); 0 shows the
    /// matching lines alone (default: the lines around one to four matches)
    #[arg(long, short = 'C', value_name = "N", value_parser = clap::value_parser!(u32).range(0..=40))]
    pub context: Option<u32>,
    #[command(flatten)]
    pub answer: AnswerArgs,
}

#[derive(Debug, Clone, Args)]
pub struct ReadArgs {
    /// Path in the checkout, unique path suffix, or unique file stem; FILE:LINE and
    /// FILE:FIRST-LAST name the lines as well
    #[arg(value_name = "FILE")]
    pub file: String,
    /// First line (default 1) and last line, inclusive (default: 40 lines), also written
    /// FIRST-LAST; then further ranges for the same call: FIRST LAST of the same file, or
    /// another FILE and its lines
    #[arg(value_name = "FIRST LAST")]
    pub ranges: Vec<String>,
    /// Lines to show of a range that names no last line, and at most of any range (at
    /// most 240 in one call)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub lines: Option<u32>,
}

#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// Changed files, each in the work tree or deleted since HEAD; default: the work tree's
    /// changes against --base
    #[arg(value_name = "FILE")]
    pub files: Vec<String>,
    /// Base revision for the changed files (default HEAD); also runs declared probes
    #[arg(long, value_name = "REV", conflicts_with = "files")]
    pub base: Option<String>,
    /// List the checks that would run without running them
    #[arg(long)]
    pub plan: bool,
    /// Maximum lines of text output (minimum 5, capped at 200, default 30)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(5..))]
    pub lines: Option<u64>,
}

#[derive(Debug, Clone, Args)]
pub struct ToolsArgs {
    /// Every route and capability on as few lines as they need, and the tools that are
    /// missing; not bounded by --lines
    #[arg(long)]
    pub brief: bool,
    /// Maximum lines of text output (minimum 5, capped at 200, default 30)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(5..))]
    pub lines: Option<u64>,
}

#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub answer: AnswerArgs,
    /// Print the output lines themselves, up to 200 and without item prefixes; long lines
    /// are not cut at the width of an answer
    #[arg(long)]
    pub detail: bool,
    /// Project capability declared by an exec tool in tools.toml (listed by `kb tools`)
    #[arg(value_name = "CAPABILITY")]
    pub capability: String,
    /// Arguments for the tool (`{args}`; joined as `{subject}`); put `--` before arguments
    /// that start with `-`
    #[arg(value_name = "ARG")]
    pub args: Vec<String>,
}
