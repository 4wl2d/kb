# KB architecture (engineering contract)

This document is the normative engineering contract for the `kb` engine. User-facing
guides in `docs/` explain the same behavior for authors and operators; when they
disagree, this document and the code win and the guide is a bug.

Versions described here: engine `0.1.0`, document schema `2` (reads `1` and `2`), CLI protocol `1`,
index schema `2`, skill protocol `3`, tool registry schema `1`, bootstrap manifest `1`; parser version `6` (code only,
`PARSER_VERSION` in `core/cli/src/versions.rs`).

## 1. Distribution model and ownership

* One **upstream** repository contains the engine (`core/`, `kb`, Cargo files),
  schemas, migrations, templates, shared skills, adaptation instructions and release
  machinery. It contains no real third-party project data; `project/` holds only a
  README explaining the uninitialized state.
* Each product creates exactly one **downstream** fork/private copy that keeps upstream
  Git history. The downstream holds the engine *and* the product knowledge
  (`project/`). One downstream may describe many host repositories.
* The downstream is mounted into each host repository as a Git submodule (conventional
  path `.kb`) or used as a separate checkout. Users run `kb`; there is no global
  `kb` binary to manage.
* Engine-owned paths are listed in `core/release.toml` (`engine_paths`). Project-owned
  paths: `project/`. Engine changes flow through upstream; project adaptation flows
  through `project/`. `kb update divergence` reports unintended engine drift against
  the recorded upstream base (`project/upstream.toml`). The root `SECURITY.md` is
  engine-owned; a downstream publishes its own policy at `.github/SECURITY.md` (outside
  `engine_paths`), rendered from `core/templates/security/SECURITY.md.tmpl`.
* Process conventions (GitFlow etc.) are not hard-coded into the executable.

## 2. Repository layout

```
install.sh, install.ps1   installers of the kb command from a GitHub release (macOS/Linux, Windows)
kbw                       deprecated POSIX forwarder to `kb` (removed in a later release)
Cargo.toml / Cargo.lock   workspace (core/cli, core/benchmarks, core/providers, core/eval)
rust-toolchain.toml       pinned toolchain
core/cli/                 crate `kb`: library + `kb` executable (engine selection in src/launcher/,
                          build.rs compiles the engine fingerprint in)
core/schemas/             generated JSON Schemas (drift-checked by tests and `kb schema --check`)
core/migrations/          migration docs + synthetic legacy fixtures (code lives in core/cli/src/migrate.rs)
core/templates/           project skeleton, record templates, CI/MR templates, synthetic example
core/skills/              canonical skill instructions + references (rendered by `kb integrate --generate`)
core/maintainer-knowledge/ opt-in knowledge about kb itself (profile `maintainer`)
core/tests/               shared fixtures + routing evaluations used by core/cli/tests
core/benchmarks/          crate `kb-bench`: corpus generator + measurements
core/providers/           optional out-of-process ast-index / CodeGraph reference adapters
core/eval/                optional isolated, preregistered agent replay kit
core/release.toml         bootstrap/compatibility manifest (line-parseable)
project/                  project-owned knowledge (created by `kb init`)
.cache/                   generated (engine stamp, git mirror, SQLite index, command logs, Cargo builds); git-ignored
```

After `kb init --apply`:

```
project/project.toml            profile config (trusted config: namespace, source, trust)
project/registry/{owners,repos,modules,features,concepts,change-types}.toml
project/knowledge/<group>/*.md  typed records (groups are free-form directories)
project/tools.toml              tool registry: connected code tools, routes, check commands (§13)
project/skill-config/skill.toml project settings for generated skills
project/skill-config/generated/ rendered skill bundle (generated, drift-checked, committed)
project/routing-tests/*.toml    routing fixtures
project/ci/                    explicit pinned host inputs and team CI configuration
project/upstream.toml           upstream base (url parameter + revision) for divergence/update
project/README.md               replaced by init with a project README
```

Files named `README.md` inside knowledge roots are documentation and are never parsed as
records. Every other `*.md` file under a knowledge root must be a record. Non-`.md` files
under knowledge roots are ignored with a warning. Symlinks under knowledge roots are an
error (never followed).

## 3. Record format (document schemas 1 and 2)

A record is a Markdown file whose first line is exactly `+++`, followed by strict TOML
front matter, a closing line `+++`, then an optional Markdown body.

* Unknown fields, duplicate keys, wrong types and unknown enum values are errors.
* `schema` is `1` or `2`. Schema-2 fields are rejected in schema-1 files, including explicit
  empty/default values. Other versions: `UNSUPPORTED_SCHEMA_VERSION`. `kb migrate` upgrades
  `1` to `2` without changing facts, ids, status, comments or Markdown (ADR 0010).
* Body: optional explanatory Markdown split into sections by `## ` headings. Section id =
  slug of the heading (lowercase, alphanumerics kept incl. Unicode letters, other runs →
  `-`). Duplicate section slugs are an error. Text before the first `## ` heading is the
  `intro` section. Body sections are **non-normative**; a lint warning
  (`NORMATIVE_LANGUAGE_IN_BODY`) is emitted when a body contains RFC 2119 uppercase
  keywords (`MUST`, `MUST NOT`, `SHALL`, `SHALL NOT`, `SHOULD NOT`, `REQUIRED`).

### 3.1 Common fields

| field | type | rules |
|---|---|---|
| `schema` | int | `1` or `2`; new authoring uses `2` |
| `id` | string | `^[a-z][a-z0-9]*(-[a-z0-9]+)*(\.[a-z0-9]+(-[a-z0-9]+)*)+$`, ≤128 bytes; first segment = profile namespace |
| `kind` | enum | `policy feature invariant contract decision procedure reference gap` |
| `title` | string | 1..=200 chars, single line |
| `status` | enum | `draft accepted deprecated superseded` |
| `owner` | string | must exist in `registry/owners.toml` |
| `scope` | table | see 3.3 (required) |
| `selectors` | table | optional; see 3.4 |
| `links` | table | optional; see 3.5 |
| `applicability` | table | optional: `versions = { <repo> = "<semver req>" }` |
| `anchors` | array of tables | optional provenance anchors, see 3.6 |
| `introduced`, `retired` | string | schema 2: ISO calendar date or commit id; inclusive start, exclusive end; bounds use the same kind |
| `verified_at`, `review_by` | string | schema 2: ISO calendar dates; review deadline cannot precede verification |

### 3.2 Kind-specific fields

Normative content is typed and atomic. A `Statement` is
`{ id, level, text, conditions = [..], exceptions = [{ id, text }], verify = [..] }`
(`verify` is schema 2 only) with `level` in
`must must-not should should-not may`. Local ids (`statement.id`, exception ids, item ids,
setting names, party ids) match `^[a-z0-9]+(-[a-z0-9]+)*$` and are unique per record.
Exceptions that change an obligation's meaning must be typed `exceptions`; they are
rendered together with the statement and are never dropped by budgeting.

* **policy**: `rules: [Statement]`, `settings: [Setting]`, `overrides: [Override]`; at least one
  non-empty. `Setting = { name, type = integer|boolean|string|string-set, value,
  override = forbidden|stricter|any (default forbidden), stricter = lower|higher|true|false|superset|subset
  (required iff override = stricter; must fit the type), override_owners = [..], description }`.
  `Override = { target = "<policy-id>#<setting-name>", value, reason }`.
* **feature**: `feature` (registry feature id), `summary`, `behaviors: [Item]` (≥1),
  `boundaries: [Item]`. `Item = { id, text }`. A feature record is the compact document of
  one feature: `summary` is its purpose, `source` anchors with a `symbol` are its entry
  points, `boundaries` its known limits; invariants stay separate records. Validation
  warns `FEATURE_TOO_LONG` above 60 lines (§13).
* **invariant**: `statements: [Statement]` (≥1).
* **contract**: `parties: [{ id, repo, modules = [..], role }]` (≥2), `interface` (optional
  string), `obligations: [Statement + party]` (≥1; `party` must be a declared party id).
* **decision**: `context`, `decision`, `reasons` (≥1), `alternatives: [{ option, rejected_because }]`,
  `consequences`.
