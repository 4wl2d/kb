# Running a downstream knowledge base

How a product creates and operates its downstream KB: forking, initialization, mounting into
host repositories, agent integration, CI and merge request workflow, upgrades and recovery.
The normative contract is [architecture.md](architecture.md); this guide explains how to use
it. Freshness, selection and the trust model are detailed in
[snapshots-and-trust.md](snapshots-and-trust.md); every error code in
[troubleshooting.md](troubleshooting.md). Turning the initialized structure into real
knowledge is covered by [BOOTSTRAP.md](../BOOTSTRAP.md).

Placeholders: `<your-git-host>/<org>/<kb-repo>.git` is your product KB repository,
`<upstream-url>` the kb upstream, `.kb` the conventional mount path. Output excerpts were
captured from the schema-1 baseline in local scratch repositories; historical hashes/counts
are illustrative. Current authoring uses schema 2 and skill protocol 3. Long absolute paths
are shortened to `<...>`.

## 1. Roles and ownership

| repository | contains | changed by |
|---|---|---|
| upstream kb | engine (`core/`, Cargo files, installers), schemas, migrations, templates, skills, docs, release machinery; no project data | upstream maintainers |
| downstream KB (one per product) | the upstream history and engine **plus** `project/` (knowledge, registries, routing tests, skill settings, tool registry) | knowledge through reviewed merge requests; engine only through `kb update` |
| host repositories (mobile, backend, libraries, ...) | code; the KB mounted at `.kb` (or a separate checkout); generated skill files and instruction blocks | normal code review |

Engine-owned paths are listed in `core/release.toml` (`engine_paths`: the installers, `kbw`, Cargo files,
`rust-toolchain.toml`, `core`, `docs`, `README.md`, `BOOTSTRAP.md`, `AGENTS.md`,
`CONTRIBUTING.md`, `SECURITY.md`, `CHANGELOG.md`, `LICENSE`, `.gitignore` and the two
upstream workflows). Project-owned: `project/`. Edits to engine paths in the downstream are
reported by `kb update divergence` (`ENGINE_DIVERGED`, exit 43) unless declared as
`[[engine_patches]]` with a reason in `project/upstream.toml`. Put project documents in
`project/` or in paths outside `engine_paths`. The downstream security policy is one of
them: render `core/templates/security/SECURITY.md.tmpl` to `.github/SECURITY.md` (outside
`engine_paths`, so no divergence) and never edit the root `SECURITY.md`, which covers the
engine and is updated with it. GitHub looks for the policy in `.github/`, then the repository
root, then `docs/`, so reporters see the downstream policy rather than the engine's; on other
hosts, link `.github/SECURITY.md` from your own documentation.

## 2. Create the downstream

Create one repository per product that keeps the upstream history (a platform fork or a
private copy). Do not squash or re-initialize the history: `kb update prepare` merges
upstream commits and `kb update divergence` compares against the upstream commit recorded
in `project/upstream.toml`.

```sh
git clone <upstream-url> <kb-repo> && cd <kb-repo>
git remote rename origin upstream
git remote add origin <your-git-host>/<org>/<kb-repo>.git
git push -u origin main          # publish the product repository with the full history
```

**Without engine sources.** A downstream may drop the engine and keep only `project/`,
`.gitignore`, `core/release.toml`, `core/templates` and `core/skills` (remove `Cargo.toml`,
`Cargo.lock`, `rust-toolchain.toml`, `core/cli`, `core/providers` and, if you like, `docs`
together). Every developer's installed `kb` then reads the KB directly: no runtime is built
or installed, and `core/release.toml` pins only the contract versions, not the exact engine
([architecture.md](architecture.md), section 9). `core/templates` and `core/skills` must
stay at the release that `core/release.toml` names: `kb propose begin` and
`kb integrate --generate` read them. Keep `install.sh` as well when CI uses the shipped
templates (they install that release with it); their other steps work unchanged, since
`kb update divergence` compares only the engine files that are there and `kb schema --check`
has nothing to check without `core/schemas`. `kb engine bootstrap` and `kb engine install`
do not apply. `kb update prepare` runs its steps with the installed `kb`. New files in engine
directories you removed are left out and listed (`left_out`), but every engine file you
removed and the upstream changed is a conflict. In the update worktree, remove those again
and commit the merge:

```sh
git rm -rq --ignore-unmatch Cargo.toml Cargo.lock rust-toolchain.toml core/cli core/providers docs
git commit --no-edit
```

Moving the files you keep to a newer release by hand, in one reviewed change, does the same.

`origin` must be the product repository: it is the approved source that every knowledge
query checks. The `upstream` remote is only a convenience; `kb update` takes the upstream
URL explicitly.

