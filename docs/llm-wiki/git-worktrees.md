# Git worktrees

Community request: [issue #42](https://github.com/RongleCat/grok-app/issues/42).  
CLI alignment: Grok Build `--worktree` / `--worktree-ref` and `grok worktree create` (verified against 1.0.112: `{GROK_HOME}/worktrees/<repo-slug>/<name>`, registered in `worktrees.db`).

## Behavior

When the active project path is a git work tree, the **new-session context bar** shows a **branch chip** (`ComposerWorktreeMenu`) next to the project picker. Opening it lists **local branches** (in-place `git switch`) and linked worktrees from:

```bash
git worktree list --porcelain
```

- Selecting a **branch** runs in-place `git switch` in the current worktree (same directory). Remote-only rows create a local tracking branch (`git switch --track`). A branch already checked out in another linked worktree switches to that worktree instead of failing.
- Selecting a worktree binds the open session (or the unsent draft) to that path as agent **cwd**. The workspace does not change and the path never becomes a project (see *Background-managed worktrees*).
- Soft-fail when `git` is missing or the folder is not a repo (same spirit as Workspace Changes git status).
- **UI:** branch chip is hidden until host confirms `available: true` (non-git → no branch chip). Project menu no longer embeds worktrees.
- **Remove / GC** live in the branch menu (not the project menu). **Creation is opt-in**: the new-session context bar carries a **Worktree** chip (`ComposerWorktreeOptionChip`); only when the user turns it on does a chat get its own worktree on its first message (see below) — there is no create dialog.
- A provisioned worktree is collected when its last chat is archived or deleted (see below).
- **Remove:** per-row trash on **non-main** linked worktrees → in-app confirm → host `git_worktree_remove` (force retry if dirty). Never removes main. Removing the active cwd switches to main. Use **GC** for stale admin records of folders already gone.
- **Session badge:** worktree-bound chats show a single compact **worktree icon** (`IconWorktree`, Tabler `IconGitFork`) in the sidebar — one icon for every attached worktree, with no CLI vs App or shared vs agent-home distinction. Hover/focus text is localized `Worktree` + branch + path (`session.worktreeBadgeAria`).
  Meta is written when the host provisions the session worktree (`worktreePath` / `worktreeBranch` / `isWorktreeSession` on `SessionMeta`). Fallback: if the session’s project path matches a **non-main** entry from `git worktree list`, show the icon without meta.
- **Session menu (worktree-bound sessions only):** Reveal worktree · Copy path · Remove worktree (same in-app confirm / force path as the branch menu). Apply/merge onto main is out of scope.

### Background-managed worktrees

Worktrees are managed in the background. The user works in one **workspace** (the project); the workspace aggregates its sessions and its worktrees.

- A worktree path is **never** added as a project: no `project_add` for a worktree, so nothing new appears in the left sidebar. Sessions bound to a worktree stay under their workspace's `projectId` and show a uniform worktree icon (fork glyph; regardless of CLI vs App worktree origin or shared vs agent-home mode).
- Picking a worktree row in the branch menu (or a CLI worktree row, or a branch checked out elsewhere) binds the **open session** through `session_set_worktree`, or the **unsent draft** through the draft binding; picking the workspace root again clears the binding.
- Fork-with-restore and resume-with-restore create their worktree with `worktree_create_named` and bind it to the session; the session keeps its original project.
- The workspace's worktrees stay visible in the branch chip (git worktrees + CLI worktrees), and Settings → Runtime → CLI → App worktree registry.
- **Chat working directory in the UI:** composer branch chip, side terminal, files/review root and git dirty status follow the open chat's effective cwd — **session worktree → draft worktree → bound project → default workspace** (`resolveEffectiveChatPath`). The chip's current row, branch list and in-place branch switch, plus Ship push / PR, run in that cwd, so a worktree-bound chat updates as soon as the worktree binding is written and new terminals start inside the worktree. The sidebar workspace project does not change.

### Worktree provisioning on the first message (opt-in)

A chat gets its own worktree only when the user turned the **Worktree** option on for that workspace. The choice is remembered per project (`grok.newSessionWorktree` in localStorage, default **off**) and only shows on a not-yet-sent draft of a git project. The user never picks a name or a location; the timing matches session naming — both happen when the session is created and sends its first message.

1. `useComposerSend` passes the first message text and the option to `ensureConnected({ sessionId, firstMessage, createWorktree, draftWorktree })`.
2. With `createWorktree` on (and no draft worktree already bound), the frontend calls `worktree_provision_for_session(session_id, first_message, create_worktree)`. The host decides whether this is the first prompt (persisted prompt count of the session), so optimistic in-memory messages never matter. With the option off the frontend does not call it at all; a false flag creates nothing either — the host only reports a binding the session already has (directory still present) and returns `mode: "none"` when there is none.
3. Host names the **branch** after the **task** in the first message, following the git branch naming spec `<type>/<clean-slug>` (conventional type prefix `feat` / `fix` / `refactor` / `chore`):
   - A headless Grok Build naming call (`session_title::name_work_for_provision`) asks for JSON `{"title", "branch"}` (via `--json-schema`, parsed from the `structuredOutput` / `result` envelope or bare JSON) where `branch` is `<feat|fix|refactor|chore>/<slug>` (`fix` for bug fixes, `refactor` for refactoring/rename/cleanup, `chore` for docs/tests/ci/build/deps, `feat` for features; 2–5 meaningful English words, lowercase `a-z0-9-`, single hyphens, no articles or trailing stop words like `the/of/to/and/in/for/on/with/when`, `<slug>` ≤ 48 chars). The prompt requires naming the **core task outcome/component** (e.g. `fix/terminal-cmd-w-close` or `refactor/session-worktree-naming-spec`), never slicing opening filler words like `feat/opening-terminal-panel-cmd-w` or `feat/currently-grok-app`. The headless model and `GROK_HOME` follow the chat's effective route (`resolve_naming_route`, see `providers.md` — custom generic routes pass their per-model section id; official routes pass official catalog candidates only) and retry with at most one more model candidate from the same route (never an unqualified `--model`-less request). Every headless naming run (both worktree/branch naming and session title refine in `session_title.rs`) spawns `grok -p` in its own temporary `current_dir` with an explicit `--session-id` and `--no-memory`, enforces a **30s per-attempt hard timeout** (at most 2 attempts per route, so ≤ 60s total) that kills and reaps the child, and **deletes that headless CLI session after it finishes** (session directory, `prompt_history.jsonl` line, `session_search.sqlite` row) plus its sealed `agent-proc` home. Only that throwaway session is removed — never the user's chat or project directory.
   - LLM output is normalized by `branch_name_from_text` / `session_branch_seed`: an explicit `feat/` `fix/` `refactor/` `chore/` `docs/` `test/` `ci/` `build/` (or `<type>:`) prefix is preserved (`docs`/`test`/`ci`/`build` map to `chore`), messy characters/dots/underscores become kebab-case, slug length is capped at 48 chars (2–5 words) at word boundaries, and a bare slug hint gets its type from the title/prompt. When the LLM gives no branch, `branch_name_from_text` runs on the title then on `first_message`. Exact `branch_type_for` keyword mapping (first 12 words, English words matched by token / prefix, CJK keywords matched as substrings):
     1. `fix` — `fix`, `bug`, `bugfix`, `broken`, `error`, `crash` (prefix), `fail`/`fails`/`failed`/`failure`, `hotfix`, `patch`, `defect`, `issue`, `repair(s/ed)`; CJK substrings `修复` / `报错` / `崩溃` / `错误`.
     2. `refactor` — `refactor*` (`refactor`/`refactoring`/`refactored`), `rename(s/d)`, `restructure(d)`, `cleanup`, `rewrite(s)`, `simplify`; CJK substrings `重构` / `重命名`. (Bare `clean` is not a `refactor` signal. Explicit `feat`/`fix`/`refactor`/`chore` or `docs`/`test`/`ci`/`build` prefixes in the form `<type>/` or `<type>:` override keyword priority — `docs`/`test`/`ci`/`build` map to `chore`, so `docs: rewrite guide` → `chore/rewrite-guide`.)
     3. `chore` — `chore`, `docs`/`doc`/`documentation`, `test`/`tests`/`testing`, `ci`, `build`, `deps`/`dependency`/`dependencies`, `update(s)`, `bump`, `version`, `readme`, `typo`, `lint`, `style`, `format`/`formatting`.
     4. Otherwise `feat` (covers add / implement / support / new).
     Leading `<type>-` is stripped from the derived slug so `Fix login` becomes `fix/login`, and leading `<type> ` filler verbs are handled by `strip_filler_lead_ins`. Prompts that yield no ASCII kebab slug (e.g. CJK-only prompts) fall back to a deterministic `<type>/task-<8 hex of SHA-256(prompt)>` — pure ASCII and portable.
   - Strict git branch spec (`is_valid_session_branch` / `is_git_ref_branch` / `check_git_ref_format_branch`): a pure-Rust mirror of `git check-ref-format --branch` cross-checked in unit tests against the real `git check-ref-format --branch` CLI, plus a **≤ 120 UTF-8 byte** cap. Rejects: leading `-`, leading/trailing `/`, `//`, `..`, `@{`, trailing `.`, components starting with `.` or ending with `.lock` (case-sensitive, e.g. `foo.lock/bar` rejected), ASCII control chars / DEL / Unicode whitespace / control chars, `~` `^` `:` `?` `*` `[` `\`, `HEAD` and bare `@`. Non-ASCII UTF-8 letters (e.g. `修复/登录`) are allowed by git ref spec itself. Explicit user-supplied `worktreeName` values are **not** forced to carry a `<type>/` prefix: any valid git branch name such as `my-branch` or `BoringLink/123-slug` is accepted verbatim. Auto-generated session branches always carry a `<type>/` prefix with a clean lowercase ASCII kebab slug.
   - **Worktree directory name vs branch name**: the worktree directory name is the flat mapping `flat_worktree_name(branch)` (`feat/login` → `feat-login`; if that flat form contains characters outside the directory whitelist (e.g. `]` or `{` from an explicit git branch name) or exceeds 64 bytes, those characters become `-` and the name is truncated with an 8-hex SHA-256 suffix of the branch so `valid_provision_name` always passes), while the checked-out git branch is the full branch name (`feat/login` or `BoringLink/123-slug`). Keeping `/` out of the directory name avoids `grok worktree create` stripping slashes from its folder label and keeps sibling paths a single clean segment. `CreatedWorktree.name` / `BaseWorktree.name` / `AppWorktreeRow.name` record this directory name; `branch` (and `AppWorktreeRow.branch`) records the git branch, and collection deletes branches via `row.branch` (never assumes `name == branch`).
   - Offline slug rules (`clean_ascii_slug`): strip leading list markers (`- `, `* `, `1. `, `- [ ] `, headings `#`), leading `T-n` / `#n` references, polite lead-ins (`please`, `can you`, …) and `Refactor the` / `Fix the` verb+article pairs, drop stop words, keep lowercase ASCII `[a-z0-9-]` (non-ASCII characters separate ASCII words and never become branch characters), keep ≤ 5 words and cut **only at word boundaries** within budget — oversized ASCII words are skipped rather than sliced mid-word, never trailing on a stop word (e.g. `- Refactor the naming of worktree and branch when create a session…` → `refactor/naming-worktree-branch-create-session`).
4. Host creates the worktree **with that branch already checked out** (no detached window, no later rename), records it in the App registry, binds it to the session (`worktree_path` / `worktree_branch` / `is_worktree_session`), and when the session still has a placeholder title applies the generated title (LLM `title`, else `heuristic_title` stripped of list markers and cut at word boundaries). It persists the title, syncs Host live meta via `SessionManager::apply_title`, emits `session://title` and `worktree://provisioned`; `useSessionConnect` applies `provision.title` after `sessionConnect` returns when the snapshot still carries a placeholder title. Branches are named at creation time and are **never renamed later** when `session_title::refine_title_in_background` refines the title or after commits exist.
5. `session_connect` runs with the worktree path as `projectPath`; the host resolves cwd as **session worktree → explicit path → project path**, so a later reconnect also lands inside the worktree.
6. Non-git projects, the general workspace, SSH projects and sessions that already have prompts are untouched (`mode: "none"`).
7. When provisioning fails, the session row and its messages are kept and the error is shown; retrying the send reuses the same session (`pendingSessionId`) and re-runs provisioning before connecting.
8. A draft bound to an existing workspace worktree skips provisioning: the new session only gets that binding. The draft binding is cleared only after the host accepts the prompt, so a send that fails and is re-queued retries in the same worktree instead of provisioning a second one.

**Placement by session data mode** (host-resolved):

| `session_data_mode` | How it is created | Why |
|---------------------|-------------------|-----|
| `shared` (default) | `grok worktree create <flat-name> [--ref <ref>]` run in the project folder, then `git switch -c <branch>` (`feat/login` → dir `feat-login`) | Same as `grok -w`: the CLI owns placement and registers the worktree in its index, so `grok worktree list / show / rm / gc` manage it. |
| `independent` (agent-home) | `git worktree add -b <branch> <sibling path using <flat-name>>` | Agent-home mode keeps everything out of the shared CLI home; the tree sits beside the main checkout. |

Shared-mode details:

- Path shape is the CLI's own: `{GROK_HOME}/worktrees/<repo-slug>/<name>` (Grok Build 1.0.112: slug is the parent folder + repo name). The App never computes it — it reads the path the CLI prints.
- The CLI returns a detached-HEAD copy, so the host checks out `git switch -c <branch>` (e.g. `feat/login`) inside it right away, where `grok worktree create` was given the flat directory name (`feat-login`).
- Name collisions are retried inside the creation loop in **both** shared and independent mode with the same suffix on both the flat directory name and the branch: `<seed>`, `<seed>-2` … `<seed>-8` (shared) / `-5` (independent), e.g. directory `feat-login-2` with branch `feat/login-2`. On provisioning failure for a newly created session, the frontend keeps the session row and shows the error so a retry reuses it (`useSessionConnect`).
- Shared mode needs the CLI binary: without it provisioning reports the missing CLI and creates nothing (no silent fallback to a layout the CLI cannot manage).

Independent-mode path:

```text
<main_parent>/<main_basename>-<name>
```

Example: main `/Users/me/repo` + branch `feat/login` (flat directory name `feat-login`) → `/Users/me/repo-feat-login`.

Directory name rules: `/` from the branch is mapped to `-` (`flat_worktree_name`), max 64 bytes (longer flat names are truncated with an 8-hex hash suffix), single path segment, `sanitize_worktree_name` + git ref safe. Branch name rules are the strict git ref spec (≤ 120 bytes, `git check-ref-format --branch` mirror + CLI check) above. On a collision the host retries with `-2`…`-5` (independent) or `-2`…`-8` (shared), suffixing the branch leaf and re-deriving the flat directory name from the new branch (or `-2` appended to the flat directory name when no hash fallback is needed), always keeping branch ≤ 120 bytes and directory ≤ 64 bytes.

### Named creation for fork / resume flows

`worktree_create_named(project_path, name, start_point)` creates a worktree with a caller-chosen **branch** name (any branch passing the strict git ref spec above, e.g. `feat/foo` or `my-branch`; flat `<branch with / → ->` directory name) through the same creation core (mode-aware placement, branch checked out, App registry row) **without** binding a session. The fork-with-restore and resume-with-restore flows pass `chore/fork-…` / `chore/resume-…` (`buildForkWorktreeName` / `buildResumeWorktreeName`) and then bind the existing session themselves (`session_set_worktree`); the session stays in its workspace. Regular chats never call it.

### App worktree 登记库（`{app_data}/worktrees.json`）

App 创建的每一个 worktree 都会登记一行（`path` / `mainPath` / `name` / `branch` / `mode` / `createdAt`），shared 与 agent-home 两种模式都记。CLI 的 `worktrees.db` 只覆盖 shared 模式，agent-home 模式建在主检出旁边的 worktree 只有这张表有记录。

- 所有权依据：collect 只回收登记在册（或 CLI 登记在册）的 worktree，见下节。
- Settings → **Runtime → CLI → App worktree registry**：`app_worktrees_list` 列出记录 + 磁盘现状（`ok` / `missing` / `unregistered`）；`app_worktrees_rebuild` 只清理失效记录，**不删除磁盘上的任何目录**（in-app 确认，`GlassModal`）。

### Collect on archive / delete

Archiving or deleting a worktree-bound chat collects its worktree when no other **live** (non-archived) chat still claims that path:

1. Host plans candidates from the session index (`plan_worktree_collects`, pure + unit-tested): only rows with `worktree_path` / `is_worktree_session` contribute a path, and a path still claimed by another non-archived session is skipped.
2. Live agents of the affected sessions are dropped first, so nothing keeps writing into the checkout. Session-owned side terminals are killed and awaited before removal too: a shell still inside the worktree would otherwise make `grok worktree rm` report `in use` (frontend tab cleanup happens only after the host command returns, so the host must stop the processes first).
3. **所有权优先**：只有 App 登记库或 Grok Build CLI 登记库里有记录的 worktree 才会被回收。用户手工建的 worktree 即使被某个会话绑定也保持不动（`reason: unmanaged`）。
4. Host removes the tree **safely**, never forced, never the main checkout: a worktree tracked by Grok Build CLI goes through `grok worktree rm <id>` (so the CLI index does not keep a stale row), an App-registered one through `git worktree remove <path>` from the main worktree (argv, no shell). When the CLI refuses only because of ignored generated content (`ignored-content`, e.g. `src-tauri/gen` / build output) and the tree is clean in git's eyes (no tracked / untracked changes, not locked), collection falls back to non-forced `git worktree remove` and then drops the stale CLI registry row with a second `grok worktree rm <id>` (now that the directory is gone). A dirty / locked / in-use tree stays on disk with its meta and its registry row intact.
5. On success the worktree meta is cleared from every session that pointed at the path, and the App registry row is dropped. The branch the App created for that worktree is deleted with `git branch -d`; if git refuses because the branch is not an ancestor (squash merge), it is deleted with `git branch -D` only when the branch tree is identical to the main HEAD (no remaining content difference). A branch with unmerged unique content stays.
6. **Loading & outcome feedback** (never silent while work is running):
   - The host broadcasts `WorktreeCollectEvent` on `worktree://collected` with `phase: "started" | "finished"`, `collectId` (batch id) and `total` (candidate count on `started`). `phase` defaults to `"finished"` when deserializing legacy payloads, so older listeners keep working.
   - `started` is emitted **before** slow teardown (agent drop in `session_delete`'s `delete_session_record`, session side-terminal kill, CLI / git remove) via `WorktreeCollectBatch` — an RAII guard whose `Drop` emits `finished` with `reason: "cancelled"` for any still-pending candidate if archive/delete itself fails or unwinds early, so a pass never gets stuck loading and pre-removal failures never raise a removal alert.
   - Only plausible collection candidates get `started` (non-empty, non-option-like existing directories). Inside the blocking worker, **live session claims are re-checked against a fresh session index immediately before `collect_worktree_blocking`** (`is_candidate_still_claimed_live`): if a new live session bound to the path during teardown, collection is skipped with a silent `finished` (`reason: "shared"`). `unmanaged` / `main` / `not-a-worktree` / `none` / `shared` / `cancelled` outcomes never trigger a toast or an error alert.
   - Every window mounts an always-on pill (`WorktreeCollectIndicator` in `WorkbenchChromeOverlays`, portaled to `document.body` with solid `--menu-context-bg` surface) driven by the shared store `src/lib/worktreeCollectStatus.ts` (`useWorktreeCollectStatus`). This pill is the **single notification surface** for collection progress and outcomes (no duplicate toasts from `useGitWorktreeChrome`, which only resyncs sessions and worktree lists on `finished`). While collecting it shows `Spinner` + localized "Collecting worktree…" (or "Collecting worktrees (done/total)…" for multi-worktree batches) with `role="status"` / `aria-live="polite"` / `aria-busy="true"`. The composer worktree chip and worktree menu rows also show a lightweight `WorktreeCollectChipSpinner` (`aria-busy`) and disable switch / remove / Ship for paths currently being collected (`useGitWorktreeChrome` verbs guard too).
   - A window that mounts or reloads mid-collection calls `worktree_collect_active_list` to reconcile in-flight items (including batch `total`) from the host's active registry. A frontend safety timeout (30 s) clears stuck items and surfaces a localized timeout notice.
   - On completion: once every candidate of a batch settles, success shows a brief "Worktree collected" pill (or "{count} worktrees collected") that auto-dismisses in ~2.5 s. Refusals (`reason: "remove-failed"`, dirty / locked / in use) and timeouts show a dismissible warning status pill with localized copy and redacted detail (target parent directories stripped, Windows / CJK / space-containing absolute paths reduced to basenames; machine tokens such as `cancelled` are never interpolated). Mixed batches summarize honestly — a later success never overwrites an earlier failure in the same batch. The safety rules above are unchanged — never forced, never main, branch deleted only when merged or tree-identical.

Entry points: `session_set_archived(true)`, `project_archive_sessions`, `session_delete` (single, bulk and age-based archive / delete all funnel through these). Archived sessions do not keep a worktree alive; a restored archived chat whose worktree was collected no longer shows the worktree icon.

### Remove live worktree

Per-row trash icon on linked (non-main) entries in the branch menu:

1. In-app confirm shows path + branch; warns if removing the active cwd.
2. Host refuses main, then removes through `grok worktree rm [--force] <id>` when the CLI index tracks the path, else `git worktree remove [--force] <path>` — argv only, no shell.
3. On dirty/locked failure, second confirm offers force.
4. Refresh list; if the removed path was the active project, switch to main worktree.

### GC / prune

Menu action **Clean stale worktrees…** → GlassModal dry-run preview (`git worktree prune -v --dry-run`), then apply. Optional force → `--expire now`. Does **not** delete live worktrees. Host: `git_worktree_gc`.

### Compare with main

From a **linked** (non-main) worktree, the branch menu offers **Compare with main…**:

1. GlassModal loads `git diff --name-status <main>...<other>` (host `git_worktree_compare`, cwd = main root). Soft-fail when same path, missing dirs, not git, or different repos.
2. Summary chips (added / modified / deleted / renamed) + scrollable file list with A/M/D/R badges. Display cap 500 with honest overflow count.
3. Per-row **Copy path** and **Reveal** (path under the other worktree). **Close** only — no merge / selective apply (out of scope).
4. Pure helpers: `src/lib/worktreeCompare.ts` (`planWorktreeCompare`, `parseNameStatus`, `summarizeCompareEntries`, `capCompareEntries`).

### Ship / Open PR

From a worktree-bound session or the branch menu / Changes → Workspace:

1. **Ship…** opens a GlassModal (title, body, draft checkbox, “open PR after push”). Never `window.confirm` / `prompt` / `alert`.
2. Host runs `git push -u origin HEAD` (`git_push_branch`) with argv only, `GIT_SSH_COMMAND=/usr/bin/ssh` when present, soft-fail when git / origin / non-repo missing.
3. Optional `gh pr create` (`gh_pr_create`) with `--repo` / `--base` / `--head` inferred from remotes (fork: `upstream` as PR target, `origin` owner as `--head owner:branch`). Soft-fail when `gh` missing. **Never** reports success without a PR URL.
4. On success with a PR URL: success panel shows the URL + **Open in browser** + **Open in PR hub** (deep link `#/settings/runtime/tools?pr=N` → Runtime → Tools hub card, optional row highlight). Soft-fail toast if project/hub unavailable.
5. Pure helpers + tests: `src/lib/wtShipFlow.ts` (push/PR argv) · `src/lib/prHubDeepLink.ts` (hash parse/build). Output is redacted before UI/toasts.

### CLI worktrees list (`grok worktree list`)

The branch menu also shows a **CLI worktrees** section fed by the Grok Build index (not only `git worktree list`):

```bash
grok worktree list --json   # preferred
grok worktree list          # text fallback when --json unsupported
```

- Host: `cli_worktrees_list` (`src-tauri/src/cli_worktrees.rs`) — soft-fail when CLI missing; optional `--all` / `--repo`.
- Pure parsers: JSON + text table → `{ id, name, path, branch?, status?, kind?, pathOk, … }` (+ Rust/TS unit tests).
- UI: section under create/GC actions — **Refresh**, per-row **Reveal**, click row to **open as session cwd** only when `pathOk` (folder exists). Does not replace App create/remove/GC for git-linked trees.
- Rows are filtered to the active project when `source_repo` / `repo_name` / path slug match; otherwise the full (capped) list is shown.

### CLI worktree DB (`grok worktree db`, 0.2.117+)

Settings → **Runtime → CLI → CLI worktree DB** surfaces the Grok Build worktree index file:

```bash
grok worktree db path      # print DB path (often ~/.grok/worktrees.db)
grok worktree db stats     # total / alive / dead / size (text; JSON parse ready)
grok worktree db rebuild   # filesystem scan → rebuild index
```

- Host: `cli_worktree_db_path` · `cli_worktree_db_stats` · `cli_worktree_db_rebuild` in `cli_worktrees.rs` — timeout, soft-fail when CLI missing or pre-0.2.117 (unrecognized `db` subcommand).
- Pure parsers: stats text + optional JSON; rebuild report (`Discovered` / `Registered` / `Already tracked`); Rust + TS unit tests.
- UI: path (copy / reveal), stats summary, **Rebuild** with in-app confirm (`GlassModal` — never `window.confirm`). Rebuild does not delete worktree folders.

## Non-goals (MVP)

- Fetch remotes from the branch menu / create a new local branch from an arbitrary ref (remote-only rows still check out tracking branches)
- Discard uncommitted changes to force a switch (`git switch --discard-changes`)
- Apply / merge worktree branch back onto main from the session menu (open folder + remove only)
- CLI `worktree gc` / `show` / `salvage` from the App (list + create + remove + DB path/stats/rebuild are covered)

## Implementation

- Host: `git_worktrees_list` (includes `cliGrokHome`), `git_branches_list`, `git_switch_branch` (in-place `git switch`, `--track` for remote-only; checkout fallback on old git), `git_worktree_remove`, `git_worktree_gc`, `git_push_branch`, `gh_pr_create`, `session_set_worktree` (`src-tauri/src/commands.rs`) — argv only, no shell
- Host: provisioning + named creation — `src-tauri/src/commands/worktree_provision.rs` (`worktree_provision_for_session(session_id, first_message, create_worktree)`, `worktree_create_named`, `create_worktree`, event `worktree://provisioned`)
- Host: session cwd resolution — `src-tauri/src/session_manager/connect.rs` (`resolve_session_cwd`: session worktree → explicit path → project path)
- Host: `cli_worktrees_list` (`src-tauri/src/cli_worktrees.rs`) — `grok worktree list [--json]` soft-fail envelope
- Host: `cli_worktree_create_blocking` · `cli_registry_id_for_path_blocking` · `cli_worktree_rm_blocking` (`src-tauri/src/cli_worktrees.rs`) — shared-mode create / remove through the CLI registry
- Host: worktree collection on archive / delete — `src-tauri/src/commands/worktree_collect.rs` (`collect_session_worktrees`, `plan_worktree_collects`, event `worktree://collected`)
- Host: App 登记库 — `src-tauri/src/commands/worktree_app_db.rs` (`app_worktrees_list`, `app_worktrees_rebuild`, `record_app_worktree`, `app_worktree_row_for_path`)
- Store: optional `SessionMeta.worktree_path` / `worktree_branch` / `is_worktree_session` (serde defaults; skip empty)
- Pure path / name helpers: `sanitize_worktree_name`, `build_worktree_sibling_path` (+ unit tests)
- Frontend pure helpers: `src/lib/gitWorktree.ts` — list/parse + path builders + `resolveEffectiveChatPath` + `resolveSessionWorktreeBadge` / tooltip (+ unit tests)
- Frontend pure helpers: `src/lib/gitBranches.ts` — `for-each-ref` parse, sanitize, remote merge, switch-error classify (+ unit tests)
- Frontend pure helpers: `src/lib/cliWorktrees.ts` — CLI JSON/text parse, project filter, open-as-cwd gate (+ unit tests)
- Frontend pure helpers: `src/lib/wtShipFlow.ts` — push/PR argv builders, remote/fork head resolve, outcome combine (no fake success) (+ unit tests)
- Frontend pure helpers: `src/lib/prHubDeepLink.ts` — ship → PR hub hash `#/settings/runtime/tools?pr=N` parse/build + PR number from URL (+ unit tests)
- UI:
  - Project: `ComposerProjectMenu` (folder only)
  - Branch / worktree: `ComposerWorktreeMenu` (context bar chip: `IconGitBranch` on the main checkout, `IconWorktree` fork icon when attached to a linked worktree; in-place branch list + search; per-row remove; **Ship…**; **CLI worktrees** section)
  - New-session worktree option: `ComposerWorktreeOptionChip` (draft only, git project only, `IconWorktree` fork icon) + `useNewSessionWorktree` (`src/lib/newSessionWorktree.ts` for the per-workspace choice and the draft binding)
  - Sidebar worktree icon + session context menu manage actions (**Ship…**)
  - Changes → Workspace: **Ship…** when git branch known
  - Remove confirm + GC + Ship dialogs (no create dialog — provisioning is automatic)
