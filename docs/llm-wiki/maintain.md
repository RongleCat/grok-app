# Open-source maintenance (Grok App)

Single playbook for humans and AI maintainers: intake → triage → review → ship.

Related: [release.md](./release.md) (tag / CHANGELOG), [CONTRIBUTING.md](../../CONTRIBUTING.md), [i18n.md](./i18n.md), [dialogs.md](./dialogs.md).

---

## Goals

1. **Capture** community feedback (GitHub Issues, X, PR comments) into trackable Issues.
2. **Triage** severity (`priority:p0|p1|p2`) and area labels within ~48h of report when possible.
3. **Review** external PRs with a fixed checklist; merge small safe fixes fast.
4. **Fix** P0/P1 on `main` with tests + i18n; close Issues from commit/PR body.
5. **Ship** via CHANGELOG + `release-tag.sh` when a batch of fixes is ready (see [release.md](./release.md)).  
   Each release **must** refresh README circular contributor avatars (`scripts/update-contributors.py`; no square table / contrib.rocks dual track).

---

## Labels (required vocabulary)

| Label | Use |
|-------|-----|
| `bug` / `enhancement` / `documentation` | Type |
| `priority:p0` | Blocks core usage (login, send, stuck UI, data loss) |
| `priority:p1` | Major UX / platform breakage |
| `priority:p2` | Polish, nice-to-have, backlog |
| `area:composer` | Input, paste, attachments, + menu |
| `area:session` | Streaming, history, permissions, agent connect |
| `area:auth` | OAuth / account / quota |
| `area:i18n` | Locale strings / hard-coded language |
| `platform:macos` / `platform:windows` | OS-specific |
| `from:community` | X / Discord / external report |
| `good first issue` | Small, well-scoped for newcomers |
| `triage` | Not yet prioritized |

Issue forms: `.github/ISSUE_TEMPLATE/`.

---

## Intake sources

| Source | Action |
|--------|--------|
| GitHub Issues | Primary tracker; use templates |
| X replies under launch posts | Open Issue with `from:community` + screenshot links |
| GitHub Discussions / email | Convert to Issue if actionable |
| PR comments | Fix in PR or open follow-up Issue |

**Do not** leave real bugs only in chat threads.

### X → Issue checklist

1. Quote user handle + post URL  
2. OS / app version if known  
3. Screenshot media URLs  
4. Labels + priority  
5. Link related PRs  

---

## Triage flow

```text
New Issue
  → label type + platform + area
  → priority:p0|p1|p2 (or leave triage)
  → assign or leave unassigned
  → P0: fix or workaround same day if possible
  → P1: target next patch release
  → P2: backlog / good first issue
```

### Priority guide

- **P0**: cannot log in / send / attach; infinite lock; crash loops; silent data wipe  
- **P1**: wrong platform chrome; multi-instance; duplicate history; broken permission allow  
- **P2**: thinking default collapse; Linux package; multi-account; web history import  

---

## PR review (community + maintainer)

### Must pass

- [ ] `pnpm typecheck` && `pnpm test` && `pnpm lint` && `pnpm build:ui`  
- [ ] `python3 scripts/check-code-quality-gates.py --mode final`  
- [ ] `cd src-tauri && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test` (or CI green)  
- [ ] User-facing strings via `src/i18n/messages.ts` (**en + zh** same keys)  
- [ ] No `window.confirm` / `prompt` / `alert`  
- [ ] No OS-default select/menu chrome; no bare transparent `.menu-panel`; overlays use project components + solid/glass surface (see [dialogs.md](./dialogs.md))  
- [ ] No secrets, `auth.json`, local agent homes  
- [ ] Scope matches description; no drive-by refactors  

**Agents:** if the user asked for a PR, run the list above locally first. Do not open a PR or hand over a compare URL while it is red.

### Merge policy

| Kind | Policy |
|------|--------|
| Functional logic fix (clear root cause, tests) | Squash-merge after CI / local check |
| Style **bug** fix (broken layout / clipping / wrong chrome / invisible control — not redesign) | Squash-merge after CI / local check |
| Frontend **UI / visual / IA** change (new chrome, restyle, layout redesign, new panels, copy/IA that changes how a screen looks) | **Do not merge in the agent pass.** Hold until end of the PR batch; maintainer decides |
| Feature / large refactor | Request changes or design note first |
| i18n / permission / agent protocol | Prefer maintainer re-verify against real CLI |
| Security | Follow SECURITY.md; do not discuss exploits in public Issues |