* **procedure**: `preconditions`, `steps: [Item]` (≥1), `expected` (≥1). Procedures are data;
  kb never executes them.
* **reference**: `summary`, `sources: [{ title, url?, path? }]`.
* **gap**: `gap = missing|ambiguity|contradiction`, `description`, `affects = [record ids]`,
  `questions = [..]`.

Schema 2 additionally permits `delivery = "always"|"scoped"` (default scoped) on policies
and invariants. Always delivery requires product scope without version or change-type
constraints. Features may add `states: [Item]`, `transitions: [{id,from,to,when}]` (endpoints
name declared states), `clocks: [string]`, `data_sources: [string]` and
`scenarios: [{id,given,expect}]`. Contracts may add the same scenarios and
`consumers: [{repo,path,symbol?}]`; consumer repos must exist. References may add
`terms: [{term,meaning,source}]` with unique normalized terms. All additions are optional;
descriptive feature models remain supplementary. New lists retain the 500-item limit.

Statements and obligations may declare `verify` arrays. Probe kinds are `commit-message`
and `branch-name` (pattern), `forbidden-import` (from/to path globs), `naming` and `banned-api`
(paths plus pattern). Regexes are validated with a bounded Rust regex compiler. Probes are
data, contain no executable command, and have no side effects during parsing or retrieval.
A probe glob with a `:` before any `/`, outside a `[...]` class or `{...}` group, is
repo-qualified (a `:` inside a class or group is pattern text, while `{mobile,web}:` is a
qualifier), and the text before that `:` must be a registry
repo id as written (`UNKNOWN_REPO`): an unknown or mistyped qualifier, including a case
change such as `Mobile:`, would never match and silently skip a blocking probe, so it
fails validation and `verify`.

### 3.3 Scope (mandatory applicability)

```toml
[scope]
product = false            # true => product-wide; then repos/modules/features must be empty
repos = ["mobile"]
modules = ["mobile.auth"]
features = ["login"]
change_types = []          # schema 2; optional change-category constraints
```

* `product = true` XOR at least one non-empty dimension (an accidental empty scope is an error).
* Semantics: **AND across dimensions, OR within a dimension**. Empty dimension = unconstrained.
* All ids must exist in the registry. Unsatisfiable combinations are errors (a module whose
  repo is not in `repos`; a feature whose repos do not intersect `repos`).

Task scope has, per dimension, either `Known(set)` or `Unknown`:

* repos: Known when `--repo` is given, the host repo is identified, or the task names a repo
  explicitly (a `repo:path` qualifier, the owning repo of an explicit `--module`, the single
  repo of an explicit `--feature` that declares exactly one repo); otherwise Unknown.
* modules: Known when `--path` or `--module` is given. A `--path` may name a file or a
  directory; it maps to the modules (and features) whose globs (a) match the path as given,
  (b) match its directory form `path/` (the module root), or (c) may match inside that
  directory: a glob whose literal directory prefix starts with `path/`, or, for a path that
  does not look like a file, a glob whose literal directory prefix is an ancestor of `path/`
  and whose remaining segments can descend into it (`app/src/main` may contain
  `app/src/**/auth/**`; wildcard segments are matched segment by segment, so
  `app/src/*/auth/**` does not reach `app/src/main/ui`; a `{...}` alternation counts as
  possible). Rule (c) over-approximates: such modules and features are candidates. When a
  path maps to no module, the dimension stays Known only if the path looks like a file (no
  trailing `/` and an extension on its last segment); otherwise modules and features are
  Unknown (warning `PATH_SCOPE_UNKNOWN`), module-scoped obligations are Undetermined and the
  result is `partial` — never silently dropped.
* features: Known when `--feature`, `--path` or `--module` is given (explicit features ∪
  features of resolved modules ∪ features whose `paths` match).

