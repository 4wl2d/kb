# Troubleshooting

Symptom → cause → fix for the errors people and agents actually hit. Every failure prints a
stable code and a hint; read the hint first. In JSON mode the same information is in
`error.code`, `error.details` and `error.hint` (see [protocol.md](protocol.md) for the
envelope and the complete code table). Commands below use `kb` inside the KB checkout or in a host
repository that mounts it at `.kb` (elsewhere add `--root <dir>`).

Never "fix" an error by silently switching to `--offline`, another `--snapshot` or a smaller
scope: each of those changes what the answer means, so say so when you do it.

| code / symptom | entry |
|---|---|
| `PROJECT_NOT_INITIALIZED` (10) | [project not initialized](#project_not_initialized) |
| `UNKNOWN_SCOPE` (15), `UNSAFE_PATH` (63), `INVALID_INPUT` (64) | [bad input](#bad-input-unknown_scope-unsafe_path-invalid_input) |
| `FRESHNESS_UNVERIFIED` (20) | [freshness](#freshness_unverified) |
| `UPDATE_REQUIRED` (21) | [update required](#update_required) |
| `SNAPSHOT_NOT_FOUND` (22) | [snapshot not found](#snapshot_not_found) |
| `SKILL_OUTDATED` (23) | [skill outdated](#skill_outdated) |
| `CONTEXT_INCOMPLETE` (30) | [context incomplete](#context_incomplete) |
| `CONTEXT_BUDGET_EXCEEDED` (31) | [budget](#context_budget_exceeded) |
| `VALIDATION_FAILED` (40), `ROUTING_TESTS_FAILED` (41) | [validation](#validation_failed) (and [doctor checks](#doctor-checks)), [routing](#routing_tests_failed) |
| `DRIFT_DETECTED` (42), `CONFLICT` (45) | [drift](#drift_detected), [conflict](#conflict) |
| `ENGINE_DIVERGED` (43) | [engine divergence](#engine_diverged) |
| `IMPACT_UNACKNOWLEDGED` (44) | [impact](#impact_unacknowledged) |
| `CHECKS_FAILED` (46) | [checks](#checks_failed) |
| `COMMAND_FAILED` (47), a `kb run` exit above 128 | [project commands](#command_failed) |
| `TOOL_UNAVAILABLE` (65), an invalid `tools.toml` (`CONFIG_INVALID` (11), `TOOLS_INVALID`) | [tools](#tool_unavailable-and-toolstoml) |
| the host commit-msg hook rejects commits or never runs | [commit-msg hook](#commit-msg-hook) |
| `UNSUPPORTED_SCHEMA_VERSION` (13), `MIGRATION_FAILED` (52) | [schema versions](#unsupported_schema_version-and-migration_failed) |
| `RUNTIME_INCOMPATIBLE` (50) | [runtime mismatch](#runtime_incompatible) |
| `UPDATE_CONFLICT` (51), `UPDATE_FAILED` (53) | [upstream update](#update_conflict-and-update_failed) |
| `INDEX_ERROR` (61), `INDEX_RECOVERED`, `IO_ERROR` (62) | [index](#index_error-and-index-recovery) |
| `RUNTIME_NOT_BOOTSTRAPPED` (54), `BOOTSTRAP_FAILED` (55), `TOOLCHAIN_MISMATCH` (56), `ARTIFACT_INVALID` (57), `PACKAGE_FAILED` (58), `DOWNLOAD_FAILED` (66); installing kb | [runtime and installation](#runtime-and-installation) |
| bundled SQLite fails to compile on macOS | [SDKROOT](#macos-bundled-sqlite-build-cannot-find-system-headers) |
| `kb-eval` replay: `isolation canary failed` on Linux | [replay isolation](#kb-eval-isolation-canary-failed-on-linux) |
| no network | [offline recovery](#offline-recovery) |

## PROJECT_NOT_INITIALIZED

* **Symptom**: `error[PROJECT_NOT_INITIALIZED]: project is not initialized: project/project.toml does not exist` (exit 10) from `context`, `search`, `validate`, …
* **Cause**: the checkout is a clean upstream or a downstream that was never initialized.
  `--profile maintainer` uses `core/maintainer-knowledge/` instead and does not need it.
* **Fix**: initializing is a maintainer decision. Preview, then write:

  ```sh
  kb init --name "<Product>" --namespace <ns>            # dry-run: lists every file
  kb init --name "<Product>" --namespace <ns> --apply
  kb validate
  ```

  Review and commit `project/` (see [downstream.md](downstream.md)). `init` on an
  initialized KB fails with `ALREADY_INITIALIZED` (14): edit `project/` instead. On a clean
  upstream, `kb validate --templates` still succeeds and reports the missing project as an
  info diagnostic.

## Bad input (UNKNOWN_SCOPE, UNSAFE_PATH, INVALID_INPUT)

* `UNKNOWN_SCOPE` (15): an explicit `--repo`, `--module`, `--feature` or `--concept` id is not
  in `project/registry/*.toml`; `details` lists them per dimension. Ids are case-sensitive.
* `UNSAFE_PATH` (63): a path is absolute outside the host, contains `..`, escapes its root,
  or goes through a symlink (for example `--path ../../etc/passwd`, `--config ../x.toml`).
  Use repository-relative paths; symlinks are refused by design. An absolute `--path` that
  names the host through a symlinked prefix (macOS `/tmp` or `/var`, a symlinked checkout) is
  accepted and made host-relative: kb resolves the longest existing ancestor directory and
  keeps the last component as given; only paths that then lie outside the host are refused.
* `INVALID_INPUT` (64): a malformed value, such as an unknown `--kind`, a revision with
  spaces, `--path .`, an invalid `kb-impact` block without `--check`, `update prepare
  --branch` outside `kb-update/`, `integrate` run where no host repository can be found
  (run it inside the host or pass `--host <dir>`), or `doctor --online` together with
  `--offline` (nothing is fetched; drop one of them).
* `capture` with `--anchor` or `--test-anchor REPO:PATH@REV` fails with `anchor revision <X>
  is missing` (64): the text after the last `@` is not a commit in that repository's
  checkout. A path that itself contains `@` (`icon@2x.png`, `@types/...`) must exist at
  `HEAD` or end with an explicit `@REV`, for example
  `--anchor mobile:assets/icon@2x.png@HEAD`.
* `context` no longer fails with `INVALID_INPUT` when a task names too many files or the
  host patch exceeds a Git adapter bound (8 MiB, the 30 s Git deadline or 1 MiB of Git
  diagnostics); it reports discovery issues instead (see
  [context incomplete](#context_incomplete)). `propose begin` still fails closed when the
  range's patch exceeds one of those bounds, because the patch is the work order's primary
  input: narrow the range.

## FRESHNESS_UNVERIFIED

* **Symptom**: `error[FRESHNESS_UNVERIFIED]: cannot verify refs/heads/main on remote origin (...)` (exit 20) from `context`, `search`, `show`, `impact` or `sync`. No result is printed.
* **Cause**: every reading call fetches `source.approved_ref` from `source.remote` into an
  isolated mirror, and that fetch failed: no network or VPN, missing credentials, a remote
  URL that is wrong or not configured in the KB checkout (or a KB root that is not a Git
  checkout), a transport not listed in
  `source.allowed_protocols`, or an approved ref that does not exist. kb runs Git with
  `GIT_TERMINAL_PROMPT=0`, so credentials must come from a credential helper or SSH agent.
  There is no TTL and no automatic offline fallback.
* **Fix**:
  1. Read `details` (`remote`, `source` with credentials redacted, `approved_ref`) and check
     access with `git -C <kb> ls-remote <remote> <approved_ref>`.
  2. Check `allowed_protocols` in `project/project.toml` (known values: `https`, `ssh`,
     `git`, `file`, `http`).
  3. If the user accepts unverified knowledge, re-run with `--offline` and report
     `freshness = unverified` (see [offline recovery](#offline-recovery)).
  4. `kb doctor --online` checks the same fetch and reports the other checks too.

## UPDATE_REQUIRED

Two different causes share this code; `details` tells them apart.

**The host pin differs from the approved tip** (`details.pin`, `details.latest_approved`):

* **Symptom**: `error[UPDATE_REQUIRED]: the host pins KB revision b76e8729980c but the latest approved revision is 8b74dcf3fcfd` (exit 21), with the default `--snapshot auto`.
* **Cause**: knowledge was merged into the approved ref after the host's KB submodule pointer
  (or `.kb.toml pin`) was last updated. This is the normal state between a knowledge merge
  and the host pin update. A pin that is ahead of or diverged from the approved tip (KB
  commits that are not merged) gives the same error. `--snapshot auto` fails this way only
  when the host has no `.kb.toml selection`. `kb doctor` shows the relation as the
  `host-pin` check and says what `--snapshot auto` does under the host's `selection`.
* **Fix**, choose explicitly:
  * `--snapshot pinned`: the knowledge the host code was written against (still verifies
    freshness and reports the approved tip). The shipped host CI templates use this.
  * `--snapshot latest`: the approved tip, e.g. when implementing new work.
  * Update the pin through review: `git -C .kb fetch`, `git -C .kb checkout --detach <latest_approved>`,
    then commit the new gitlink in the host. `kb sync` shows `host.status` (`current`,
    `behind`, `ahead`, `diverged`) without changing anything.
  * A host can set a default in `.kb.toml` (`selection = "pinned"` or `"latest"`).

**The snapshot needs another engine** (`details.revision`, `details.mismatches[]` of
`{field, snapshot, runtime}`):

* **Cause**: the selected revision's `core/release.toml` has a different `engine_version`,
  `document_schema`, `index_schema` or `protocol` than the running runtime. In a KB checkout
  without engine sources a different `engine_version` alone is no mismatch.
* **Fix**: update the KB checkout to that revision through review, then bootstrap its engine
  explicitly (`kb engine bootstrap` or `kb engine install ...`), or select
  `--snapshot pinned`. `kb doctor` reports this ahead of time as the `snapshot-engine`
  check (`fail` when the revision `--snapshot auto` selects needs another engine, `warn` for
  the other of approved tip and host pin). For a KB checkout without engine sources update
  the installed kb instead (`kb self update`).

## SNAPSHOT_NOT_FOUND

* **Symptom** (exit 22): `revision <rev> does not resolve to a commit in the KB checkout or mirror`, `no approved revision is known (offline, and nothing was fetched before)`, or `the host has no KB pin` / `no host repository was detected, so there is no KB pin`.
* **Fix**: fetch the revision in the KB checkout; run once online (`kb sync`); run
  `--snapshot pinned` from inside the host (or pass `--host <dir>`); or choose another
  `--snapshot`.

## SKILL_OUTDATED

* **Symptom**: `error[SKILL_OUTDATED]: the caller's skill targets skill protocol 99, this engine serves 3` (exit 23), `details = {"caller": 99, "engine": 3}`.
* **Cause**: generated skills pass `--skill-protocol <n>`; the KB's engine changed the skill
  protocol since the agent loaded its instructions.
* **Fix**: re-read the installed `SKILL.md` (or start a new session so the harness reloads
  it). If the installed skill itself is old, regenerate it: `kb integrate --generate
  --apply` in the KB, then `kb integrate --apply` in the host, and commit through
  review.

## CONTEXT_INCOMPLETE

* **Symptom**: `context` prints the full result and exits 30; `error.message` is
  `context is <status>: <reasons>` and `error.details.reasons[]` lists the codes below.
* **Rule**: use what was delivered, but never call it complete; state which reasons apply.

| reason | fix |
|---|---|
| `FRESHNESS_UNVERIFIED` | you ran `--offline`; re-run online when possible (then exit 0 if nothing else is missing) |
| `WORKING_TREE` | `--snapshot working-tree` is for authoring; use an approved snapshot for final answers |
| `NOT_APPROVED` | the selected revision is not reachable from the approved tip; merge it through review or select `latest`/`pinned` |
| `APPROVAL_UNKNOWN` | no approved tip is known to compare with; run once online (`kb sync`) |
| `REPO_UNKNOWN` | pass `--repo <id>`, or make the host identifiable: a registry `remotes` entry matching the host's remote URL, or `repo = "<id>"` in the host's `.kb.toml` |
| `DIAGNOSE_SCOPE_PROVISIONAL` | path-free diagnosis only proposes candidate knowledge; confirm the files involved and re-run `context` with `--path`/`--module` or `--changed` before editing |
| `AS_OF_UNDATED` | `--as-of` withheld accepted records without an `introduced` bound (`--explain` lists them); add `introduced` dates or commits through review, or treat the slice as partial |
| `AS_OF_BOUND_UNRESOLVED` | `--as-of` withheld accepted records scoped to other repositories, because their commit bounds cannot be resolved in this host (`--explain` lists the temporal exclusions); replay from the repository those records name, or give cross-repository knowledge date bounds in the KB through review |
| `UNDETERMINED_OBLIGATIONS` | name what you change: `--path <file>` (a directory that maps to no module gives the warning `PATH_SCOPE_UNKNOWN`), `--module`, `--feature`, or `--changed`; filenames and symbols named in `--task` (reported in `scope.inferred_paths`) never establish module scope on their own; `undetermined[]` lists the obligations that may apply |
| `DEPENDENCY_VERSION_UNDETERMINED` | pass `--host-version <repo>=<x.y.z>` for the repo named in the message (only the identified host repo's version is read automatically, from its registry `version_file`) |
| `SETTING_CONFLICT` | the most specific applicable overrides of one setting (none strictly more specific than another) disagree; narrow the scope, and fix the overrides in the KB through review (`validate` reports them as `OVERRIDE_AMBIGUOUS`) |
| `INCOMPATIBLE_DEPENDENCY` | a required record does not apply to the host version; check `--host-version`, then fix `applicability` or `requires` in the KB |
| `REQUIRES_MISSING`, `REQUIRES_NOT_ACCEPTED` | a required record is missing, `draft` or `superseded`: the knowledge base is defective; report it; maintainers fix it and `validate` catches it. A `deprecated` required record is delivered with label `deprecated` and the warning `REQUIRES_DEPRECATED` in `issues` and does not lower completeness |
| `SNAPSHOT_INVALID` | the snapshot has validation errors; run `kb validate` (add `--snapshot <rev>` to check that revision) and fix them through review |

Discovery from `--task` and from the host diff reports these entries in `issues`; they do
not change the status by themselves and replace the former `INVALID_INPUT` errors for a
task that names too many files and for a host patch over a Git adapter bound:

| issue | meaning | fix |
|---|---|---|
| `IDENTIFIER_AMBIGUOUS` (info) | a filename or symbol named in the task matches more than 8 files and supplies no candidate paths | name the file with `--path` |
| `INFERRED_PATHS_TRUNCATED` (warning) | the task named more than 64 files (the message gives the count); only the first 64 by path are listed and ranked, and all of them still add their modules and features to the scope | name the files with `--path` |
| `CHANGED_TEXT_SKIPPED` (info) | the host patch exceeded a Git adapter bound (8 MiB, the 30 s Git deadline or 1 MiB of Git diagnostics; the message names it); changed-text change-type hints were skipped | pass `--change-type` for explicit categories |
| `TRACKED_NAMES_SKIPPED` (info) | tracked filenames that are not UTF-8 or not safe relative paths were not used for discovery | name what you change with `--path` or `--module` |

## CONTEXT_BUDGET_EXCEEDED

* **Symptom**: `error[CONTEXT_BUDGET_EXCEEDED]: the header and mandatory knowledge need 3584 tokens-est but the budget is 100` (exit 31), `result = null`.
* **Cause**: mandatory units are never truncated; the header plus the mandatory tier does not
  fit `--budget` (default from `[context] default_budget`).
* **Fix**: re-run with `--budget` at least `details.required` in `details.unit`, or narrow
  the task scope. Do not proceed with partial obligations.

## VALIDATION_FAILED

* **Symptom**: `validate` prints its report and exits 40 (`validation failed: N error(s), M warning(s)`); or `doctor` exits 40 with `doctor: N check(s) failed: <ids>`.
* **Cause**: record, link, registry, override or routing-file errors (warnings too with
  `--strict`); with `--base <rev>`, removed ids (`ID_REMOVED`) or reused ids
  (`ID_KIND_CHANGED`). For `doctor`, a check has `status = fail` (for example `profile` on an
  uninitialized KB, `source` when the remote is not configured, or `snapshot-engine` when the
  revision `--snapshot auto` selects needs another engine).
* **Fix**: read `result.validation.diagnostics[]` (`code`, `path`, `record`, `message`),
  fix the files and re-run. `validate` checks the KB working tree by default; `--snapshot
  <sel>` checks a snapshot instead. For `doctor`, read `details` of the failing check.
  Validation errors take precedence over routing failures in the exit code.

### Doctor checks

`kb doctor` runs these checks in this order and prints `ok`, `warn`, `fail` or `skip` for
each; any `fail` makes it exit 40. It only reads the checkout and the host (plus kb's own
caches) and contacts the remote only with `--online`; `--online` together with `--offline`
is `INVALID_INPUT` (64) and fetches nothing.

| check | reports | when it is not `ok` |
|---|---|---|
| `git` | Git version against `min_git` | install a newer Git |
| `kb-root` | KB root and `core/release.toml` versions | — |
| `runtime` | the runtime `kb` selected (`BUILD-INFO`), or that the installed `kb` serves a checkout without engine sources | run through `kb`, not a copied binary; `warn`: only part of the engine sources is there |
| `profile` | the profile config (`fail` before `init`) | [initialize](#project_not_initialized) or fix `project/project.toml` |
| `knowledge` | working-tree validation counts | `kb validate` |
| `source` | the remote and the approved tip: `approved tip <rev>` when this run fetched it (`--online`), else `last known approved tip <rev>`; local `HEAD` ahead/behind | add the remote; `kb sync` when the tip was never fetched |
| `freshness` | only with `--online`: the fetch of the approved ref | [FRESHNESS_UNVERIFIED](#freshness_unverified) |
| `host`, `host-repo` | host detection and its registry repo | run from the host or pass `--host`; add `remotes` or `.kb.toml repo` |
| `host-pin` | the pin against the (last known) approved tip and what `--snapshot auto` then does: with `.kb.toml selection = "pinned"` it reads the pin, with `"latest"` the approved tip, without a selection (or with `"auto"`) it returns `UPDATE_REQUIRED` (pin behind, ahead or diverged) | update the pin through review, pass `--snapshot pinned` (or `latest`, suggested only when this engine can read the approved tip), or set `selection` |
| `snapshot-engine` | `core/release.toml` of the approved tip and of the host pin, read from the mirror, against this engine | `fail`: the revision `--snapshot auto` selects needs another engine, so every reading command returns `UPDATE_REQUIRED` ([fix](#update_required)); `warn`: only the other revision does; `skip`: no tip or pin is known yet (`kb sync`) |
| `index` | cache statistics and `PRAGMA quick_check` | `warn` after a rebuild or recovery; `fail`: `kb index --rebuild` |
| `tools` | the tool registry (`<profile>/tools.toml` or the built-in defaults) and which tool would answer each routed request here | `fail`: the registry is invalid or nothing available answers a request; `warn`: symbol requests answer only lexically (git grep) or a check program is missing ([tools](#tool_unavailable-and-toolstoml)) |
| `code-index` | the live CodeGraph index of the code root, when a routed `codegraph` tool is available | `warn`: no index for exactly this root (`codegraph init --yes <root>`) or an incomplete one (`codegraph index <root>`), or the project capability that runs that command (`kb run <capability>`); `skip`: no routed codegraph tool is available |
| `skill`, `bundle` | installed skill protocol in the host; generated bundle drift | [DRIFT_DETECTED](#drift_detected); `bundle` is `skip` in a checkout without engine sources and `core/skills` |
| `engine` | engine-owned paths against the recorded upstream base | [ENGINE_DIVERGED](#engine_diverged); `skip` in a checkout without engine sources |

## ROUTING_TESTS_FAILED

* **Symptom**: `validate` exits 41 with `N routing case(s) failed`; `details.failed[]` names `<file>#<case>`.
* **Cause**: a golden case in `project/routing-tests/*.toml` no longer holds (an expected
  mandatory id is missing, a forbidden id appears, or the status differs). Case statuses
  ignore snapshot provenance (freshness, working tree).
* **Fix**: compare `result.routing.cases[].failures` with `mandatory` and `included`; fix
  the records (scope, links) or the case in the same reviewed change. `--no-routing` skips
  the fixtures for a quick check only.

## DRIFT_DETECTED

| where | meaning | fix |
|---|---|---|
| `kb schema --check` | `core/schemas/*.schema.json` differ from the Rust model | maintainers: `kb schema --write`, review, commit |
| `kb integrate --generate --check` (KB) | `project/skill-config/generated/` differs from `core/skills` + `project/skill-config/skill.toml` | `kb integrate --generate --apply` in the KB, commit through review |
| `kb integrate --check` (host) | installed skill files or managed blocks differ from the committed bundle | `kb integrate --apply` in the host, commit |

`doctor` reports the same states as warnings (`bundle`, `skill`).

## CONFLICT

* **Symptom**: `integrate --apply` exits 45: `1 generated file(s) or block(s) were modified outside kb; nothing was written`, `details.conflicts[]` = `{path, block, reason}`.
* **Cause**: someone edited a generated file (for example `.claude/skills/kb/SKILL.md`) or
  the text between `<!-- kb:begin <name> -->` and `<!-- kb:end <name> -->` after kb installed
  it (tracked in `.kbw/integration.lock`). Text outside managed blocks is never touched.
* **Fix**: move the local edits into the KB (`notes` in `project/skill-config/skill.toml`),
  regenerate, then `integrate --apply`. Only when the edits may be discarded, `integrate
  --apply --force`. Agents must not pass `--force` on their own.

`propose submit` exits 45 when the submission would duplicate or overwrite knowledge;
nothing is written:

* **The id already exists elsewhere**: at several local paths, or at one local path while
  the selected snapshot has it at a different path. Submission never creates a second
  copy; resolve the duplicate through review first.
* **`<path> is committed with text that differs from the approved record in the selected snapshot`**:
  usually a draft that revises an already approved record on an unmerged KB proposal
  branch. Submit from that branch with `--snapshot working-tree --offline`, so the branch's
  own records are the base (see [knowledge-lifecycle.md](knowledge-lifecycle.md#find-the-gaps-and-prepare-a-draft));
  otherwise update the KB checkout to the selected snapshot.
* **`the KB checkout does not contain the approved record <path> from the selected snapshot`**:
  the checkout is clean but behind the snapshot, for example a proposal branch created
  before that record was accepted. Update the KB checkout to the selected snapshot, then
  submit again.
* **`<path> has uncommitted changes`**: edit and validate that draft file directly.
* **`<path> has local changes; submission will not overwrite them`**: the destination
  differs from HEAD in a way Git has not recorded, for example the record file was deleted
  from the working tree while HEAD still has it, or the KB checkout has no commit yet. It
  also appears when the default draft path already holds a file that is not this record.
  Restore or commit that change (or move the file) first.
* **`identical knowledge already exists under another id`**: revise the existing record
  (`details.duplicates`).
* **`<path> changed after validation`** (on `--apply`): run the submission again.

## ENGINE_DIVERGED

* **Symptom**: `update divergence` exits 43: `N engine-owned path(s) diverge from upstream <rev>`, `details.diverged[]` = `{path, status}`; `doctor` shows `engine` as a warning.
* **Cause**: a path listed in `core/release.toml` `engine_paths` differs (committed or not)
  from the upstream base recorded in `project/upstream.toml` `revision`. In a checkout
  without engine sources a missing file is no difference (`absent` counts them).
* **Fix**: revert the change and make it upstream, then take it with `kb update prepare`; or,
  for an intentional downstream patch, declare it in `project/upstream.toml`:

  ```toml
  [[engine_patches]]
  path = "core/cli/src/some_file.rs"
  reason = "why this downstream must differ from upstream"
  ```

## IMPACT_UNACKNOWLEDGED

* **Symptom**: `impact --check` exits 44: `8 affected record(s) and 1 file(s) with unknown coverage are not acknowledged: ...`; the result still lists `affected[]` and `unknown_coverage[]`.
* **Cause**: the diff touches knowledge-linked or unknown-coverage files and neither updates
  the KB pointer nor carries a valid acknowledgement. Unknown coverage means no record is
  linked to a file; it does not mean documentation is unnecessary.
* **Fix**: add exactly one block to the merge request description (templates in
  `core/templates/mr/`) and pass the description file with `--statement <file>`:

  ```text
  <!-- kb-impact:v1
  kb_change = "none"            # none | linked | included
  reason = "Pure refactoring; no behavior or contract changes."
  # kb_revision = "<KB commit>" # linked: kb_revision and/or change_id
  # change_id = "<shared id>"
  -->
  ```

  `reason` must be non-empty; `linked` needs `kb_revision` (7–64 hex characters) and/or
  `change_id`; unknown keys, empty optional values and a second block are rejected;
  `none` fails when the diff updates the KB pointer. A malformed block is a hard error:
  `IMPACT_UNACKNOWLEDGED` with `--check`, `INVALID_INPUT` without. kb checks presence and
  shape only; reviewers judge the reasoning. On GitLab, editing the description does not
  start a pipeline; re-run the merge request pipeline after fixing the block.

## CHECKS_FAILED

* **Symptom**: `kb check` prints its answer and exits 46:
  `error[CHECKS_FAILED]: 2 check(s) failed: lint, knowledge`; `details.failed[]` names each
  failed check (a registry tool id, `knowledge` or `probes`).
* **Cause**, one or more of:
  * a `command` tool whose `paths` match a changed file exited non-zero (`failed (exit N)`),
    was killed or exceeded its deadline (`error: ...`), or its program is not an
    executable file on this machine (`not run: ...`);
  * knowledge files of this profile changed and validating them found errors;
  * with `--base` in a host repository, a probe declared by a record failed (the same
    evaluation as `kb verify --diff <base>`).
* **Fix**: read the `output` lines of the failed check (the lines that locate the problem
  and the end); all of its output is in the file named by `full output of <check>:`. Then
  fix the code or the knowledge and run `kb check` again. `--plan` lists what would run
  without running anything. For knowledge errors run `kb validate`; for probes,
  `kb verify --diff <base>`. A missing program is installed by the user or removed from
  the registry through review. Never weaken a check or edit `tools.toml` to make it pass.

`kb check <file>` exits 16 (`NOT_FOUND`) when a named file is neither in the work tree nor
at `HEAD`; `details.missing[]` lists them. Names are relative to the current
directory or to the root of the checkout.

## COMMAND_FAILED

* **Symptom**: `kb run <capability>` prints `output` lines and exits 47:
  ``error[COMMAND_FAILED]: `unit-tests` exited 101``.
* **Cause**: the command itself ran and ended with an exit code outside its `ok_exit`, was
  killed by a signal, or exceeded its deadline. kb and the tool registry work.
* **Fix**: the answer shows the lines that locate the failure and the end of the output;
  `full output of <tool>: <path>` names the file with all of it, so the command need not
  run again to be read. For a deadline, raise `timeout_seconds` of the tool through review.
  A tool for which another exit code is a normal answer lists it in `ok_exit`.
* **Exit 129, 130 or 143** without an answer: kb was told to stop (`SIGHUP`, `SIGINT`,
  `SIGTERM`), or the process that started it disappeared (129), and it ended the command.
  stderr names the log of the output until then. Use `nohup`, or `&` in a script, for
  a command that has to outlive its shell.

## TOOL_UNAVAILABLE and tools.toml

* **Symptom**: `sym`, `callers`, `impact <symbol>`, `doc <symbol>` or `find` exits 65:
  ``error[TOOL_UNAVAILABLE]: no connected tool could answer `sym`: <tool> skipped: <reason>; <tool> failed: <message>``;
  `details = {"capability": ..., "attempts": [...]}` lists why each tool of the route was
  skipped or failed; an empty route says `(the route is empty)`.
* **Cause**: no tool of the route is installed and working for this code root: the program
  is not on `PATH` (or not at its `{kb}/`/`{host}/` path), `--version` failed, the CodeGraph
  index is missing, or every tool failed. A route listed in `tools.toml` that names only
  unavailable tools gives the same error; `--tool <id>` limits the route to one tool.
* **Not this error**: a tool that runs but does not find the symbol hands over to the next
  one, and when none finds it the command prints its best answer and exits 16 (`NOT_FOUND`).
* **`codegraph sync did not finish in N s`**: the index has more to catch up with than one
  lookup, with its wait for the sync of a parallel one, may take. Run the command the message
  names once, or raise the tool's `timeout_seconds`. `codegraph sync exited 1: ... could not acquire the file lock` means
  another process kept the index busy for more than 20 seconds.
* **Fix**: run `kb tools` (each tool, its version and why it is unavailable) and
  `kb doctor` (checks `tools` and `code-index`). Installing a tool or creating its index is
  the user's decision; kb never creates a tool index. For CodeGraph, create the index once
  per checkout with `codegraph init --yes <host root>` and keep `.codegraph/` out of Git
  (for example in `.git/info/exclude`). Meanwhile read the source directly.

An invalid `<profile>/tools.toml` (unknown field, unknown adapter, duplicate id, a route
naming an undeclared tool or one whose adapter cannot answer it, a `timeout_seconds`
outside 1..3600, or a file that is not UTF-8) stops every agent command with
`CONFIG_INVALID` (exit 11); `details.problems[]` lists each problem. `kb validate` reports
the same file as the error diagnostic `TOOLS_INVALID`, and `kb doctor` fails its `tools`
check. Fix the file through review; the format is in
[agent-cli.md](agent-cli.md#tool-registry).

## commit-msg hook

The optional host hook `core/templates/ci/hooks/commit-msg` (see
[downstream.md](downstream.md#6-ci-and-merge-request-templates)) runs `verify --only
commit-message --only branch-name` on the index Git is committing and the pending message,
and exits with verify's code.

* **Which KB revision it reads**: `KB_SNAPSHOT`, when set, is passed as-is. Otherwise, if
  `.kb.toml` at the host root declares a `selection` key, the hook passes `auto` (the
  engine honors that selection). Otherwise, if the host pins the KB (`HEAD` has a gitlink,
  mode `160000`, at the KB path, or `.kb.toml` declares `pin`), the hook passes `pinned`.
  Otherwise it passes `auto` (the approved tip). `KB_OFFLINE=1` adds `--offline`.
* **`FRESHNESS_UNVERIFIED` (20) while offline**: set `KB_OFFLINE=1`; host CI still verifies
  freshness.
* **`UPDATE_REQUIRED` (21), `SNAPSHOT_NOT_FOUND` (22)**: the same causes as for any reading
  command ([update required](#update_required), [snapshot not found](#snapshot_not_found)).
  Without `KB_SNAPSHOT` or a `.kb.toml` `selection`, the rule above never asks for a pin
  the host lacks, nor for `auto` while a pin exists.
* **A message rejected although CI accepts it**: Git runs the hook before it cleans the
  message up, so the hook cleans it as Git will (scissors cut, comments stripped when Git
  strips them). When `GIT_EDITOR` is exactly `:` the hook cannot tell whether Git will strip
  comments, so it checks both the whitespace-cleaned and the comment-stripped message and
  rejects only if both fail (CI on the committed message stays authoritative). A message
  of only comments is checked whitespace-cleaned, because Git aborts an empty message, so
  it is rejected when the comment lines fail the pattern. The `git commit --cleanup=<mode>`
  and `--allow-empty-message` flags are invisible to hooks. To skip the editor, use
  `GIT_EDITOR=true`, not `:`.
* **The hook never runs**: it usually lacks the executable bit. The template is mode
  `100755`; keep that mode when installing it (`chmod +x`), in the directory Git reads hooks
  from (`git config core.hooksPath`, default `.git/hooks`).

## UNSUPPORTED_SCHEMA_VERSION and MIGRATION_FAILED

* `UNSUPPORTED_SCHEMA_VERSION` (13): a config, registry or record uses a document schema this
  engine does not serve, `migrate --to` names an unsupported target, or `update check`
  finds project schemas the upstream cannot migrate. Run `kb migrate` (dry-run with a
  diff) and `kb migrate --apply`; for upstream updates, go through an intermediate
  release whose `migrates_from` covers the project schema. See
  [core/migrations/README.md](../core/migrations/README.md).
* `MIGRATION_FAILED` (52): a transform or the verification of its output failed; nothing was
  written. The message lists every failing file; fix them or report the migration bug.

## RUNTIME_INCOMPATIBLE

* **Symptom** (exit 50, with a JSON envelope): `the running kb binary does not match the local engine manifest`, `details.mismatches[]` = `{field, manifest, runtime}`.
* **Cause**: a runtime binary was started directly for a checkout whose engine it is not (engine
  selection never does that), or a kbw-era runtime built from other sources. In a KB checkout
  without engine sources: the installed `kb` has other contract versions than its
  `core/release.toml`. In a checkout with only part of them: the installed `kb` is another
  engine version, and no runtime can be built for the checkout.
* **Fix**: run plain `kb`, which selects the engine built from the checkout's own engine
  sources; `kb engine info` shows which runtime serves it. If that runtime is missing, `kb`
  says so ([RUNTIME_NOT_BOOTSTRAPPED](#runtime_not_bootstrapped)). For a checkout without
  engine sources update kb (`kb self update`) when it is the older one, else update
  `core/release.toml`, `core/templates` and `core/skills` together through review. Restore
  partial engine sources from the upstream revision, or remove them all (`core/cli`,
  `core/providers`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`).

## UPDATE_CONFLICT and UPDATE_FAILED

* `update check` exits 51 when merging the upstream ref would conflict
  (`details.conflicts`); nothing is written.
* `update prepare` exits 51 when the merge in its worktree conflicted, or 53 when a step
  (`bootstrap`, `migrate`, `integrate`, `validate`, or the merge itself) failed. `details`
  carries `branch`, `worktree` (under `.cache/update/`), the failing `step`, `command`,
  `exit_code` and the tail of the `output` (for conflicts: `conflicts` and `next_steps`).
  The worktree is kept for inspection and the main checkout is not modified.
* A conflict in `project/README.md` alone, the placeholder `kb init` replaced, does not stop
  either command: your version is kept and listed as `resolved`.
* A downstream without engine sources gets a conflict for every engine file it removed and
  the upstream changed: remove them again
  ([downstream.md](downstream.md#2-create-the-downstream)). New files in engine
  directories it removed are left out and listed as `left_out`.
* **Fix**: resolve in the worktree (kb never resolves semantic conflicts), commit, run
  `kb migrate --apply`, `kb integrate --generate --apply` and `kb validate` there,
  and set `revision`/`ref` in `project/upstream.toml`; or discard the attempt:
  `kb update abandon <branch>` is a dry-run that shows the commit, the worktree, how many
  files in it are uncommitted (`dirty`) and how many commits are not in `HEAD`;
  `kb update abandon <branch> --apply` removes the worktree and deletes the branch. A
  worktree with uncommitted, untracked or conflicted files (for example right after an
  `UPDATE_CONFLICT`) is refused with `CONFLICT` (45) unless you add `--force`
  (`--apply --force`). Only `kb-update/*` branches with a worktree under `.cache/update/` are
  removed; the printed commit lets you recreate the branch (`git branch <name> <commit>`).

## INDEX_ERROR and index recovery

The SQLite index under `.cache/index/<profile>.sqlite` is derived data; Git-tracked text is
the source of truth.

* **Automatic rebuild**: an index whose metadata differs or lacks a key (written by another
  engine, index schema, table layout or parser version, or before a metadata key existed) is
  rebuilt in place and reported as info `INDEX_REBUILT`; no file is moved aside.
* **Automatic recovery**: a damaged file (corrupt or not a database, a database without kb
  metadata, unreadable metadata, a missing table) or damage found at query time is moved
  aside to `<profile>.sqlite.corrupt-<pid>-<nanos>`, the snapshot is rebuilt and the query is
  retried once. It is reported as `kb: warning[INDEX_RECOVERED]` on stderr and in
  `meta.diagnostics`. The moved-aside files may be deleted after inspection.
* **`INDEX_ERROR` (61)**: recovery did not help, or the database is locked longer than the
  30 s busy timeout, or the cache directory is not writable. Retry once; then
  `kb index --rebuild`; check permissions of `.cache/`. Deleting `.cache/index/` is safe.
* **`IO_ERROR` (62) "`<path>` changed while it was being read"**: a working-tree file changed
  during the call; nothing was stored. Run the command again.

## Runtime and installation

`kb engine info` shows the installed `kb` (version, target, path), the runtime store, the
checkout it found (and how: `--root`, `KB_ROOT`, the checkout itself or a `.kb` mount), the
checkout's engine fingerprint and which runtime serves it (`this-binary`, `store`, `legacy`
for one the retired `kbw` built, or `missing`). For a checkout without engine sources there
is no fingerprint: the status is `this-binary` or `incompatible`, and `engine bootstrap`,
`install` and `fingerprint` answer `CONFIG_INVALID` because there is nothing to build or
install. These errors are ordinary protocol errors:
an envelope in JSON mode, `error[<CODE>]: ...` on stderr otherwise.

### No KB in a linked work tree

* **Symptom** (exit 11, `CONFIG_INVALID`): `the linked work tree <dir> has no KB checkout of its own; the one of the enclosing checkout, <kb>, is not used for it`.
* **Cause**: `git worktree add` created the work tree inside another checkout and its `.kb` is
  empty (submodules are not checked out in a new work tree) or missing. The same holds in a
  submodule or clone inside that work tree. Older versions of `kb` silently read the
  enclosing checkout's KB, which may be another revision than this work tree pins.
* **Fix**: `git -C <dir> submodule update --init -- .kb`, or choose the KB explicitly with
  `--root <kb>` or `KB_ROOT`; the pin is then still read from this work tree's `HEAD`.

### RUNTIME_NOT_BOOTSTRAPPED

* **Symptom** (exit 54): `no runtime for engine 0.1.0 (fingerprint <fp>) of the KB checkout <root>; normal commands never build or download an engine`.
* **Cause**: the installed `kb` was not built from the checkout's engine sources and no
  runtime for their fingerprint exists in the store: first use of a checkout whose engine
  differs from the installed `kb`, an edit of an engine build input, or a KB checkout moved
  to another engine revision (for example a submodule update). Normal commands never build or
  install an engine implicitly.
* **Fix** (an explicit decision, not something an agent does unasked):
  * `kb engine install`: the release archive of the checkout's `engine_version`, verified
    against that release's `SHA256SUMS` (works when the checkout's engine is that release
    unmodified; an explicit archive is `kb engine install <archive|https-url> --sha256 <hex>`);
  * `kb engine bootstrap`: builds the checkout's engine from source with the pinned toolchain
    (`cargo build --release --locked -p kb`), smoke-tests and activates it (the only way for
    engine patches or local engine edits);
  * or install a `kb` of the checkout's engine version (`kb self update --version <x.y.z>`),
    which then serves the checkout itself;
  * CI may set `KB_AUTO_BOOTSTRAP=1` to allow implicit source builds.

### TOOLCHAIN_MISMATCH

* **Symptom** (exit 56): `rustc <x> is not the pinned toolchain 1.98.1 (core/release.toml rust_toolchain) ...`
* **Cause**: the `rustc` selected in the KB root is not `rust_toolchain` from
  `core/release.toml` (which equals `rust-toolchain.toml`), and rustup, if it is there, does
  not have that release installed. (Another `rustc` in front of rustup's on PATH is fine as
  long as rustup has the pinned one: kb then builds through `rustup run`.)
* **Fix**: install the pinned toolchain (`rustup toolchain install <version>`; kb never
  installs one), or install a release runtime instead. `KB_ALLOW_TOOLCHAIN_MISMATCH=1` builds anyway and prints
  `warning[TOOLCHAIN_MISMATCH]`; such a runtime is not the reproducible build.

### ARTIFACT_INVALID

* **Symptom** (exit 57): `...; the active runtime is unchanged` (`engine install`) or `...; the installed kb is unchanged` (`self update`).
* **Causes** (from the message): `sha256 mismatch ... (nothing was extracted)`; a checksum file
  without exactly one entry for the archive name; an unsafe entry (absolute, `..`, link,
  device) or entries outside `kb-<version>-<target>/`; a missing `kb` or `BUILD-INFO`;
  `BUILD-INFO engine_version/target/fingerprint is '...' but '...' is needed` (the archive
  was built from other engine sources or for another platform); a failed smoke test; no
  archive for this platform in the release.
* **Fix**: get the archive and digest for exactly this engine version and target from the
  same release; never bypass digest verification. If no matching archive exists (for
  example a downstream with engine patches, whose fingerprint differs), bootstrap from
  source.

### Other runtime errors

* `BOOTSTRAP_FAILED` (55): cargo missing or failed, the engine inputs changed during the
  build, or the built binary failed the smoke test (it must report this engine version and
  fingerprint through `kb --json version`). An earlier runtime is intact; do not retry in a
  loop.
* `PACKAGE_FAILED` (58): `kb engine package` could not build, smoke-test or write the archive.
* `DOWNLOAD_FAILED` (66): `curl` is missing (it ships with Windows 10 and later and macOS),
  there is no network, or the release or asset does not exist. Pass a downloaded archive
  explicitly, or point `KB_RELEASES_URL` at a mirror or a local directory with the release
  layout (`download/v<version>/<file>`, `latest/download/<file>`).
* `RUNTIME_INCOMPATIBLE` (50) naming a runtime "selected for engine fingerprint ...": the
  store holds a wrong binary under that fingerprint. Remove that runtime directory and run
  `kb engine bootstrap` or `kb engine install` again.
* `RUNTIME_INCOMPATIBLE` (50) "stopped after 5 engine selections in a row": the runtime starts
  `kb` again. Either it is a script and not an engine (replace it as above), or a script or
  hook that an old engine runs calls `kb` in a loop.

### Installing and updating kb

* `install.sh` / `install.ps1` refuse to replace an existing `kb` that is not a kb binary (a
  wrapper script, say): move it away or pass `--force` / `-Force`. A personal wrapper named
  `kb` that runs `<checkout>/kbw` makes the deprecated forwarder stop with `KBW_LOOP`;
  replace the wrapper with the real `kb`.
* `kb self update` needs write access to the directory of the installed binary; installs
  managed by a package manager are refused (update them there). On Windows the replaced
  `kb.exe` is renamed aside (`.kb.exe.old.N`) and removed by the next update.
* The runtime store can be deleted at any time; runtimes come back with `kb engine install`
  or `kb engine bootstrap`. Its location: `KB_RUNTIME_DIR`, else `%LOCALAPPDATA%\kb\runtime`,
  `$XDG_DATA_HOME/kb/runtime`, `~/Library/Application Support/kb/runtime` (macOS) or
  `~/.local/share/kb/runtime`.

## macOS: bundled SQLite build cannot find system headers

`rusqlite` is built with the `bundled` feature, which compiles SQLite from source. When the C
compiler cannot find the macOS SDK headers, export the SDK path before running Cargo
yourself:

```sh
export SDKROOT="$(xcrun --show-sdk-path)"
cargo test --workspace --locked
```

`kb engine bootstrap` (and `kb engine package`) sets `SDKROOT` this way automatically on macOS
when it is unset and `xcrun` is available.

## kb-eval: isolation canary failed on Linux

* **Symptom**: a `kb-eval` stage, or the upstream CI replay isolation smoke, fails with
  `isolation canary failed; no agent was started`, and the probe stderr it quotes contains
  `bwrap: setting up uid map: Permission denied` or `loopback: Failed RTM_NEWADDR`.
* **Cause**: Ubuntu's AppArmor restriction on unprivileged user namespaces
  (`kernel.apparmor_restrict_unprivileged_userns = 1`, for example on Ubuntu 24.04) stops
  bubblewrap from setting up its namespaces. The replay kit fails closed; it never runs a
  stage unsandboxed.
* **Fix** (an administrator action): grant `userns` to bubblewrap alone with a binary-scoped
  AppArmor profile, as the upstream CI does, then check that the probe succeeds:

  ```sh
  printf '%s\n' 'abi <abi/4.0>,' 'include <tunables/global>' \
    'profile kb-eval-bwrap /usr/bin/bwrap flags=(unconfined) {' '  userns,' '}' \
    | sudo tee /etc/apparmor.d/kb-eval-bwrap >/dev/null
  sudo apparmor_parser -r /etc/apparmor.d/kb-eval-bwrap
  bwrap --unshare-all --die-with-parent --ro-bind / / /bin/true
  ```

  Never lower the host-wide sysctl to make a run pass. See
  [core/eval/README.md](../core/eval/README.md#isolation-and-execution).

## Offline recovery

What works without network access, and what it means:

| need | command | result |
|---|---|---|
| context from the last verified state | `--offline` (any reading command) | uses the approved revision last fetched into the mirror (`.cache/git/<hash>.git`, ref `refs/kb/approved`), else the KB checkout's remote-tracking ref; `freshness = unverified`, so `context` is at best `partial` (exit 30, full result printed) |
| the knowledge the host pins | `--offline --snapshot pinned` | the host's gitlink or `.kb.toml pin`; still `freshness = unverified` |
| authoring before a push | `--offline --snapshot working-tree` | the KB working tree; `WORKING_TREE` and `FRESHNESS_UNVERIFIED` reasons |
| validation | `kb validate` | reads the working tree; never fetches |
| index maintenance | `kb index` | never contacts the remote |
| diagnosis | `kb doctor` | fetches only with `--online` |
| runtime | `kb engine install <local-archive> --sha256 <hex>` | works offline; a source bootstrap needs the crates in the Cargo cache (build once online, or set `CARGO_NET_OFFLINE=true` with a warm cache) |

* Prime the mirror while online with `kb sync` (or any reading command). When neither the
  mirror nor the KB checkout's remote-tracking ref knows the approved tip, `--offline` with
  `latest` fails with `SNAPSHOT_NOT_FOUND`.
* Report unverified freshness to the user; it is never upgraded to `complete`.
* The mirror is keyed by the source identity and the approved ref: after changing the remote
  URL the next online call creates a new mirror.
* Operational detail: [snapshots-and-trust.md](snapshots-and-trust.md#offline-work-and-recovery)
  and [downstream.md](downstream.md#10-offline-and-failure-recovery).

Cache contents (under `$KB_CACHE_DIR`, default `<kb>/.cache/`; `engine-stamp` and
`cargo-target/` are always under `<kb>/.cache/`; all git-ignored, never part of review;
runtimes live in the per-user store, see [runtime and installation](#runtime-and-installation)):

| path | content | removal |
|---|---|---|
| `engine-stamp` | warm-path stamp of the engine fingerprint | costs one re-hash |
| `runtime/<fingerprint>/` (`kb`, `BUILD-INFO`) | runtimes the retired `kbw` built; still used for their fingerprint | then that fingerprint needs `kb engine bootstrap` or `kb engine install` (into the store) |
| `git/<16 hex>.git` | isolated mirrors of the approved ref | the offline fallback is lost until the next online call |
| `index/<profile>.sqlite` (+ `-wal`, `-shm`, `.lock`, `.corrupt-*`) | derived index | rebuilt on the next read |
| `runs/<time>-<pid>-<n>-<tool>.log` | the full, unredacted output of `kb run` and `kb check` commands (on Unix readable only by you); about 30 are kept | harmless |
| `wt-stat-<profile>.json` | working-tree stat cache | harmless |
| `codegraph/<16 hex>.json` (+ `.lock`) | what the last complete CodeGraph sync of a code root saw | the next lookup syncs |
| `update/<branch with / replaced>/` (e.g. `update/kb-update-v0.1.1/`) | `update prepare` worktrees | use `kb update abandon <branch> --apply` instead (a dry-run without `--apply`) |
| `cargo-target/` | default Cargo target dir of source bootstraps (override with `KB_CARGO_TARGET_DIR`; a relative value is resolved against the current directory) | the next bootstrap rebuilds all dependencies |

## Reporting bugs

Security issues: follow [SECURITY.md](../SECURITY.md) (private reporting, not a public
issue). For other bugs, open an issue in the tracker of the upstream repository your KB was
forked from and include:

1. `kb engine info` and `kb --json version` (engine, contract versions, build
   fingerprint, target);
2. `git --version`, the OS and, for build problems, `rustc --version`;
3. the exact command and its complete output: the stdout envelope from `--json` plus stderr
   (the `kb:` progress and diagnostic lines matter);
4. `kb --json doctor` from the same directory;
5. for context or routing problems, a minimal synthetic reproduction: the synthetic example
   (`kb init --example synthetic-multirepo --apply` in a scratch checkout) or
   `kb-bench gen` output is ideal.

Before sharing, remove product knowledge and internal URLs. kb redacts credentials in Git
error text, but record content, paths and remote names from a downstream are your data.
`INTERNAL` (exit 1) is always a bug.