### Agent PR batch cadence (maintainer gate)

When reviewing a batch of open PRs:

1. **Auto-path (agent may merge):** functional logic + style **bug** fixes only — still must pass the checklist above.
2. **Hold for maintainer:** any PR that changes what users **see** on a screen (CSS/layout redesign, new UI chrome, component restyle, settings IA visuals, dialogs/menus look-and-feel, marketing/website visuals, etc.). Label as “UI hold”; do not squash-merge.
3. **End-of-batch report (required before asking to merge held PRs):** list every held PR with:
   - PR number + title
   - Which **pages / surfaces** change (e.g. Settings → Appearance, Composer, session sidebar, What’s New, website landing)
   - What the user would notice after merge (before → after in plain language; screenshots or `gh pr diff` path summary when helpful)
   - Risk notes (regression surface, i18n, dialogs.md / AppWorkbench freeze)
4. Maintainer (铁柱) **拍板** which held PRs to merge; agent merges only after explicit yes.

**Style bug vs UI change:** fixing “menu is transparent / clipped / wrong z-index” is a style bug → merge. “Make the menu look like glass / restyle spacing / new visual language” is UI → hold.

### Adopted community PRs (examples)

- **#1** locale-aware session titles — **merge** (correct i18n for LLM rename)  
- **#2** Grok Build underscore permission optionIds — **merge** (fixes shell tool allow failures)