Record applicability: for every non-empty record dimension D: task D Known → applies in D iff
the sets intersect, otherwise NotApplicable(D); task D Unknown → Undetermined(D). Result is
NotApplicable if any dimension is, else Undetermined if any is, else Applies. Product-wide →
Applies. Version applicability (`applicability.versions`) is evaluated against host versions
(`--host-version repo=x.y.z` or the repo's `version_file`): a constraint is always checked
when a version for its repo is known; non-matching → NotApplicable(version). For mandatory
selection only, a constraint on a repo outside the Known task repos whose version is unknown
is skipped; records reached through `requires` check every constraint (unknown →
`DEPENDENCY_VERSION_UNDETERMINED`, partial; mismatch → `INCOMPATIBLE_DEPENDENCY`, conflict),
including a record that is also mandatory by its own scope (re-checked once; it stays in the
mandatory tier and gets the label `version-undetermined` or `version-incompatible`).

### 3.4 Selectors (relevance only)

```toml
[selectors]
paths = ["app/src/**/auth/**", "backend:src/api/**"]   # optional "repo:" qualifier
concepts = ["auth-token"]                              # registry concept ids
intents = ["implement", "debug"]
aliases = ["token refresh", "обновление токена"]        # extra query phrases
```

Selectors never exclude an applicable obligation. Paths are globs (`*` within a segment,
`**` across segments, `?`, `[...]`), repo-relative, `/`-separated; they may not be
absolute, contain `..`, backslashes or NUL. Their `repo:` qualifiers, like those of probe
and registry globs, are checked as written against the registry.

### 3.5 Links

```toml
[links]
requires = []     # mandatory transitive dependencies (any kind); acyclic
rationale = []    # explanations (usually decisions); optional context, not recursive
related = []      # one-hop suggestions, never followed transitively
supersedes = []   # ids this record replaces; acyclic
```

Validation: every target exists (any status); no self links; `requires` graph acyclic;
`supersedes` graph acyclic; every superseded target has status `superseded`; every
`superseded` record is superseded by ≥1 record; an accepted record may not `require` a
draft or superseded record (error) and gets a warning for deprecated targets
(`REQUIRES_DEPRECATED`). Context matches this: a deprecated `requires` target is included
with label `deprecated` and a `REQUIRES_DEPRECATED` warning in `issues` and does not lower
completeness; draft and superseded targets are `REQUIRES_NOT_ACCEPTED` → `incomplete`. With
`kb validate --base <rev>`: ids present at base must still exist (historical ids stay
addressable) and must keep their kind (no reuse for other facts).

### 3.6 Anchors (provenance)

`{ kind = source|test|change|doc, repo?, path?, symbol?, commit?, change?, note? }`.
`source`/`test` need `repo` and `path`; `change` needs `change` (e.g. `"!42"`) or `commit`.
A test anchor does not prove the test runs; a valid schema does not prove the text is true.

Schema-2 anchors may add `stamp = {commit,start_line,end_line,sha256}`: an inclusive,
one-based nonempty span of a Git blob. A stamp needs a repo/path and lowercase SHA-256;
its commit must agree with the anchor commit when both are supplied (one is a prefix of the
other, ignoring hex case).

### 3.7 Policies, settings and overrides

Policies accumulate (all applicable rules apply). Only a named setting with
`override != forbidden` may be overridden, by an accepted policy that:

1. targets an existing setting (`OVERRIDE_TARGET_UNKNOWN`),
2. whose `override` is not `forbidden` (`OVERRIDE_FORBIDDEN`),
3. with a value of the declared type (`OVERRIDE_TYPE_MISMATCH`),
4. that is not weaker when `override = stricter` (`OVERRIDE_WEAKENS`),
5. whose scope is subsumed by the target record's scope (`OVERRIDE_SCOPE_EXCEEDS`),
6. whose owner is listed in `override_owners` when that list is non-empty (`OVERRIDE_NOT_AUTHORIZED`).

Two overrides of one setting with overlapping scopes, different values and neither scope
strictly more specific than the other (incomparable or equivalent scopes) are
`OVERRIDE_AMBIGUOUS` at validation time; equal values are valid whatever the scopes. At
context time the effective value is the base value unless applicable overrides exist; then the
most specific applicable overrides decide: those for which no other applicable override is
strictly more specific (subsumed but not subsuming). If they all carry the same value (string
sets compare as sets), that value wins (source `by` = the first of them in id order); if they
disagree, the setting is a conflict between exactly those overrides (`completeness =
conflict`) and broader overrides are not candidates. Validation prevents this for accepted
overrides.

Scope subsumption `A ⊆ B`: `B.product` → true. Otherwise with implied repos
`R(X) = X.repos` if non-empty, else the repos implied by X's modules (and features),
else all: `R(A) ⊆ R(B)` when B constrains repos; `A.modules ⊆ B.modules` (A non-empty)
when B constrains modules; `A.features ⊆ B.features` (A non-empty) when B constrains
features.

## 4. Registries and profile config

`project/project.toml` (schemas 1 and 2):

```toml
schema = 1
[project]
name = "Example"
namespace = "example"
[source]
remote = "origin"
approved_ref = "refs/heads/main"
allowed_protocols = ["https", "ssh"]      # explicit transport policy for fetch
[knowledge]
roots = ["knowledge"]                     # relative to the profile directory
[context]
default_budget = 8000
default_budget_unit = "tokens-est"
```

Registries (`project/registry/*.toml`, each with `schema = 1` or `2`, missing file = empty):
`owners.toml` `[[owner]] id, title, repos = [..], product = bool` (authority: an owner with
non-empty `repos` may only own records whose implied repos are within them; product-wide
records need an owner with `product = true`); `repos.toml` `[[repo]] id, title, remotes = [..],
version_file?`; `modules.toml` `[[module]] id, repo, title, paths = [..], features = [..]`;
`features.toml` `[[feature]] id, title, repos = [..], paths = [..]`; `concepts.toml`
`[[concept]] id, title, aliases = [..], paths = [..]` (paths are disambiguation hints).

Registry ids: `^[a-z0-9]+([-_.][a-z0-9]+)*$`, ≤64 bytes, unique per registry.

### 4.1 Alias normalization

1. Unicode NFKC, 2. lowercase (Unicode), 3. `ё`→`е`, 4. every char that is not alphanumeric
→ space, 5. collapse whitespace, trim. Matching is on whole-token sequences of the normalized
task text. An alias ending in `*` (e.g. `композици*`) matches tokens with that prefix
(last token only). No stemming; morphological variants must be listed or use `*`.

The maintainer profile (`--profile maintainer`) uses `core/maintainer-knowledge/profile.toml`
with the same schema; namespace `kb`.

## 5. Context assembly

Request: `intent` (`implement refactor debug diagnose review explain`), optional `task`, `repo[]`,
`path[]`, `module[]`, `feature[]`, `concept[]`, `budget`, `budget_unit`, `include_proposals`,
`sections` (`none|mandatory|all`, default none), `max_supplementary` (default 12),
`host_version[]`, `explain`; optional changed-diff scope, change types, historical `as_of`,
freshness reference/age, explicit delivery receipts and opt-in code-provider inputs.

Pipeline:

1. **Preflight**: profile config, runtime/manifest compatibility, snapshot freshness and
   selection (§6), snapshot engine compatibility, snapshot validity. A snapshot with
   validation errors yields `completeness = incomplete` plus diagnostics (never `complete`).
2. **Scope resolution**: host repo, paths → modules/features, alias → concepts. Tracked
   filename/identifier matches can discover paths before an explicit path is known; such
   paths are candidates that never make an unknown module/feature scope known (identifiers
   naming more than 8 files are skipped; at most 64 discovered paths are listed and ranked,
   all of them add their modules and features to an already known scope, and none count
   against the `--path` limit). `--changed` includes old/deleted paths and distinguishes an empty diff
   from unknown scope. Explicit change types can prune inapplicable categories; inferred hints only
   add candidates and cannot silently exclude unknown categories. Unknown
   registry ids given explicitly → `UNKNOWN_SCOPE` error. A plain `--path` is made
   host-relative (relative to the current directory inside the host, else to the host root);
   an absolute path that spells the host root through a symlinked prefix is accepted (only
   the longest existing ancestor directory is resolved, the last component is kept as given);
   a path that resolves outside the host → `UNSAFE_PATH`.
3. **Mandatory selection**: every *accepted* `policy`, `invariant`, `contract` and `gap` whose
   applicability is `Applies`. Undetermined obligations are listed and make completeness
   `partial`. Independent of full-text ranking.
4. **Requires closure**: breadth-first over `requires` from mandatory records, any kind,
   ignoring repo filters (cross-repo contracts stay reachable). Missing target → `incomplete`
   (`REQUIRES_MISSING`); draft or superseded target → `incomplete` (`REQUIRES_NOT_ACCEPTED`);
   deprecated target → included with label `deprecated` and warning `REQUIRES_DEPRECATED`
   (completeness unchanged); every version constraint of a reached record is checked, also
   for a mandatory record reached through `requires` (§3.3): NotApplicable by version →
   `conflict` (`INCOMPATIBLE_DEPENDENCY`), unknown version → `partial`
   (`DEPENDENCY_VERSION_UNDETERMINED`); never silently dropped.
5. **Supplementary candidates** (accepted, not NotApplicable, except rationale targets which
   ignore scope): explicit id mentions in task text, path selector matches, concept matches,
   record alias matches, title term matches, FTS5 over title/aliases/body/normative text,
   `rationale` of mandatory records, one hop of `related` from mandatory records.
6. **Ranking** (integer points, deterministic): id mention 1000; path selector match 300 +
   min(literal-prefix-length,100); concept match 200 each (max 2); record alias match 150;
   rationale of mandatory 250; feature record for a task feature 250; related one hop 80;
   intent selector match 40; kind prior by intent (table in `context/rank.rs`) 0–40; scope
   Applies (non-product) 50; title token overlap 20 each (max 3); FTS rank position p (0-based,
   top 20) → 100 − 5p. Minimum score 80. Order: score desc, then id asc.
7. **Packing**: tiers in order: mandatory (kind order policy, invariant, contract, gap, then
   required dependencies; id asc within), proposals (only with `--include-proposals`),
   supplementary (rank order, first-fit), sections (if requested). Units are whole: a record
   core unit contains all typed normative content; sections are separate optional units.
   If header + mandatory units exceed the budget → `CONTEXT_BUDGET_EXCEEDED` with the required
   amount. Otherwise units that do not fit are listed as excluded (`budget`).
8. **Output** with snapshot provenance, scope, completeness, effective settings, units,
   ambiguities, diagnostics, receipt.

`diagnose` without explicit paths/modules/diff remains provisional, with
`DIAGNOSE_SCOPE_PROVISIONAL`; discovery is not authority to skip a scoped pre-edit query.
`--as-of` installs a pure temporal view across every lookup and recalculates lexical
statistics on that slice. Undated accepted records are withheld (`AS_OF_UNDATED`), as are
records scoped to other repositories whose commit bounds cannot be resolved in the host
(`AS_OF_BOUND_UNRESOLVED`), and required records outside the slice remain missing. Git adapters resolve commit ancestry,
historical filenames and version files; no checkout mutation or wall clock enters the
pure assembler. Frozen input artifacts remain necessary for replay (ADR 0012).

`--with-code` requires an explicit `kb.code.v1` provider. The adapter validates repo/commit,
paths, source-span hashes, capabilities and bounded output before optional code units are
packed after KB supplementary content. Static facts remain `kind=code`, `status=observed`,
with provider provenance; they cannot become accepted knowledge or displace mandatory
units. `impact --deep` unions bounded dependents from base and head, retaining unresolved
edges and dirty-tree limitations. See ADR 0011 and `core/providers/README.md`.

Completeness: `complete` (all mandatory resolved, snapshot valid, nothing undetermined),
`partial` (undetermined obligations, unknown repo, or non-approved snapshot content),
`conflict` (setting conflicts, incompatible dependency), `incomplete` (missing, draft or
superseded required records, invalid snapshot). Unverified freshness (offline) is reported separately
(`freshness = unverified`) and makes the status at best `partial`. "Complete" is relative to
the declared, validated knowledge base only; an empty corpus proves nothing about the project.

Ambiguity: a normalized task phrase that matches aliases of more than one concept is resolved
by explicit `--concept`, then by concept `paths` hints matching task paths; otherwise it is
reported (`ambiguities[]`) with candidates, and the best supplementary record per candidate
concept is offered (tagged `ambiguity-candidate`).

### 5.1 Budget

Units: `bytes` (exact UTF-8 bytes of the rendered payload in the selected format) and
`tokens-est` (deterministic estimate: `ceil(ascii_bytes/4) + ceil(non_ascii_chars/2)`,
computed per unit and summed, which upper-bounds the whole-text estimate). The estimate is not
a tokenizer count. The budget covers the rendered context payload (header, units, provenance,
receipt summary); `--explain` details and the JSON `meta` object are not counted and are marked
as such. In JSON format, `bytes` is the exact UTF-8 size of the `result` member as printed by
`kb context --json` (pretty-printed inside the `kb.cli.v1` envelope, without `explain`), from
its `{` to its `}`; the envelope framing, `error` and `meta` are not counted.

### 5.2 Receipt

`receipt.id = "sha256:" + hex(sha256(canonical JSON of the result as packed for the selected
output format — its JSON form without `explain` and with receipt.id removed))`; canonical JSON sorts keys
recursively and has no whitespace (`kb::context::receipt_id_of`). To verify `--explain` output,
drop its top-level `explain` member first. Because the budget records the format and the
measured size, compact/human receipts differ from the `--json` receipt of the same task: only
the `--json` receipt can be recomputed from printed output; a compact/human receipt is verified
by re-running the same request in the same format against the same snapshot. The receipt
lists included ids with reasons, requires edges, excluded
candidates with reasons, undetermined obligations, warnings and source anchors. A receipt
proves delivery, not understanding or compliance. Normal CLI snapshots carry a content
digest and emit `kb.receipt.v2`, with per-unit content hashes. `--since-receipt` requires an
explicit, locally stored receipt for the same KB/host/profile. `--core-receipt` additionally
requires the actual installed `--core-source`, matching accepted always-on content, bundle
and lock. Applicability/dependencies are recomputed before unchanged units are rendered as
references. Invalid, stale or missing proof never silently suppresses obligations.
No receipt is inferred from a session id; historical queries do not reuse installed core.
Agents must re-request context after
compaction, a new session, a hand-off, or a scope/snapshot change.

`terse` retains every typed obligation, condition and exception while deferring Markdown.
`show --sections` returns deferred bodies. `outline` is an inventory with a hard 2000
token-estimate ceiling, not a delivery receipt; required ids are never dropped to fit it.

## 6. Freshness and snapshots

* **Freshness** (per call to `context`, `show`, `search`, `impact`): unless `--offline`,
  kb fetches the configured `approved_ref` from the configured remote into an isolated bare
  mirror (`.cache/git/<16 hex of a hash of the normalized source identity and ref>.git`,
  ref `refs/kb/approved`), using argument arrays,
  `GIT_TERMINAL_PROMPT=0`, `protocol.allow=never` plus the configured allowed protocols,
  `--no-tags --no-recurse-submodules --no-write-fetch-head`. Fetches into one mirror run one
  at a time across processes (advisory lock `kb-fetch.lock` in the mirror). Failure →
  `FRESHNESS_UNVERIFIED`. The tip is always read from the ref the fetch wrote, never
  inferred from an object the mirror already has. A warm call costs three processes in the
  mirror (fetch, tip, manifest and profile config); whether Git can use the mirror at all is
  checked only after one of its commands failed, and the content digest of a snapshot is
  stored with it in the index.
  No TTL, no automatic offline fallback. `--offline` uses the last fetched approved revision
  (mirror), else (for `refs/heads/*` approved refs) the KB checkout's remote-tracking ref,
  and reports `freshness = unverified`.
* **Selection** (`--snapshot`): `auto` (default), `latest`, `pinned`, `working-tree`, or a
  revision. `auto`: host binding `selection` (`.kb.toml`) if set; else if a host pin exists and
  differs from the approved tip → `UPDATE_REQUIRED` (both revisions reported); else latest.
  `pinned` uses the host pin (submodule gitlink in host `HEAD`, or `.kb.toml pin`) and still
  reports the approved tip. A pin is never called latest. Revisions not reachable from the
  approved tip are `approved = false` and make completeness at best `partial`.
* The KB working tree, index, HEAD, branches and submodule pointers are never modified by
  reading commands: no pull/merge/rebase/reset/checkout/stash/submodule update.
* **Engine compatibility**: before interpreting a snapshot, kb reads `core/release.toml` at
  that revision; a different `engine_version`, `document_schema`, `index_schema` or `protocol`
  → `UPDATE_REQUIRED` (for a KB checkout without engine sources, §9, `engine_version` may
  differ). `kb doctor` (check `snapshot-engine`) applies the same test to the
  approved tip and the host pin from the mirror: `fail` for the revision `--snapshot auto`
  selects, `warn` for the other, `skip` when neither is known.
* **Snapshot key** = sha256 over profile, profile config path, normalized source identity,
  approved ref, revision, engine
  version, index schema, parser version and overlay digest. A working-tree snapshot is built
  from the same frozen listing that produced its key; every working-tree read is checked
  against the listed content id, and a file that changes, appears or disappears during the
  call fails the command with a retryable `IO_ERROR` — nothing is stored, so a key never names
  other content.
* **Proposal overlay** (`--include-proposals`): files under the profile's knowledge/registry
  paths that differ between `merge-base(HEAD, approved)` and the KB working tree (committed,
  staged, unstaged, untracked). Overlay records are labeled `proposal` (`new`, `modifies <id>`,
  `removes <id>`), never override accepted records and never count as mandatory.
* Host binding file `.kb.toml` in the host root (optional): `repo`, `pin`, `selection`.

## 7. Index

SQLite (bundled, FTS5) at `.cache/index/<profile>.sqlite`, WAL mode, `busy_timeout`.
Content-addressed `docs` (key = content id: git blob oid for snapshots, sha256 for working
tree files, + parser version) with parsed record JSON, meta JSON, FTS row, path-selector rows
(`dir_prefix` indexed) and term rows (concepts/aliases/intents indexed); `snapshots`
(key, revision, registry/profile JSON, diagnostics JSON); `snapshot_docs(snapshot, path,
origin, doc)`. Building a snapshot runs in one `BEGIN IMMEDIATE` transaction: unchanged
content ids are reused, only new blobs are parsed; readers see the old or the new state.
Documents are stored only under the content id of the bytes they were parsed from (sha256 ids
are verified at insert; Git blob ids are immutable). The `meta` table records
`index_schema`, `layout` (table layout revision), `parser_version`, `engine_version` and
`profile`; a missing or different value means an outdated but well-formed index, which is
rebuilt in place (info `INDEX_REBUILT`, recovery kind `outdated`). Only real damage moves the
file aside to `<name>.corrupt-<pid>-<nanos>` (warning `INDEX_RECOVERED`, kind `corrupt`):
corrupt or not a database (`SQLITE_CORRUPT`/`SQLITE_NOTADB`), no `meta` table (a foreign
database), unreadable metadata, a required table missing while the metadata matches, WAL mode
unavailable, or damage detected with `PRAGMA quick_check` after a query fails; the snapshot
is then rebuilt and the query retried once. The same retry covers a snapshot collected by
another process. A duplicated id is served from its first file by path (`DUPLICATE_ID` is
still reported). A proposal file byte-identical to the accepted file is not a proposal. GC
keeps the most recent 8 snapshots. User search strings are tokenized and each token is quoted
as an FTS5 string; raw FTS syntax is never passed through.
Working-tree content ids reuse a stat cache (size, mtime, ctime, inode; entries modified
within 2 s of the cache write are re-hashed, as in Git's index); bytes read during a build are
verified against the listed content id, and a stat-cache entry found wrong is dropped so a
retry re-hashes the file.

## 8. CLI

Global options: `--root`, `--config`, `--profile project|maintainer`, `--format
compact|terse|human|json` (`--json`), `--offline`, `--snapshot`, `--host`, `--quiet`,
`--skill-protocol <n>` (mismatch → `SKILL_OUTDATED`). Unknown arguments are rejected.

Commands: the agent surface `sym`, `callers`, `impact`, `doc`, `read`, `find`, `check`, `run`,
`tools` (§13), and `init`, `doctor`, `validate`, `index`, `context`, `outline`, `search`,
`show`, `sync`, `coverage`, `propose {begin,submit}`, `capture`, `anchors {stamp,check}`,
`drift`, `ledger`, `verify`, `usage report`, `eval {routing,history}`, `integrate`, `migrate`,
`update {check,prepare,divergence,abandon}`, `schema`,
`version`, and `engine {info,fingerprint,bootstrap,install,package}` and `self update` (§9).
Mutating commands are dry-run by default and write only with `--apply`
(`update prepare` writes only to its own branch/worktree; `update abandon <branch>` reports
what it would remove and removes the worktree and branch only with `--apply`, refusing a
worktree with uncommitted, untracked or conflicted files with `CONFLICT` unless
`--apply --force`). `doctor --online` fetches the approved ref; combined with `--offline` it
is `INVALID_INPUT`. `kb version` prints the versions and `build <fingerprint>` (§9).

Text output (compact, human) of `show`, `search` and `impact` starts with one snapshot
provenance line in the wording of the `context` header, without ref, source and key:
`snapshot: <rev12|working-tree> (<selection>, freshness=<verified|unverified>);
approved=<yes|no|unknown>[; latest=<tip12>][; pin=<pin12>][; overlay=<digest12> (<n> files)]`.
`show --raw` keeps stdout byte-exact and prints that line to stderr as `kb: <line>` (even with
`--quiet`) when freshness is unverified or `approved` is not `yes`.

Machine mode: stdout carries only the protocol document; progress/diagnostics go to stderr.
An envelope whose `result` is a `kb.answer.v1` answer is written on one line; every other
envelope is pretty-printed.

Envelope: `{"protocol":"kb.cli.v1","command":..,"ok":bool,"result":..|null,"error":{code,
exit_code,message,details?,hint?,diagnostics?}|null,"meta":{..non-deterministic..}}`;
optional error members are omitted when absent. Argument errors in JSON mode (`--json`,
`--format json` or `--format=json` among the raw arguments) still print one envelope with
error `USAGE` (exit 2); `command` is the subcommand named in the arguments, or null when none
is. `--help`/`--version` in JSON mode print an ok envelope with `result.help`.

Exit codes: 0 ok; 1 internal; 2 usage; 10–19 project/config (`PROJECT_NOT_INITIALIZED`=10,
`CONFIG_INVALID`=11, `UNSUPPORTED_SCHEMA_VERSION`=13 (12 is unused and not reassigned:
invalid records are `validate` diagnostics and the context reason `SNAPSHOT_INVALID`),
`ALREADY_INITIALIZED`=14, `UNKNOWN_SCOPE`=15, `NOT_FOUND`=16); 20–29 freshness/snapshot
(`FRESHNESS_UNVERIFIED`=20, `UPDATE_REQUIRED`=21, `SNAPSHOT_NOT_FOUND`=22,
`SKILL_OUTDATED`=23); 30–39 context (`CONTEXT_INCOMPLETE`=30, `CONTEXT_BUDGET_EXCEEDED`=31);
40–49 checks (`VALIDATION_FAILED`=40, `ROUTING_TESTS_FAILED`=41, `DRIFT_DETECTED`=42,
`ENGINE_DIVERGED`=43, `IMPACT_UNACKNOWLEDGED`=44, `CONFLICT`=45, `CHECKS_FAILED`=46,
`COMMAND_FAILED`=47); 50–59 runtime/update
(`RUNTIME_INCOMPATIBLE`=50, `UPDATE_CONFLICT`=51, `MIGRATION_FAILED`=52, `UPDATE_FAILED`=53,
`RUNTIME_NOT_BOOTSTRAPPED`=54, `BOOTSTRAP_FAILED`=55, `TOOLCHAIN_MISMATCH`=56,
`ARTIFACT_INVALID`=57, `PACKAGE_FAILED`=58); 60–69 environment (`GIT_ERROR`=60,
`INDEX_ERROR`=61, `IO_ERROR`=62, `UNSAFE_PATH`=63, `INVALID_INPUT`=64, `TOOL_UNAVAILABLE`=65,
`DOWNLOAD_FAILED`=66).

`context` exits 0 only when completeness is `complete`; otherwise it prints the full result
and exits 30 (`CONTEXT_INCOMPLETE`).

The agent commands print one bounded answer in every text format and `kb.answer.v1` as
`result` in JSON (§13; `read` prints numbered source lines); `sym`, `callers`,
`impact <symbol>`, `doc` and `find` report an unknown symbol or no match as `NOT_FOUND` with
the answer still printed, unless the text of the checkout answers in another reading (§13,
Misses).

## 9. The kb command: engine selection and runtimes

`kb` is one native binary per user (macOS, Linux, Windows; [ADR 0017](adr/0017-kb-command.md)).
It is both the engine and the engine selector (`core/cli/src/launcher/`, an adapter). Every
invocation first selects the engine that reads the checkout:

* **Checkout.** `--root <dir>`, else `KB_ROOT`, else the nearest directory from the current
  directory upwards (then from `--host` upwards) that has `core/release.toml` or mounts a
  checkout at `.kb` (`.kb/core/release.toml`). A linked Git work tree (`git worktree add`)
  that lies inside another checkout is a checkout of its own that may need another KB
  revision, so the KB of the enclosing checkout (at its top or below) is not used silently
  for it, nor for a submodule or clone in it. The error (`CONFIG_INVALID`) names that KB;
  `--root`, `KB_ROOT` and `--host` still select it. A KB above the enclosing checkout is
  shared by both and is used. Submodules and clones inside a host keep finding the host's
  KB. kb reads this from the repository's files and searches on as before where that is not
  conclusive (an unusual repository configuration; always on Windows). `kb engine ...`,
  `kb self ...`, top-level `--help`/`--version` and invocations outside any checkout run in
  the started binary.
* **Fingerprint.** SHA-256 over the byte-sorted lines `<sha256>  <path>\n` of the engine
  build inputs: `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `core/release.toml`,
  `core/cli/Cargo.toml`, `core/cli/build.rs` (when present) and the regular files under
  `core/cli/src` (root-relative `/` paths; names starting with `.` or ending in `~` ignored;
  symlinks not followed; CRLF hashed as LF). For an LF tree without `build.rs` this equals
  what the retired `kbw` computed. `build.rs` computes the same value at compile time, so
  every build reports the fingerprint of its sources (`kb version`: `build <fp>`,
  `kb --json version`: `build_fingerprint`). A stamp `<root>/.cache/engine-stamp` (the
  fingerprint plus size, mtime and, on Unix, ctime and inode of each input) avoids hashing on
  warm runs; metadata is taken before hashing, so concurrent edits invalidate it.
* **Selection.** When the fingerprint equals the running binary's, the command runs
  in-process. Otherwise `kb` runs `<store>/<fingerprint>/kb` (`kb.exe` on Windows), else a
  runtime the retired launcher built in the checkout (`<root>/.cache/runtime/<fp>/kb`), in
  place of the process: `exec` on Unix; on Windows a child with inherited standard streams
  whose exit status is passed on (Ctrl+C reaches the child; the parent outlives it). The
  child gets `KB_ROOT` and `KB_SELECTED_FINGERPRINT`. A `kb` that is itself the runtime
  selected for the checkout but was built from other sources fails with
  `RUNTIME_INCOMPATIBLE` instead of starting itself again. Engines from before that
  variable hand it on to the programs they start, so a `kb` found with it set selects as
  usual and counts (`<fingerprint>:<n>`); after 5 selections in a row it stops with the same
  error, which ends a runtime that is only a script calling `kb`.
* **Checkouts without engine sources** hold the project layer (`project/`, `.gitignore`),
  `core/release.toml`, `core/templates` and `core/skills`, but no `core/cli`, `Cargo.toml`,
  `Cargo.lock` or `rust-toolchain.toml`. What decides is that `core/cli/Cargo.toml`,
  `core/cli/src/lib.rs` and `core/cli/src/main.rs` are all missing: a directory left behind
  with ignored files is no engine. They have no fingerprint and no runtime: the
  installed `kb` serves them in-process, and they pin it only by the versions in
  `core/release.toml`. The contract versions (`document_schema`, `protocol`, `index_schema`,
  `skill_protocol`) must equal the running engine's, or every command fails with
  `RUNTIME_INCOMPATIBLE`; `engine_version` may differ, for the checkout and for the
  snapshots it reads (§6). `kb engine info` reports `pinned_by: "manifest"` with the runtime
  status `this-binary` or `incompatible` (and the `mismatches`); `engine bootstrap`,
  `install`, `package` and `fingerprint` have nothing to work on and say so
  (`CONFIG_INVALID`); `kb doctor` skips the engine divergence, and the skill bundle when
  `core/skills` is missing too. Without `core/templates` or `core/skills`, `propose begin`
  and `integrate --generate` fail with `NOT_FOUND`. The generated bundle names the
  `engine_version` of the manifest, whichever `kb` renders it. `kb update divergence`
  compares only the engine files that are there and counts the others (`absent`),
  `kb schema --check` has nothing to check without `core/schemas`, and `kb update prepare`
  leaves out what the upstream adds to engine directories that the downstream removed
  (`left_out`). A checkout with only part of the engine sources also runs in-process, but
  under the exact rule; its errors say to restore the sources or to remove them all.
* **Store.** `KB_RUNTIME_DIR`, else `%LOCALAPPDATA%\kb\runtime` (Windows),
  `$XDG_DATA_HOME/kb/runtime` when set, `~/Library/Application Support/kb/runtime` (macOS)
  or `~/.local/share/kb/runtime`. Runtimes are content-addressed (`<fp>/{kb,BUILD-INFO}`),
  so one store serves every checkout of the user.

Runtimes are created only by explicit actions, always handled by the started `kb`:

* `kb engine bootstrap` builds from source (`cargo build --release --locked -p kb` in the
  checkout, pinned toolchain checked through `rustc -vV` in the checkout; when the `rustc`
  on PATH is another release but rustup has the pinned one installed, both run through
  `rustup run <release>`, and no toolchain is ever installed; `SDKROOT` set on macOS) into
  `KB_CARGO_TARGET_DIR` (default `<root>/.cache/cargo-target`; a relative value is resolved
  against the current directory). It sets `KBW_BUILD_FINGERPRINT` for kbw-era
  sources, fails (`BOOTSTRAP_FAILED`) if the inputs changed during the build, smoke-runs
  `kb --root <empty dir> --json version` (it must report this `engine_version` and
  fingerprint), writes `BUILD-INFO` and activates by rename.
* `kb engine install [<archive|https-url> --sha256 <hex> | --sha256-file <file>]` takes the
  release archive of the checkout's `engine_version` (digest from that release's
  `SHA256SUMS`) or an explicit one, verifies the digest before reading it, rejects unsafe
  entries (absolute, `..`, links, devices, anything outside `kb-<version>-<target>/`), checks
  `BUILD-INFO` (engine version, target, fingerprint must equal the checkout's engine),
  smoke-runs the binary and activates: a new runtime directory by one rename, a reinstall
  by renaming `BUILD-INFO` and `kb` over the old files, so `<fp>/kb` resolves at every moment
  and running processes keep their binary; failures leave the previous runtime intact.
* `kb engine package <out-dir> [--target <triple>]` builds the checkout's engine (same
  checks), smoke-runs it and writes `kb-<version>-<target>.tar.gz` (reproducible: fixed
  order, owners and times from `SOURCE_DATE_EPOCH` or 0) and its `.sha256`.

Normal commands never build or install an engine: when no runtime serves the fingerprint
(first use, an engine edit, or a checkout moved to another engine) they fail with
`RUNTIME_NOT_BOOTSTRAPPED` (exit 54). `KB_AUTO_BOOTSTRAP=1` opts in to implicit source
builds (CI). `kb update prepare` bootstraps the target engine of its update worktree as an
explicit, reported step (this `kb` with the worktree as root); a worktree without engine
sources needs none.

Releases (`.github/workflows/release.yml`) carry `kb-<version>-<target>.tar.gz` for
`aarch64-apple-darwin`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` and
`x86_64-pc-windows-msvc` plus `SHA256SUMS`. `install.sh` and `install.ps1` install `kb`
from a release; `kb self update` replaces the installed binary after the same verification
(on Windows the running executable is renamed aside first). `KB_RELEASES_URL` (an
`https://` URL or a local directory with the `download/v<version>/` layout) selects another
release location. Downloads use `curl`.

`kbw` remains for one release as a deprecated POSIX forwarder: `KB_ROOT=<its dir> kb ...`,
`--kbw-bootstrap|--kbw-install-artifact|--kbw-package|--kbw-fingerprint|--kbw-runtime-info`
mapped to `kb engine ...`, `KBW_*` variables passed on as `KB_*`.

The engine-owned workflows `.github/workflows/upstream-ci.yml` and `release.yml` are
inherited by every downstream; a fork disables them without editing them (which would be
engine divergence) by setting the repository variable `KB_ENGINE_CI` (skips the CI job
`check`) or `KB_RELEASE` (skips the release jobs `verify`, `build` and `publish`) to
`disabled`; any other value, or no variable, keeps them enabled.

## 10. Integrations

`kb integrate --generate` renders the skill set (`core/skills/kb`, `kb-change`, `kb-review`,
`kb-document`) with `project/skill-config/skill.toml` into `project/skill-config/generated/`
(`skills/<name>/...` + managed instruction blocks). `kb` is required; each `SKILL.md` is at
most 16 KiB. `kb integrate [--check|--apply]` (host level) installs the bundle into the host
repository: exactly one copy of the set, side by side in `.agents/skills/` with
Codex/Cursor, otherwise `.claude/skills/` with Claude, otherwise `.grok/skills/` with Grok,
otherwise the portable `.kbw/skills/`. Native instruction targets are `AGENTS.md`
(Codex/Grok/Junie), `CLAUDE.md`, `.cursor/rules/kb.mdc` and `.github/copilot-instructions.md`.
Secondary targets point at the primary workflow; mixed Claude uses one short
`.claude/commands/<skill>.md` alias per skill.
Existing `AGENTS.override.md` and `.junie/AGENTS.md` receive pointer blocks without creating
new masking overrides. Managed blocks are delimited by
`<!-- kb:begin <name> -->` / `<!-- kb:end <name> -->`. Installed hashes are tracked in
`.kbw/integration.lock` in the host; user-modified generated files or blocks are reported as
conflicts and never silently overwritten.
Old locked duplicate skills can be removed only when their installed hashes still match.
Accepted `delivery=always` product-wide unconditional rules form a core of at most 600
estimated tokens; overflow fails instead of truncating. Native file caps are checked before
writing. `integrate --probe` verifies installation and emits a load challenge; it always
distinguishes that result from unperformed real harness consultation (ADR 0013).
The skill setting `snapshot` (`auto|latest|pinned`) is written as an explicit `--snapshot`
into every generated kb command; `auto` passes nothing, so a host `.kb.toml selection`
decides, while `latest`/`pinned` override it. The shipped host CI templates run
`kb impact --snapshot pinned --check`, which checks against the host pin (freshness is still
verified) and therefore does not fail with `UPDATE_REQUIRED` while a merged knowledge change
waits for the host pin update.

## 11. Knowledge production and evidence

`coverage` ranks domain deficits against tracked paths and a history window anchored to
the host HEAD date. Optional provider fan-in is separate from churn-only fallback.
`propose begin` emits a deterministic change work order; `capture` and `propose submit`
produce only drafts, checking schema, owners, scope, links, anchors and duplicates before
an explicit write. Comments, test commands and source text remain data. Confirmed behavior
requires a merged fix plus regression evidence or an explicit reviewed decision, with a
named reviewer. Neither command, a stamp nor a pipeline can accept knowledge (ADR 0014).

`anchors stamp` edits only explicit records with fresh-byte preconditions; untouched lines
keep their original bytes and inserted or edited stamp lines take the front matter's
predominant line ending (CRLF stays CRLF); `check` verifies
Git bytes, not truth or test execution. Drift queues are grouped by owner; ledger reports
supported/stale/unverifiable evidence and seeded draft audits. Freshness uses `--on` or a
selected commit date; calendar SLA jobs must supply today's date explicitly. Warnings keep
applicable obligations. `verify` runs only declared regex/glob/static-import probes, never
record-supplied commands. Conditions/exceptions need explicit applicability evidence;
unknown cannot pass. See ADR 0015 and [knowledge-lifecycle.md](knowledge-lifecycle.md).

Context delivery appends private local ids/scopes/costs/provenance to a locked usage log,
excluding task text and source snippets. `usage report` joins selected receipts to the
final diff; its irrelevance labels are scope proxies, not semantic quality measurements.
No engine command uploads these observations.

## 12. Evaluation and optional extensions

Tier A routing adds ordered delivery, token ceilings and explicitly labeled recall and
precision. History evaluation retains unlabeled and temporal uncertainty. The separate
Tier B crate freezes task/knowledge inputs, isolates coder/test/judge stages, preserves
native usage and analyzes paired task clusters; it is the only optional tool here that
can run explicitly requested model jobs. It is not part of engine query execution.
See [evaluation.md](evaluation.md) and [optional-extensions.md](optional-extensions.md).
Tests, installation probes and static graphs cannot substitute for held-out feature,
generation and field acceptance. Pending gates do not authorize default-on extensions or
release tags.

## 13. Agent surface: tool registry, routing, adapters, answers

Decision: [ADR 0016](adr/0016-agent-cli.md); guide: [agent-cli.md](agent-cli.md).

Layers: skills call the CLI; **routing** maps each request to a backend; the **tool
registry** holds the connected tools; **adapters** (engine code in `core/cli/src/tools/`)
speak to them; one **answer** format (`core/cli/src/answer.rs`) carries every result.

* **Registry**: `<profile>/tools.toml` (schema 1, `core/schemas/tools.v1.schema.json`),
  read from the KB working tree, never from a fetched snapshot. `[[tool]]` entries: `id`
  (kebab-case, unique), `adapter` (`codegraph`, `code-provider`, `exec`, `ripgrep`,
  `git-grep`, `command`), `program` (bare name → PATH; `{kb}/…` → KB root; `{host}/…` and other relative
  paths → code root; no `..`; `git-grep` takes none), `args` (`code-provider` only), `sync`
  (`codegraph` only: `auto` default, `never`), `run`/`paths`/`description` (`command` only;
  `paths` are optionally repo-qualified globs), `timeout_seconds` 1..3600, `env` (not `git-grep`), and for `exec`:
  `capabilities`, `output` (`lines`, `grep`, `json`), `items`, `fields`, `strings`, `kind`,
  `confidence`, `ok_exit`, `prepare`, `version_args`, `description`. `routes` maps any request
  (`sym`, `callers`, `impact`, `find` or a project capability an `exec` tool declares) to an
  ordered list of tools that answer it. Unknown fields,
  unknown tools in routes, unsupported capabilities and duplicate ids are errors
  (`CONFIG_INVALID` at run time, `TOOLS_INVALID` in `validate`). At most 512 tools. Absent file: defaults
  `codegraph` → `rg` → `git-grep`.
* **Code root**: the detected host repository, else the KB checkout. Answer paths are
  relative to it; its registry repo id (from `.kb.toml` or remotes) qualifies globs.
* **Routing** (`sym`, `callers`, `impact <symbol>`, and `doc` for symbols): `--tool`, else the
  route; a tool is skipped when its program does not resolve or `--version` fails (not asked
  of `codegraph` and `code-provider`, whose answers name the version); a tool
  that fails or does not find the symbol hands over to the next; each hand-over is a note.
  The first outcome that found the symbol wins, else the first non-empty outcome, else the
  first outcome; with no outcome at all `TOOL_UNAVAILABLE` (65) with `details.attempts`.
  `find` uses the first available tool. Routing never depends on model output.
* **Adapters**: `codegraph` runs `sync` (when `sync = "auto"`), `status`, then
  `query`/`callers`/`impact` with `--json` in the
  code root; non-exact symbol matches are dropped once an exact one exists and are labelled
  `similar` otherwise. An index absent from exactly this root (`status` decides; an index of
  a parent directory or another work tree counts as absent) makes it unavailable; kb never
  creates one. `sync` and `status` are skipped when a digest of the work tree as Git sees it
  (`HEAD`, `git status` and the metadata of the files it lists, the Git index, that of every
  submodule, `codegraph.json`, `info/exclude`, the program) and the identity of the index
  database equal those recorded after the last complete sync
  (`tools/codegraph/freshness.rs`); without a digest it always syncs. Syncs of one root take
  an advisory lock in the cache, whose file tells those who waited how the sync ended; they
  wait up to 20 s for a foreign holder of the index and have 300 s by default, the wait for
  the lock included. `code-provider` sends a `kb.code.v1` request for the code root's
  `HEAD` and validates the response against Git objects (§ ADR 0011); answers are labelled
  with the commit. `ripgrep` and `git-grep` search with fixed strings by default, smart
  case, at most 20 matches per file and 500 characters of a matched line, ranked from path
  and line order, excluding the KB mount. `git-grep` also answers symbol requests
  lexically, labelled `lexical`: `sym` lists only the lines that read as a declaration of
  the name (a definition keyword before it, every declaration of a line being seen;
  `fun Receiver.name(` declares `name`; a name after `:`, after `extends` or `implements`,
  or inside an unclosed `<` is not declared there), `callers` and `impact` its other
  whole-word uses, a typed use such as `val x: Name` among them. Every tool starts without
  a shell, in the code root, with telemetry, update checks and daemons disabled, under its
  deadline; lookups also under 16 MiB stdout (128 MiB for `codegraph impact`) and 1 MiB
  stderr (`process::capture`).
* **`exec`** (any command-line tool): expands the `args` template (`{subject}`, `{args}`,
  `{file}`, `{kind}`, `{depth}`, `{limit}`, `{globs}`, `{root}`, `{kb}`; an argument with an
  absent optional value is dropped; input a template cannot carry is refused), runs the
  optional `prepare` step, then the tool; exit codes outside `ok_exit` are failures. stdout
  becomes items per `output`: one per line, `path:line[:col]:text`, or JSON — `items` selects
  the array (pointer segments, `*` flattens), `fields` maps keys or pointers to item fields,
  `strings` names the field of string elements; a native `{"items": [...], "found"?,
  "state"?, "notes"?}` document needs no mapping; plain text instead of JSON is an empty
  answer with a note. At most 10,000 items are read.
* **Project capabilities**: `kb run <capability> [ARG...]` routes a capability an `exec`
  tool declares (built-in names and `check`, `doc`, `context`, `run` are reserved) with the
  same fallback rules and answer; an empty result exits 0, also when another tool of the
  route failed (a note). When every command that ran failed, the output of the first is the
  answer and the error is `COMMAND_FAILED` (47);
  `TOOL_UNAVAILABLE` remains for a route of which no command ran to an end. `kb tools`
  lists them with their description; `doctor` warns when one has no available tool.
* **Project commands** (`run`, `check`) are evidence, not lookups: `process::record` keeps
  the first and last 8 MiB of each stream, never ends a command for its output, waits for
  the command and not for its pipes, and returns the partial output at the deadline.
  `runlog` writes both streams in arrival order to `<cache>/runs/` (directory 0700, files
  0600, at most 64 MiB each, unredacted; the newest 30 and those of running kb processes
  stay; a failure to write is a note).
  `tools::evidence` (pure) selects the shown lines: for a failure the diagnostics it
  recognizes and the end, for a success the first quarter and the end, with `omitted` items
  between them. Whatever an answer leaves out makes it name the log. On Unix kb forwards `SIGTERM`, `SIGINT` and `SIGHUP` to the command's
  process group, kills it after three seconds and exits 128 + signal; the deadline and the
  loss of the process that started kb, remembered when kb starts (not under `nohup` or for a
  background job), end the group in the same way. On Windows
  a command is killed at its deadline, and console events reach it directly.
* **Answer** (`kb.answer.v1`, the `result` of the agent commands inside `kb.cli.v1`):
  `command`, `subject`, `sources[]` (`id`, `adapter`, `version?`, `state`), `items[]` (`kind`,
  `name?`, `path?`, `line?`, `end_line?`, `detail?`, `confidence?`, `source`), `shown`,
  `total`, `truncated`, `notes[]` (≤3), `next[]` (≤3), `excerpts[]?` (`path`, `first_line`,
  `lines[]`, `next_line?`). Items keep their priority order and are cut to fit; `omitted`
  items count what is missing between output lines and are not part of `shown`; text output
  is at most `--lines` lines (minimum 5, default 30, values above 200 are capped with a
  note) of at most 200 characters, code text keeping at least 120 after a long path: header,
  items, notes, `next:`, the logs of project commands, footer; excerpts follow the items outside that bound. An item line is
  `kind  path:line[-end]  name  detail  [confidence]  <source when several>`; `find` writes
  each path once and continues with `match  :LINE  text`. Deterministic for identical tool
  output; timings, tool probes and log paths go to `meta`.
* **Excerpts**: numbered source lines that save the read after a lookup, at most 80 per
  answer, clipped at 300 columns in text. `sym` attaches a single definition (three lines
  above it and its span, 15 lines when the tool reports no end; `next:` names the
  `kb read` for the rest) or the head of each of two to four; `find` and `callers` attach
  the lines around one to four matches or call sites. An import line (`import`, `package`,
  `use`, `pub use`, `using`, `#include`, `from x import y`) is listed and not shown.
  Several excerpts are headed by their path, once per file; a single one is headed unless
  every shown item is in its file, so also when no item is shown. `next_line` is present
  only when the 80 lines of the answer ended inside a located span. An excerpt with
  control characters is left out, and all excerpts of one answer together hold at most
  32 KiB.
* **`read`**: `kb read <path> [FIRST [LAST]]` prints numbered lines of one file of the code
  root's working tree, headed by its path: 40 lines from `FIRST` by default, at most 240; a
  longer request names the line to resume at, and the last line of the file is marked.
  Further ranges need `FIRST` and `LAST` of the first one:
  `kb read <path> FIRST LAST [[<path>] FIRST LAST]...`, a group without a path being another
  range of the file named last; at most 12 ranges (more are `INVALID_INPUT`) and 240 lines
  per call, of which every later range is left up to 80, the ranges beyond 240 lines named
  in a closing `-- not read` line.
  The path is exact, or a unique path suffix or file stem among the files Git lists; no such
  file and a range past the end are `NOT_FOUND`. `read` runs no tool and its result is not a
  `kb.answer.v1` answer.
* **Misses**: when no tool finds the name, `sym`, `callers` and `impact <symbol>` scan the
  text of the checkout for whole-word uses of the name as written, up to 200 matching
  lines per file (a `sym` narrowed by `--file` or `--kind` keeps the plain miss). The
  answers of that scan drop the hand-over notes ``<tool> did not find `<name>` ``.
  * A line that could declare the name without a keyword makes `sym` answer with it as a
    `definition` of confidence `possible`, exit 0, without the note about similar symbols.
    The shapes, chosen by file extension: C family and Java `Type name(` where every word
    before the name is shaped like a type, modifier or annotation; Go `func (r T) name(`;
    JavaScript and TypeScript `name(...) {` or `name(...): T {` with the parameter list
    closed on the line and no arrow or `function`; Rust `static NAME`. Enum entries and
    other shapes are not recognised.
  * A name that is used but has no recognisable declaration is `NOT_FOUND` with at most
    five `reference` items, one per file (a code line rather than an import line), and
    `next: kb callers <name>` when more files use it. `callers` and `impact` give this
    answer only when no tool of their route answers from text: `git-grep`, on which the
    default routes end, answers exit 0 with a note. For `callers` it is
    ``no line of this checkout reads as a declaration of `X`; these lines are textual
    uses of `Y` in it``, for `impact`
    ``no line of this checkout reads as a declaration of `X`; the affected files hold
    textual uses of `x` ``. `x` is the last segment of the name; `X` is the type before
    the dot of `Type.member`, else that segment; `Y` is the dotted symbol when a type
    stands before the dot, else that segment.
  * A name that occurs nowhere is `NOT_FOUND` (`does not occur`) with the number of files
    covered. It was looked for as a whole word, as written; `find` matches parts of words
    and ignores case for lower-case text.
  * A `Type.member` that no line writes while `member` occurs is `NOT_FOUND` with the
    message ``no line writes `Type.member` ``, the note ``no line of this checkout writes
    `Type.member`; `member` occurs in it`` and the follow-ups `kb sym member` and
    `kb callers member`. This miss is not final; when `member` does not occur either, the
    answer is `does not occur`. `git-grep` looks a dotted name up by its last segment, so
    where it answers, the answer is that of `member`: always for `impact`, for `sym` and
    `callers` unless the type before the dot has no declaration in the checkout.

  `find` tries other readings of a missed text or glob first and says so in a note
  ([agent-cli.md](agent-cli.md)).
* **Coverage**: `find` through `ripgrep` searches hidden files too (never `.git`), honours
  ignore rules and enters submodule work trees. `git-grep`, the text scan behind a miss and
  the name matching of `read` cover the tracked and untracked files that Git does not
  ignore: hidden files included, submodules not. When `.gitmodules` lists a submodule other
  than the mounted knowledge base, the scan's `does not occur` and used-without-declaration
  answers carry `submodules of this checkout were not scanned` as their second note.
  `read` opens any existing file given by its exact path, ignored or not.
* **`doc`**: for a path (or the definition paths of a symbol, at most 3) runs the context
  selection of `--intent implement` (budget large, at most 20 supplementary units). By
  default it prints the source location, or a `kb read` command for an existing
  documentation file, the ids and titles of the records that apply to or cite the path,
  their document anchors and the ids of repository-wide records as `guidance`; statements
  are read with `kb show <id>` or `kb context`. `--format human` and `--json` keep the
  feature detail: registry features in scope, the feature record's purpose, invariant
  statements, contracts, the feature record's `source` anchors as entry points, boundaries
  as limits, gaps and decisions, with policies that also apply as a note. Incomplete
  knowledge, a KB without records and a path that is not in the checkout (its records are
  matched by scope only) become notes; the knowledge source names the revision, freshness and
  completeness. `doc` exits 0 unless the subject cannot be resolved; it is orientation,
  `context` remains the obligation contract.
* **`impact <symbol>`**: the routed dependents (the target itself excluded), then the
  features and records governing the affected files (one line each); a knowledge failure
  becomes a note. Diff mode (`--base`/`--head`/`--working-tree`) is unchanged (§11).
* **`check`**: files from the arguments (each in the work tree, or deleted since `HEAD` and
  then skipped with a note; anything else is `NOT_FOUND`), else the work-tree diff against
  `--base` (default `HEAD`, deletions excluded). Runs every `command` tool whose `paths` match (argv with
  `{files}` → matched files, `{kb}`/`{host}` prefixes expanded), validates the profile's
  knowledge when files under its content prefixes changed (configuration, registry,
  records), and with `--base` evaluates declared probes
  through `verify` (only with a host repository; otherwise a note says they were skipped). `--plan` runs nothing. Failure of any part: `CHECKS_FAILED` (46).
  All results come first; the output of the failed checks follows and shares the remaining
  lines, at least six each.
  Commands come only from the registry; nothing a record supplies is executed (ADR 0015).
* **`tools`** lists routes (and the tool that would answer), tools with adapter,
  capabilities, version, availability and whether the code root has a CodeGraph index. It
  asks for the versions of at most 8 programs at a time and starts no CodeGraph process.
  `--brief` prints every capability as a word list, outside the `--lines` bound.
  **`doctor`** adds `tools` (fail when a routed capability has no available tool, warn when
  symbol requests fall back to lexical answers or a check program is missing) and
  `code-index` (warn when the routed CodeGraph index is absent or incomplete).
* **Feature documents**: a `feature` record over 60 lines is `FEATURE_TOO_LONG` (warning).