## 3. Initialize and adapt

```sh
kb engine info                       # which engine serves the checkout; see "Moving from kbw to kb"
git switch -c feature/kb-init
kb init --name "<Product>" --namespace <ns> --upstream-url <upstream-url>          # dry-run
kb init --name "<Product>" --namespace <ns> --upstream-url <upstream-url> --apply
git add project .github/workflows/kb-knowledge.yml .github/pull_request_template.md .gitlab
git commit -m "Initialize the project knowledge base"
```

Run `init` right after forking: it records the current `HEAD` as the upstream base
(`revision` in `project/upstream.toml`). Options (`--remote`, `--approved-ref`, `--kb-path`,
`--harness`) and the created files are listed in [BOOTSTRAP.md](../BOOTSTRAP.md#2-initialize-project).
Then adapt the knowledge base with BOOTSTRAP.md (manually or with the
[adaptation prompt](prompts/adaptation.md)) and merge the result through review.

Init also creates subsystem/checklist/glossary scaffolding, `change-types.toml`, KB review
templates and `.gitlab/ci/kb-knowledge.yml`; it preserves existing CI/MR files. A GitLab team
must include that job from its existing entrypoint. Domain harvest produces concrete
feature state/transition/scenario packs, contracts/consumers, invariants, decisions and
glossary from evidence, with accepted/proposed/gap counts. A new fact stays draft until
review; initialization never manufactures accepted domain knowledge.

Init also writes `project/tools.toml`, the tool registry
([agent-cli.md](agent-cli.md#tool-registry)): which code tools answer `sym`, `callers`,
`impact <symbol>` and `find`, and which checks `kb check` runs for changed files. A KB that
describes several repositories declares the checks per repository with repo-qualified
globs, for example `paths = ["mobile:app/**/*.kt"]`; such a glob matches only in the host
that the registry identifies as `mobile` (see the synthetic example's `tools.toml`). The
file is trusted configuration and is reviewed like code: `kb check` runs its argv exactly
as written, without a shell, in the host repository.

## 4. Mount the KB in host repositories

kb identifies the host repository through Git, never through folder names: the Git top
level of the current directory (or `--host`), or the superproject when you run inside the
KB submodule itself. The registry repo of the host comes from `.kb.toml repo = "<id>"` or
from matching the host's remote URLs against `remotes` in `project/registry/repos.toml`
(scheme, credentials and a trailing `.git` are ignored). Linked worktrees of a host are
supported: mount the KB in each of them (`git submodule update --init -- .kb`), or name one
checkout for all with `--root` or `KB_ROOT`. A linked worktree that lies inside the host's
own directory does not take the KB of the enclosing checkout by itself.

### 4.1 Git submodule (conventional `.kb`)

```sh
# in the host repository, on a branch
git submodule add <your-git-host>/<org>/<kb-repo>.git .kb
git commit -m "Mount the knowledge base at .kb"
kb engine info                # from anywhere in the host: the KB at .kb and the engine serving it
```

Other developers install `kb` once (README.md, "Install and update") and run
`git submodule update --init -- .kb`. When `kb engine info` reports the runtime as missing
(the KB's engine differs from the installed `kb`), run `kb engine install` (the release of
the KB's engine version) or `kb engine bootstrap` (a source build); both are explicit.
The gitlink recorded in the host's `HEAD` is the **host pin**. kb reads it and never
changes it: reading commands do not pull, merge, reset, check out or update submodules.

```text
$ kb context --intent implement --task "Retry the token refresh" --path app/auth/TokenRefresher.kt
snapshot: c0e732dff499 (latest, freshness=verified); approved=yes; ref=origin refs/heads/main; ...; latest=c0e732dff499; pin=c0e732dff499; ...
host: repo=mobile (remote); head=319558f5b7ea; versions=mobile=2.3.0
scope: repos=mobile; modules=mobile.auth; features=login; concepts=auth-token (alias `token refresh`)
status: COMPLETE
```

### 4.2 Separate checkout with `.kb.toml`

Without a submodule, bind the host with an optional `.kb.toml` in the host root (strict
TOML; unknown fields are errors):

```toml
schema = 1
repo = "backend"          # registry repo id (otherwise matched by remote URL)
pin = "6a434be45089"      # KB revision this host is tested with (resolved in the KB checkout)
selection = "pinned"      # default for --snapshot auto: auto | latest | pinned
```

Run `kb --root <kb-checkout> ...` inside the host (or `KB_ROOT=<kb-checkout>`), or run kb in
the checkout with `--host <dir>`. The generated skill and instruction blocks tell agents to
run `kb --root <kb_path> ...` (plain `kb` when `kb_path` is `.kb`), where `kb_path` is
host-relative and may not contain `..`. If the checkout
is not at that path, `kb integrate` warns `KB_PATH_MISMATCH`. It also warns
`BUNDLE_STALE` when the committed bundle differs from what `kb integrate --generate`
renders now (it installs the committed, reviewed bundle; regenerate it through review) and
`BUNDLE_UNVERIFIED` when the bundle cannot be re-rendered to check it (the message gives
the cause). The simplest layout is a
plain clone at `kb_path` inside the host, excluded from the host's Git (for example in
`.git/info/exclude`), with the pin in `.kb.toml`.

### 4.3 Snapshot selection

Freshness and selection are separate. Every `context`, `show`, `search` and `impact` call
fetches the approved ref into an isolated mirror (`.cache/git/`); `--snapshot` chooses what
to read:

| `--snapshot` | reads | notes |
|---|---|---|
| `auto` (default) | `.kb.toml selection` if set; else the approved tip, unless a host pin differs from it | a pin that differs from the tip → `UPDATE_REQUIRED` (exit 21) with both revisions |
| `latest` | the approved tip | the pin is still reported; never called "latest" itself |
| `pinned` | the host pin (gitlink or `.kb.toml pin`) | freshness is still verified; the tip is reported |
| `<revision>` | that commit | not reachable from the approved tip → `approved=no`, at best `partial` |
| `working-tree` | the KB working tree | never approved; at best `partial` |

```text
$ kb context --intent implement --task "Retry the token refresh" --path app/auth/TokenRefresher.kt
error[UPDATE_REQUIRED]: the host pins KB revision c0e732dff499 but the latest approved revision is 6a434be45089
  details: {"latest_approved":"6a434be4508908b10841c7f6f908bdd39e050373","pin":{"path":".kb","revision":"c0e732dff499c1d3a9d43db3ba81fa6acc6fa002","source":"submodule"}}
  hint: select --snapshot pinned to use the pinned knowledge (both revisions are reported), --snapshot latest to use the approved tip, or update the host pin through review
```

The `snapshot` setting of `project/skill-config/skill.toml` controls what agents pass:
`latest` or `pinned` is written as `--snapshot` into every command the generated skill
shows; `auto` (the default) writes nothing, so the host's `.kb.toml selection` or the
`auto` rule decides.

Host detection and selection rules in full: [snapshots-and-trust.md](snapshots-and-trust.md#selection).

## 5. Host integration and managed blocks

The KB carries a committed skill bundle in `project/skill-config/generated/` (rendered by
`kb integrate --generate --apply` from `core/skills/` and `skill.toml`). Each host
installs it with `kb integrate`; dry-run is the default:

```text
$ kb integrate --apply
kb integrate (apply): host <...>/mobile
  create    .agents/skills/kb-change/SKILL.md
  create    .agents/skills/kb-document/SKILL.md
  create    .agents/skills/kb-review/SKILL.md
  create    .agents/skills/kb/SKILL.md
  create    .agents/skills/kb/references/harnesses.md
  ...
  create    .claude/commands/kb-change.md
  ...
  create    .claude/commands/kb.md
  ...
  create    AGENTS.md [block kb-instructions]
  create    CLAUDE.md [block kb-instructions]
  create    .kbw/integration.lock
host integration written; review and commit it (including the lock)
```

| harness | skill set / pointer | native instruction target |
|---|---|---|
| Claude Code | `.claude/skills/<skill>/` when primary; otherwise one `.claude/commands/<skill>.md` per skill points at the shared skill set | `CLAUDE.md` |
| Codex | shared `.agents/skills/<skill>/` | `AGENTS.md`; an existing `AGENTS.override.md` gets a pointer |
| Cursor | shared `.agents/skills/<skill>/` | `.cursor/rules/kb.mdc`, `alwaysApply: true` |
| Grok Build | `.grok/skills/<skill>/` when primary; otherwise the shared skill set | `AGENTS.md` |
| GitHub Copilot | portable/shared skill set pointer | `.github/copilot-instructions.md` |
| Junie | portable/shared skill set pointer | `AGENTS.md`; an existing `.junie/AGENTS.md` gets a pointer |

* Instruction files change only between `<!-- kb:begin kb-instructions -->` and
  `<!-- kb:end kb-instructions -->`; every other byte is kept, and missing files are created.
* `.kbw/integration.lock` records what kb installed. A generated file or block edited by
  hand is a conflict: `--apply` writes nothing and fails with `CONFLICT` (exit 45);
  `--check` fails with `DRIFT_DETECTED` (exit 42). `--apply --force` overwrites explicitly.
  Project-specific additions belong in `notes` of `skill.toml`, not in generated files.
* A second `--apply` is a no-op ("host integration is up to date; nothing written").
* Exactly one copy of the skill set is installed, in one skill directory. Selection order
  is agents (Codex/Cursor), Claude, Grok, then portable `.kbw/skills/`. Secondary files
  point at it. Previously managed duplicates are removed only when their locked hashes
  still match; local edits conflict.
* Accepted unconditional product policies/invariants with `delivery = "always"` form a
  core capped at 600 estimated tokens. Native instruction/skill byte caps are enforced;
  nothing is truncated. Context reuses that core only with a verified installed receipt.
* `kb integrate --probe` checks installation and produces a challenge for a fresh
  harness session. It does not run a model or claim runtime loading. Preserve actual
  version/response/tool-call evidence when executing a load probe.

The skill set has four skills, installed side by side: `kb` (commands, answers, recovery
and references), `kb-change` (the change procedure), `kb-review` and `kb-document`
([core/skills/README.md](../core/skills/README.md)). They name kb commands only; which code
tool answers is decided by `project/tools.toml`, so connecting another tool changes no
skill.

Structural code answers need the code tool in each host checkout. With the default
registry, `sym`, `callers` and `impact <symbol>` use the host's live CodeGraph index and fall
back to a lexical git grep when it is missing, which the answer reports. kb never creates
the index: create it once per host checkout with `codegraph init --yes <host root>` and keep
`.codegraph/` out of Git (for example in `.git/info/exclude`). `kb tools` and
`kb doctor` (checks `tools` and `code-index`) show what this machine can answer.

Instruction files and skills are text: they make the protocol available to agents but do
not enforce it, and kb uses no undocumented harness hooks.

## 6. CI and merge request templates

| template (`core/templates/`) | install as | checks |
|---|---|---|
| `ci/github/kb-knowledge.yml` | KB: `.github/workflows/kb-knowledge.yml` (created by `init`) | bootstrap, `validate`, `validate --base origin/<target>` on PRs, `integrate --generate --check`, `update divergence`, `schema --check` |
| `ci/gitlab/kb-knowledge.gitlab-ci.yml` | KB: init copies `.gitlab/ci/kb-knowledge.yml`; include it from the existing entrypoint | the same |
| `ci/github/host-kb-impact.yml` | host: `.github/workflows/kb-impact.yml`; set `KB_PATH` | submodule checkout (no recursion), bootstrap, `impact --base origin/<target> --statement <description> --snapshot pinned --check`, `integrate --check` |
| `ci/gitlab/host-kb-impact.gitlab-ci.yml` | host: copy the job into `.gitlab-ci.yml` | the same |
| `mr/github_pull_request_template.md`, `mr/gitlab_merge_request_template.md` | host PR/MR templates | knowledge learned, `kb-impact`, linked-MR checklist and optional applicability labels |
| `mr/kb_review.md` | KB: `.github/pull_request_template.md`, `.gitlab/merge_request_templates/Knowledge.md` | named review, evidence ladder, accepted/proposed/gap counts |
| `ci/*/host-kb-verify*`, `ci/hooks/commit-msg` | optional host CI/hook integration | declared probes on committed/staged input; native exit codes |
| `ci/*/host-knowledge-from-change*` | opt-in post-merge workflow | frozen work order, draft agent, fresh revalidation, separately authorized draft MR publication |
| `ownership/CODEOWNERS.tmpl` | adapt by hand; owners are explicit parameters | none |
| `security/SECURITY.md.tmpl` | KB: `.github/SECURITY.md` (never the engine-owned root `SECURITY.md`); the contact is an explicit parameter | none |

KB CI also runs strict routing, anchor, drift and ledger checks with pinned host inputs
from `project/ci/hosts.tsv` and an explicit calendar reference. Missing evidence does not
become a green check. Post-merge accrual keeps model/read credentials separate from the
protected publication job, handles reviewed merge/squash/rebase ranges without guessing
parents, and never accepts a draft. Review the configuration and authority requirements
in [the CI guide](../core/templates/ci/README.md) before enabling these optional jobs.

Host CI reads the pinned KB revision (`--snapshot pinned`) because `auto` returns
`UPDATE_REQUIRED` whenever the approved tip is ahead of the pin, which is the normal state
between merging knowledge and updating the pin. Freshness is still verified. The host CI
templates therefore need a pin (a KB submodule gitlink or a `.kb.toml` `pin`); a host that
mounts a separate checkout without a pin changes `--snapshot` in its copy of the template.
The commit-msg hook also works in a host without a pin and selects its snapshot as follows.

When `KB_SNAPSHOT` is set, the hook passes it as-is. Otherwise, if the host's `.kb.toml`
declares `selection`, the hook passes `auto` and the engine applies that selection.
Otherwise, if the host pins the KB (a gitlink at the KB path in `HEAD`, or a `.kb.toml`
`pin`), it passes `pinned`; otherwise it passes `auto`, the approved tip. `KB_OFFLINE=1`
adds `--offline`. The hook honors `commit.cleanup`; when that is unset and `GIT_EDITOR` is
exactly `:`, the hook cannot tell whether Git will strip comments, so it checks both the
whitespace-cleaned and the comment-stripped message and rejects only if both fail (CI on
the committed message stays authoritative); a message of only comments is checked
whitespace-cleaned, because Git aborts an empty message. The `git commit --cleanup=<mode>`
and `--allow-empty-message` flags are invisible to hooks; to skip the editor, use
`GIT_EDITOR=true`.

The `kb-impact` block (exactly one per description) is how a merge request acknowledges its
knowledge impact:

```markdown
<!-- kb-impact:v1
kb_change = "linked"
reason = "The retry behavior is captured by the refresh-backoff invariant in the KB merge request."
change_id = "AUTH-42"
-->
```

| field | rule |
|---|---|
| `kb_change` | `none` (no knowledge affected), `linked` (a separate KB merge request), `included` (this change updates the KB submodule pointer) |
| `reason` | required, non-empty, in every mode |
| `kb_revision` | optional, 7–64 hex characters; not allowed with `none` |
| `change_id` | optional shared id, 1–128 characters on one line; `linked` needs `kb_revision` or `change_id` |
| `applicable`, `not_applicable`, `applicability_reviewed` | optional human applicability labels used by history evaluation; no labels means unknown, not perfect coverage |

`kb impact --check` fails with `IMPACT_UNACKNOWLEDGED` (exit 44) when the diff touches
knowledge-linked files or files with unknown coverage and neither the pointer changes nor a
valid block acknowledges it, when the block is malformed, and when it contradicts the diff
(`none` with a pointer change, `included` without one while a KB submodule is known). It
checks presence and structure only; reviewers judge the reasoning. Unknown coverage means
that no record is linked to a file, not that no knowledge is needed.

```text
$ kb impact --base main --snapshot pinned --check
snapshot: c0e732dff499 (pinned, freshness=verified); approved=yes; latest=6a434be45089; pin=c0e732dff499
...
summary files=2 covered=1 unknown=1 affected=8 stale-anchors=0
...
error[IMPACT_UNACKNOWLEDGED]: 8 affected record(s) and 1 file(s) with unknown coverage are not acknowledged: ...
$ kb impact --base main --snapshot pinned --check --statement mr.md
check ok acknowledgement-required=true: acknowledged: linked KB change (change_id AUTH-42); the link itself is not verified
```

The GitHub host workflow also triggers on `edited`, so fixing the block re-runs it. On GitLab,
editing the description does not start a pipeline, and long descriptions are truncated in
`CI_MERGE_REQUEST_DESCRIPTION`, so keep the block near the top. The template comments state
these prerequisites.

## 7. Linked merge requests

Knowledge is written together with the implementation, reviewed before it is accepted, and
published by merging into the approved ref. When code and knowledge change together:

1. **Prepare knowledge.** In the KB (for example in the host's `.kb` checkout, on a new
   branch), write draft records or edits with evidence, run `kb validate`, and open the
   KB merge request.
2. **Test the code with that KB revision.** From the host:
   `kb context --include-proposals ...` (local KB changes as a labeled overlay, never
   mandatory) or `kb context --snapshot <kb-commit> ...` (that exact commit; reported as
   `approved=no` and at best `partial` until it is merged).
3. **Open the host merge request** with `kb_change = "linked"` and a `change_id` shared by
   both merge requests (or the KB commit as `kb_revision` once it exists).
4. **Merge the reviewed knowledge** into the approved ref. Automatic edits made after
   approval are not reviewed knowledge.
5. **Update the host pin through review**, in the host merge request or a follow-up:

   ```sh
   git -C .kb fetch origin
   git -C .kb checkout --detach origin/main
   git add .kb && git commit -m "Update the KB pin (AUTH-42)"
   ```

   With the pointer updated in the diff, the block becomes `kb_change = "included"`:

   ```text
   impact base 319558f5b7ea merge-base 319558f5b7ea head ead6bd607662 repo mobile kb-pointer c0e732dff499 -> 6a434be45089
   check ok acknowledgement-required=false: acknowledged: the KB change is included (KB pointer updated)
   ```

Rules: reference only commits that already exist (the KB commit from the host, never a host
SHA from the KB), so there are no cyclic SHA dependencies; use `change_id` to connect the
two requests. Merges in two repositories are never atomic: until the pin update lands, the
host runs with the previous KB revision, and several hosts may pin different revisions.

## 8. Routine sync versus upstream upgrade

These are different operations in the same downstream:

| | routine sync of the project origin | upstream upgrade |
|---|---|---|
| what moves | knowledge merged into the product KB's approved ref | engine, schemas, migrations, templates, skills from upstream |
| how | automatic per-call freshness; `kb sync` to inspect; pin updates in hosts through review | `kb update check` → `update prepare` → review → merge |
| writes | only kb's isolated mirror cache | `prepare` only: the ref `refs/kb/upstream/<ref>`, a `kb-update/<ref>` branch and a worktree under `.cache/update/` |

`kb sync` fetches the approved ref and reports the tip, the local KB checkout and the host
pin; it modifies nothing else:

```text
$ kb sync
kb sync: refs/heads/main on origin (<...>/kb-demo-origin.git)
  freshness:      verified (fetched now)
  approved tip:   6a434be45089 (unchanged)
  local KB HEAD:  c0e732dff499 on main: 0 ahead, 1 behind approved
  working tree:   clean
  host:           <...>/mobile
  host pin:       c0e732dff499 (submodule .kb): 1 commits behind approved
  nothing modified: kb writes only to its isolated mirror cache; the KB checkout (HEAD, branches, index, working tree) and host pins were left as they were
```

Upstream upgrades run in the KB checkout:

```sh
kb update check --upstream <upstream-url> --ref <tag-or-commit>     # read-only prediction
kb update prepare --upstream <upstream-url> --ref <tag-or-commit>   # reviewable branch
kb update divergence                                                # engine drift report
kb update abandon kb-update/<ref>                                   # dry-run: what would be removed
kb update abandon kb-update/<ref> --apply                           # discard a prepared update
```

```text
$ kb update check --upstream <...>/upstream --ref v0.1.1
update check: upstream v0.1.1 = 323c06a5ab5e (from <...>/upstream)
  versions: unchanged
  schema: project [1] -> target 1 (migrates from [0])
  merge with HEAD 6a434be45089: clean
  engine divergence: 0 path(s), 0 declared patch(es)
```

* `check` fetches the upstream into an isolated cache and predicts the merge with
  `git merge-tree`; it writes nothing to the KB repository. Unsupported project schema →
  `UNSUPPORTED_SCHEMA_VERSION` (13); predicted conflicts → `UPDATE_CONFLICT` (51).
* `prepare` creates the branch `kb-update/<ref>` (or `--branch kb-update/<name>`) in a linked
  worktree under `.cache/update/`, merges the upstream commit with hooks disabled, then runs
  the target engine there (this `kb` with the worktree as root, so engine selection runs
  the worktree's engine): explicit `kb engine bootstrap` (a source build only when no runtime
  serves its fingerprint yet), `migrate --apply`, `integrate --generate --apply`, `validate`; it records the new base in
  `project/upstream.toml` and commits. The main checkout (HEAD, index, work tree, other
  branches, runtime) is not modified and nothing is pushed. Conflicts stop with
  `UPDATE_CONFLICT` and leave the worktree for manual resolution; kb never resolves
  semantic conflicts. The one exception carries no decision: `project/README.md`, the
  upstream's placeholder that `kb init` replaced, stays as it is in your `HEAD`; `check`
  and `prepare` list it as `resolved`. A downstream without engine sources (section 2) does
  not get new files in engine directories it removed; both list them as `left_out`. A
  failing step stops with `UPDATE_FAILED` (53).
* Then: review `git diff HEAD...kb-update/<ref>`, push the branch yourself, open a merge
  request (the `kb-knowledge` CI runs), merge after review, and remove the worktree
  (`git worktree remove`).
* To discard an attempt instead, `update abandon <branch>` first shows what it would remove
  (the commit, the worktree, the number of uncommitted files in it and the commits not in
  `HEAD`); `--apply` removes the worktree and deletes the branch. A worktree with
  uncommitted, untracked or conflicted files, such as one left by `UPDATE_CONFLICT`, is
  refused with `CONFLICT` (45) unless you add `--force` (`--apply --force`). Only
  `kb-update/*` branches whose worktree is under `.cache/update/` are removed.
* Both commands fetch under the project's transport policy (`allowed_protocols` in
  `project/project.toml`); a local upstream path needs `"file"` there. `--offline` does not
  apply to them.

## 9. Coordinated upgrades

For this upgrade, document schema 1 → 2 changes only the declarations and preserves ids,
kind, status, comments, body and existing facts. Skill protocol changes to 3 (schema 2
raised it to 2, the agent CLI of [ADR 0016](adr/0016-agent-cli.md) to 3), index schema to 2
and parser version to 6. `update prepare` runs the adjacent migration and regeneration in
its review worktree; a manual migration remains previewable with `kb migrate` before
`--apply`. Host-binding, routing and skill-config schema numbers remain independently 1.
New engine templates do not overwrite an existing downstream's `project/` or host CI.
After the mechanical update, copy/adapt CI/MR templates, re-run adaptation v2 in re-run mode
for domain harvest, then use maintenance v2. Content does not appear from an engine update
alone. Run [Tier A](evaluation.md) and the relevant held-out acceptance before changing
measurement-dependent defaults.

One reviewed update branch carries the engine, the migrated knowledge, the schema versions
and the regenerated skill together. After it is merged, hosts still pin older KB revisions:

* `auto` in a host whose pin is behind returns `UPDATE_REQUIRED`. When the update changed
  the engine version or a contract version, `--snapshot latest` with the host's older
  engine returns `UPDATE_REQUIRED` too: kb reads `core/release.toml` of a snapshot before
  interpreting it and refuses a different engine version, document schema, index schema or
  protocol. `--snapshot pinned` keeps working. `kb doctor` shows this in advance: its
  `snapshot-engine` check reads `core/release.toml` of the approved tip and of the host pin
  and fails when the revision `--snapshot auto` would read needs another engine.
* Each host upgrades in its own reviewed pin update: move `.kb` to the new revision (as in
  §7); if the update changed engine build inputs, get a runtime for the new engine with
  `kb engine install` or `kb engine bootstrap` (the engine fingerprint changed, and `kb`
  reports `RUNTIME_NOT_BOOTSTRAPPED` until you do), or update the installed `kb` to that
  release with `kb self update`; run
  `kb integrate --apply` for the regenerated skill; commit the pointer and the
  integration files together. Host CI (`integrate --check`) catches a forgotten step.
* Agents started with an older skill fail with `SKILL_OUTDATED` (exit 23) once the skill
  protocol changes; they must re-read the skill or start a new session, because changing a
  file does not update instructions a running model already loaded.
* Knowledge-only commits do not change the engine fingerprint, so routine pin updates need
  no new bootstrap.

Instead of a source build, a runtime can be installed from a release archive built by the
upstream release workflow: `kb engine install` takes the release of the checkout's
`engine_version` (digest from its `SHA256SUMS`), `kb engine install <archive-or-https-url>
--sha256 <hex>` (or `--sha256-file SHA256SUMS`) an explicit one. The digest is verified
before extraction and the archive's `BUILD-INFO` must match this checkout's engine
fingerprint and platform, so a downstream with engine patches needs a source build. No
release has been published yet.

## 10. Offline and failure recovery

| situation | what you see | what to do |
|---|---|---|
| origin unreachable (network, VPN, credentials) | `FRESHNESS_UNVERIFIED` (exit 20); no automatic fallback | fix access; or accept unverified knowledge explicitly with `--offline` |
| explicit `--offline` | `freshness=unverified`, completeness at best `partial`, exit 30 | uses the last fetched approved revision (mirror), else the KB checkout's remote-tracking ref; report it as unverified |
| host pin differs from the tip | `UPDATE_REQUIRED` (21) | `--snapshot pinned` explicitly, or update the pin through review |
| requested revision missing | `SNAPSHOT_NOT_FOUND` (22) | check the revision; fetch it into the KB checkout (for example `git -C .kb fetch origin <branch>`) |
| no runtime for this engine | `RUNTIME_NOT_BOOTSTRAPPED` (exit 54) | `kb engine bootstrap` (needs the pinned toolchain and the crates in `Cargo.lock`), or `kb engine install <archive> --sha256 <hex>` with a local archive and its digest |
| index cache damaged | warning `INDEX_RECOVERED`, query retried once | nothing; `kb index --rebuild` if `INDEX_ERROR` (61) persists; `.cache/` is derived data |
| edited generated files | `CONFLICT` (45) / `DRIFT_DETECTED` (42) | move edits into `skill.toml` `notes`, regenerate, re-apply |

More symptoms and fixes: [troubleshooting.md](troubleshooting.md#offline-recovery).

```text
$ kb context --offline --intent implement --task "Retry the token refresh" --path app/auth/TokenRefresher.kt
snapshot: 6a434be45089 (latest, freshness=unverified); approved=yes; ...
status: PARTIAL
- [partial] FRESHNESS_UNVERIFIED: the approved ref was not checked against the remote in this call
error[CONTEXT_INCOMPLETE]: context is partial: FRESHNESS_UNVERIFIED
```

Fetches run with `GIT_TERMINAL_PROMPT=0`, so credentials must come from a credential helper
or an SSH agent. `kb doctor` checks the environment, configuration, runtime, approved
source, host binding and pin, the engine compatibility of the approved tip and the pin
(`snapshot-engine`), index, tool registry and CodeGraph index (`tools`, `code-index`),
installed skill and engine divergence; `kb doctor --online` also fetches the approved ref
(it cannot be combined with `--offline`). Failed bootstraps, installs and updates leave the
previous runtime and the main checkout intact.

## 11. What administrators must configure

The shipped files report problems; they do not grant or enforce anything by themselves.

| where | setting | why |
|---|---|---|
| KB repository | protect the approved ref (default `refs/heads/main`): changes only through reviewed merge requests, no direct or force pushes | the approved ref is the trust boundary; kb does not call provider APIs to verify approvals |
| KB repository | required approvals, and code-owner review if you use CODEOWNERS | a CODEOWNERS file only requests reviews |
| KB repository | make `kb-knowledge` a required check (GitHub) or require successful pipelines (GitLab) | a workflow file does not block merges |
| KB repository | read access for every developer and every host CI job (keys or tokens as secrets, job-token allowlists) | every knowledge query and the host impact check fetch the KB |
| KB repository | decide whether the inherited upstream workflows run in your fork: the repository variable `KB_ENGINE_CI` set to `disabled` skips the `upstream-ci.yml` job `check`; `KB_RELEASE` set to `disabled` skips every `release.yml` job (`verify`, `build`, `publish`), so a `v*` tag publishes nothing. Set them under Settings > Secrets and variables > Actions > Variables, or with `gh variable set KB_ENGINE_CI --body disabled` and `gh variable set KB_RELEASE --body disabled`; an unset variable or any other value keeps the workflows enabled | both files are engine-owned: editing or deleting them counts as engine divergence. The downstream's own `kb-knowledge` workflow is not affected |
| KB repository | review `project/project.toml` (approved ref, `allowed_protocols`) like code | it is trusted configuration |
| KB repository | review `project/tools.toml` like code | `kb check` runs the argv written there wherever checks run |
| KB repository | publish the security policy at `.github/SECURITY.md`, rendered from `core/templates/security/SECURITY.md.tmpl` with your contact | the root `SECURITY.md` is engine-owned and covers the engine only |
| host repositories | make `kb-impact` a required check; allow CI to check out the KB submodule | files alone do not block merges or grant access |
| host repositories | review pointer updates of `.kb` and changes to `.claude/`, `.agents/`, `AGENTS.md`, `CLAUDE.md`, `.kbw/` | these change what agents read |
| upstream (maintainers) | Actions enabled, `contents: write` for the release job, protected `v*` tags | the release workflow publishes only after an owner pushes a tag |

## Moving from kbw to kb

The per-checkout launcher `kbw` is replaced by one installed `kb` command
([ADR 0017](adr/0017-kb-command.md)). Knowledge is still read by the engine its checkout
pins: `kb` selects the engine built from the checkout's own engine sources by their
fingerprint, as `kbw` did.

* **People.** Install `kb` once (README.md, "Install and update") and run `kb ...` where you
  ran `./kbw ...` or `.kb/kbw ...`; from a host repository it finds the KB at `.kb` by
  itself. Runtimes that `kbw` already built in `.cache/runtime/` are reused, so nothing is
  rebuilt. The `--kbw-*` flags became `kb engine bootstrap|install|package|info|fingerprint`,
  `KBW_*` variables became `KB_*`.
* **Downstream KBs.** Take the engine with the next `kb update prepare` as usual. A kbw-era
  engine runs that step itself: its runner calls `<worktree>/kbw`, which in the new engine
  is the deprecated forwarder to `kb`, so `kb` must be installed on the machine that
  prepares the update. Regenerate the skill bundle on the update branch (`prepare` does it)
  and update the CI files the project installed from `core/templates/ci/` (they now install
  `kb` with `core/templates/ci/install-kb.sh`).
* **Host repositories.** After the pin update, run `kb integrate --apply` (the skills now
  call `kb`, or `kb --root <kb_path>` when the KB is not mounted at `.kb`), rename
  `.kbw.toml` to `.kb.toml` (the old name is still read when it is the only one; `kb doctor`
  warns; both at once is `CONFIG_INVALID`), and replace host CI steps and hooks copied from
  the templates. The integration state directory `.kbw/` keeps its name.
* **Scripts and CI jobs** that still call `<kb>/kbw` keep working while `kb` is on PATH: the
  forwarder runs `kb` for its checkout. It will be removed in a later release.
* **A personal wrapper** named `kb` that ran `<checkout>/kbw` must be replaced by the real `kb`:
  the forwarder detects the loop (`KBW_LOOP`), and the installers do not overwrite such a
  wrapper without `--force`.