After merge: thank author on PR; close linked Issues; mention in CHANGELOG under next version (one short sentence per bullet for the What's New popup; see [release.md](./release.md)); **fast-forward local `main`** (next section); **then clean branches**.

---

## Agent git workflow

Product rules stay in `AGENTS.md` items 1–8. Git process lives here so a bugfix squash does not mix with contributor workflow.

### Commit then push

After a fix or feature lands as a local `git commit` on a branch that tracks `origin`, **`git push` in the same turn**. Do not leave commits only on this machine. Opening a PR from GitHub without push ships a stale tip. Skip push only when the user explicitly says not to, or the branch has no remote yet (then `git push -u origin HEAD`). Never push secrets, `auth.json`, personal config, or `.hypergrep/`.

### Merge, then match local to remote

`gh pr merge` writes the squash only on GitHub. Local `main` does not move. Ending the turn there leaves **`origin/main` ahead of local `main`**. That is a failed merge, same class of mistake as a commit that was never pushed.

**Forbidden end state:** for `main`, and for any branch this turn pushed or merged, the upstream is ahead of the local ref.

```bash
git fetch origin
git rev-list --count main..origin/main          # must be 0
git rev-list --count HEAD..@{upstream}          # must be 0 when an upstream exists
```

Steps:

1. `git fetch origin`.
2. If local `main` is behind, fast-forward **before** the next merge. On `main`: `git merge --ff-only origin/main`. From another branch: `git fetch origin main:main` (this refuses a non-fast-forward).
3. `gh pr merge --squash --delete-branch` is allowed. It is not finished until step 4.
4. Same turn, fast-forward local `main` again with the command from step 2.
5. Re-run the counts above. If `--ff-only` fails, stop and resolve. Do not start the next PR, and do not end the turn, while remote is ahead.

Do not merge a second PR until local `main` already contains the previous squash.

### Local CI before opening a PR

If the user asks for a PR, or you are about to open one / hand them a compare URL as “ready to PR”: run the **same checks as** [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) **locally**, and they must pass. Do not open a PR, do not tell the user it is ready, and do not give `compare?...&expand=1` as a go-ahead while these are red. Fix first.

Frontend (repo root):

```bash
pnpm typecheck
pnpm test
pnpm lint
python3 scripts/check-code-quality-gates.py --mode final
python3 scripts/publish-website-downloads.py --self-test
pnpm build:ui
```

Rust (`src-tauri`):

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CHANGELOG Unreleased first sentences must stay ≤ 90 characters (`whatsNew.test.ts`). Local red = not done. This machine can only run macOS clippy/tests; still run them. Do not assume GitHub CI will catch it.

---

## Branch hygiene (merged / finished work)

**Rule:** after work lands on `main` (GitHub merge, squash, or batch integrate), **promptly and safely** delete the remote feature branch and local leftovers. Stale branches hide real WIP and confuse agents.

### When to clean

| Trigger | Action |
|---------|--------|
| PR **MERGED** on GitHub | Delete remote head branch (GitHub “Delete branch” or `git push origin :branch`) |
| PR **CLOSED** with “merged via integrate / squash into main” (not the green Merge button) | Same as merged — content is on `main`; remote branch is obsolete |
| Local `pr-*` / `rebase-pr-*` / `integrate/*` / `merge/*` / `feat/*` with **no unique commits** vs `origin/main` | Delete local branch |
| Git worktree whose branch is fully contained in `main` and has a clean tree | `git worktree remove <path>` then delete the branch |
| After a multi-PR batch land | `git fetch --prune` and sweep remotes + locals in one pass |

### Safe identification (do not guess)

1. `git fetch --prune origin`
2. Fully merged (fast-forward / true merge):  
   `git branch -r --merged origin/main` and `git merge-base --is-ancestor origin/<b> origin/main`
3. Squash / batch integrate (commits not ancestors, but already landed):  
   - `gh pr view <n> --json state,mergedAt` → `MERGED`, **or**  
   - closing comment says integrated / landed on main, **and**  
   - feature symbols / paths exist on `origin/main` (spot-check), **or**  
   - `git cherry -v origin/main <branch>` shows only `-` (already applied)
4. **Never** delete only because a PR is `CLOSED` — confirm content is on `main` or the change was intentionally abandoned.

### Never delete without checks

| Keep / stop | Why |
|-------------|-----|
| `main` (and default branch) | Always |
| Branch with **unique commits** not on `main` and still wanted | Real WIP |
| Branch checked out in a **worktree** | Remove/move worktree first (`git worktree list`) |
| **Locked** Claude/agent worktrees | Unlock or end session first |
| Open PR still targeting the branch | Wait until merge/close |
| Uncommitted changes or meaningful **stash** only on that tree | Save or discard deliberately first |

Stashes are **repo-wide** (shared across worktrees). Removing a worktree does not delete stashes — prune stashes separately if needed.

### Commands (maintainer / agent)

```bash
# Remote: delete landed heads (example batch)
git push origin :feat/foo :fix/bar

# Local: fully contained in main
git branch -d <branch>          # refuses if not merged
# After squash/batch confirmed on main:
git branch -D <branch>

# Worktree fully behind main + clean tree
git worktree remove /path/to/wt
git branch -D <wt-branch>

git fetch --prune
```

Prefer **delete remote soon after land**, then local. Do not force-push `main`. Do not `git push --delete` branches that still have open PRs or unmerged unique work.

### Agent obligations

1. After merging or confirming a land → offer or run branch cleanup in the same session when practical.  
2. Report what was deleted vs what was kept (and why).  
3. If unsure (CLOSED but no integrate note), **verify against `main`** before deleting.  
4. Batch integrate closers (`integrate/remaining-prs`, etc.): treat closed feature remotes as deletable once symbols are on `main`.

---

## Fix → close loop

1. Branch from latest `main`  
2. One concern per PR when possible  
3. Commit body: `Fixes #N` or `Closes #N`  
4. Update `docs/llm-wiki/*` if product rule changed  
5. After land: thank author; close Issues; **delete remote + local finished branches** (see Branch hygiene)  
6. After ship: verify closed Issues; reopen if regression  

---

## Maintenance automation

| Mechanism | Location |
|-----------|----------|
| CI (typecheck, vitest, UI build, cargo test mac+win) | `.github/workflows/ci.yml` |
| Release builds + notes | `.github/workflows/release.yml` + `scripts/release-tag.sh` |
| Stale / needs-info (optional) | can add `actions/stale` later |
| PR template | `.github/PULL_REQUEST_TEMPLATE.md` |

### Maintainer weekly checklist

1. `gh issue list --label priority:p0` — empty or owned  
2. `gh pr list` — review open community PRs  
3. Scan X launch thread for new bugs → Issues  
4. Bump CHANGELOG unreleased notes if fixing on main  
5. When enough P0/P1 landed → [release.md](./release.md)  
6. **Branch hygiene:** `git fetch --prune`; drop merged remotes/locals and idle worktrees (see above)  

---

## Windows session freeze — ops notes

Plan: `docs/plans/2026-09-09-windows-freeze-remediation.md`.

### What was fixed (symptoms → lever)

| Symptom | Lever |
|---------|-------|
| UI freezes mid-stream / on switch | Stream IPC + bg tool journal no longer run under session-map locks |
| Session switch hangs on history load | 15s journal-load deadline; cached transcript kept; recoverable error |
| Retry / reconnect stuck on 连接中 | Claim wait aligned to connect budget; `session_stop` client timeout then force-connect |
| Orphan tool/shell after agent kill | Windows ACP spawn in process group + `taskkill /T /F` tree kill (local only; not SSH/WSL) |
| One terminal tab blocks others | PTY map lock only clones handles; per-session write lock + backpressure timeout |

### Structured diagnostics

Look for these when correlating freezes:

- Frontend console: `[session] journal_load_timeout` / `journal_load_failed` / `connect_claim_timeout`
- Host tracing: `kill_process_tree:*`, `acp kill timeout: fallback process-tree kill`
- Host: stream emit / tool journal persist must not hold `inner` / `background` (regression tests in `session_manager`)

### Desktop runtime integration

Use `--concurrent-pairs 160` in place of `--turns 350` to exercise two
simultaneous chats in one project. A barrier forces the two model requests
to overlap. Each pair shares an idempotency key and tool IDs across chats,
then reads back both files and checks the journals for misplaced results.
The first pair may arrive during startup. Validate any queued receipt against
its session, key and prompt. Every later pair must start directly. Both chats
must finish every turn with one user row and one write in the right order.

Close other copies of Grok App. Run `python3 scripts/test-desktop-runtime.py --app <desktop-executable> --cli <grok-executable> --turns 350` against a build with the UI embedded. Use a unified CLI with local provider support. The harness uses a fresh temporary home and loopback model, edits an existing file and creates a new one with a Unicode name. It verifies both CLI readbacks against disk and checks the session API, idempotency and journal. It terminates only the test instance and removes its temporary data. This measures completed turns. Check the visible transcript separately.

Replace `--turns 350` with `--project-writes` to test the Responses protocol in two separate trusted projects. Both use relative filenames, shared session mode and workspace sandboxing in disposable homes. The first requires a successful edit and creation, then reuses both the write and read call IDs on another file in turn two. Each result must remain under its own prompt after reconciliation. The second must stop at the first Write approval with the original files intact and no completed edits. Neither test contacts a real inference provider.

On Windows, `scripts/Sample-GrokWebView2.ps1` samples the test instance and WebView2 descendants by process role. The manual Windows runtime workflow also exercises a fresh install, hook, permission, resume and parallel child scenarios. To compare with #1411, select `compare_155` in that workflow. It requests `--disable-gpu-compositing` on both runs and repeats the soak with a verified Microsoft Fixed Version archive in the runner's temporary directory. The script checks the live browser version and process continuity. For local comparison, append `--disable-gpu-compositing --fixed-webview2 <directory-containing-msedgewebview2.exe> <four-part-version>` to the Windows soak. This only sets the runtime for the test child. A browser-process OOM report still requires matching OS, runtime and workload evidence.

For heavier testing, add `--stream` to the soak. Every fifth reply sends a
table and a code block in 16 delayed chunks. The final journal must contain
each complete reply in order. The Windows workflow's `inspect_transcript`
option combines this with `--inspect-transcript`. For a local run, build with
`pnpm tauri build --debug --no-bundle --ci --features desktop-viewport-test`.
The test reads numeric counters from the main WebView for the first, middle
and final replies, including virtualized row counts in long chats. It opens
no debugging port. The probe requires the explicit feature, a debug build,
the runtime test flag and a disposable app home. Release builds exclude it.
On Windows, a streamed viewport test of at least ten turns extends one reply
across a real minimize and restore. The check reads the WebView2 memory target,
checks for continued progress while minimized, then checks that the visible
reply grows again after restoration. The requested memory target is separate
from actual browser private bytes.
Keep this workload separate from the shorter replies in earlier reports.

With `inspect_transcript` enabled, an independent `webview` job runs on a
fresh hosted runner. The continuous memory samples stay in the `windows`
job. With `compare_155` enabled as well, the `webview` job runs 16 new
turns on WebView2 155 with `--large-history --inspect-transcript`. It seeds
8,200 rows over 8 MiB and checks that every existing record survives.
Only the debug viewport feature in a disposable home records transfer
counts, revision flags and read latency. A cold open can supply the first
verified revision even if a follow-up request arrives before repair ends.

For long output, use `--large-output --turns 100 --inspect-transcript`.
Each reply is a streamed build log of about 100 KiB. The check verifies
the entire journal and samples the last line in the viewport. Windows keeps
large replies folded to bound the Markdown tree. After streaming finishes,
a short plain-text ending appears below the file card. Check for the saved
attachment, collapsed state and visible ending without expanding the reply.
The last ten turns must continue with incremental repair past 8 MiB.

The recovery check verifies the private profile and the browser child of
its own desktop process before simulating each of two browser exits. In
a fresh profile it can dismiss the optional product tour using its visible
Skip button. Each check requires the expected reply to be on screen and
the sidebar to toggle and return to its previous state. It also checks the
journal, file edits and follow-up turns after the browser restarts.

### Windows smoke matrix (before shipping freeze fixes)

Run on a real Windows build (or CI Windows job) after lock/IPC+timeout stage, then again after process-tree+PTY stage:

1. **Long stream** — multi-minute assistant + thought coalesce; UI stays responsive; switch chats mid-stream  
2. **Rapid session switch** — open 5+ chats quickly; no stuck opening / journal spinner; timeout shows recoverable error with cache  
3. **Retry while connecting** — force retry during 连接中; stop timeout still force-connects  
4. **Tool subprocess cancel** — bash/long tool, Stop; no orphan console windows (Task Manager)  
5. **Abnormal agent exit** — kill grok CLI mid-turn; App recovers to disconnected + cancel chip; reconnect works  
6. **Two PTY tabs** — flood one terminal with output; second tab still accepts type/resize  

Ship gate: stage A (locks + timeouts) can land first; stage B (tree-kill + PTY) after matrix passes.

---

## Agent / AI handoff rules

When an agent maintains this repo:

1. Read this file + `Agents.md` + relevant llm-wiki pages  
2. Prefer **Issues first**, then code  
3. Prefer **merging good community PRs** over reimplementing  
4. Never force-push `main`; never tag without CHANGELOG section  
5. Redact tokens in logs and Issue bodies  
6. After multi-issue work: leave a short status in the PR / reply (what fixed, what remains)  
7. **After land:** safely clear merged remote/local branches and finished worktrees (Branch hygiene) — do not leave long-lived `pr-*` / integrate leftovers  
8. **App shell + AppWorkbench freeze:** never add new `useState` or feature blocks to `src/App.tsx` or `src/app/AppWorkbench.tsx`; put them in domain providers/hooks/components. Combined lines may only decrease (gate ceilings in `scripts/check-code-quality-gates.py`).
---

## Current community backlog snapshot (launch feedback)

Captured from X open-source thread (2026-07-24). Track as GitHub Issues with `from:community`.

| Topic | Priority | Status |
|-------|----------|--------|
| Paste image + file picker in + menu | P0 | ✅ 0.1.1+ (paste / + Files; dead “coming later” string removed) |
| Composer lock when stream stalls | P0 | ✅ 0.1.3 #37 stall cancel + #40 send queue; type allowed except permission |
| Duplicate history on next send / session switch | P0 | ✅ 0.1.3 #35 FSM gate + `clearPriorTurnStreaming`; regression test |
| Login auth code / relay path | P0 | ⏸ deferred (official OAuth works; custom relay separate) |
| Agent connect / provider errors | P0 | ⏳ keep improving G11 copy |
| Permission optionId hyphen vs underscore | P0 | ✅ PR #2 |
| Multi-open Dock | P1 | ✅ single-instance plugin (re-verify if dual Dock icons remain) |
| Titlebar panel toggle overflow | P1 | ✅ traffic-light safe inset 96px |
| Composer placeholder occlusion | P1 | ✅ DOM-aware placeholder hide |
| Thinking / long-chat scroll flicker | P1 | ✅ height-noise filter on stick-to-bottom |
| Plan/Goal sticky bar | P1 | ✅ PR #41 |
| Session title hard-coded Chinese | P1 | ✅ PR #1 |
| Thinking collapse preference | P2 | ✅ auto-collapse default + remember |
| Multi account | P2 | ✅ 0.1.1 |
| Grok Web history import | P2 | ❌ out of scope (local sessions) |
| git worktree UX | P2 | ✅ #46 list+switch; create via project chip (sibling path; no remove) |
| Claude-Code-like pure chat shell | P2 | ❌ product is Agent workbench |
| Arch Linux package | P2 | ✅ document AppImage on Arch (+ optional AUR later) |
| Plugin marketplace install UI | P2 | 💬 design note (CLI remains SoT for install) |
