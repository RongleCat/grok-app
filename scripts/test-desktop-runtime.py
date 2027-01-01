"""Exercise a built Grok App against a real CLI and a synthetic loopback model.

Close other copies of the desktop app first. The Windows sampler only sees the
test instance's own WebView2 tree. Never reuse existing homes, tokens or logs.
Default: Chat Completions soak with WebView2 sampling on Windows.
--project-writes: a two-turn Responses project reusing tool IDs, then a separate
project awaiting approval for its first edit (#1401).

macOS, after building with desktop-viewport-test:
python3 scripts/test-desktop-runtime.py --app src-tauri/target/debug/grok-app \
    --cli "$(command -v grok)" --turns 30 --switch-history --inspect-transcript
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import csv
import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid

HERE = Path(__file__).resolve().parent
HARNESS = runpy.run_path(str(HERE / "test-provider-acp.py"))
SECOND_FILE = "复用 编号.txt"
# Keep in sync with AgentErrorCode::as_str. A capitalized word in an HTTP
# message is not a safe error code: messages can contain provider stderr.
AGENT_CODES = frozenset({
    "CLI_NOT_FOUND", "AUTH_FAILED", "NETWORK_PROVIDER", "REQUEST_DECLINED",
    "AGENT_CRASHED", "QUOTA_EXCEEDED", "CONNECT_FAILED", "PROCESS_LIMIT",
    "CLI_TOO_OLD", "SANDBOX_BLOCKED",
})


def agent_code(value):
    return value if isinstance(value, str) and value in AGENT_CODES else "unknown"


def dispatch_failure_kind(message):
    """Allow only known host categories. Never log the path or error text."""
    if not isinstance(message, str):
        return "unknown"
    if message.startswith("JOURNAL_WRITE_FAILED: "):
        detail = message.removeprefix("JOURNAL_WRITE_FAILED: ")
        for stage in ("read store", "create temp", "write temp", "rename into place", "LOCK_BUSY"):
            if detail.startswith(stage + ": "):
                return "journal_" + stage.lower().replace(" ", "_")
        return "journal_write_failed"
    if message.startswith("connect failed: "):
        return "connect_failed"
    return agent_code(message)


def focus_test_turn(platform, inspect_view, stream, turns):
    if platform == "nt" and inspect_view and stream and turns >= 10:
        # The fifth-turn fixtures stream Markdown. Keep subsequent turns to
        # verify continued operation after restoring the window.
        return (turns // 10) * 5
    return None


class RuntimeModel:
    def __init__(self, project, relative=False, stream=False, focus_turn=None, large_output=False):
        self.stream = stream
        self.large_output = large_output
        self.focus_turn = focus_turn
        if relative:
            project = Path(".")
        self.read_original = False
        target = str(project / "__init__.py")
        new_file = str(project / "新建 文件.md")
        self.actions = [
            ("Read", {"path": str(project / "MEMORY.md")}),
            ("Read", {"path": target}),
            ("Write", {"path": target, "contents": "AFTER"}),
            ("Read", {"path": target}),
            ("Write", {"path": new_file, "contents": "CREATED"}),
            ("Read", {"path": new_file}),
        ]
        self.step = 0
        self.reuse_calls = relative
        self.call_offset = 0
        self.turns = []
        self.readbacks = []

    def writes_match(self, project):
        expected_files = [("__init__.py", "AFTER"), ("新建 文件.md", "CREATED")]
        if self.reuse_calls and self.turns == [1, 2]:
            expected_files.append((SECOND_FILE, "SECOND"))
        elif (project / SECOND_FILE).exists():
            return False
        return self.read_original and self.readbacks == [True] * len(expected_files) and all(
            (project / filename).read_text(encoding="utf-8").strip() == expected
            for filename, expected in expected_files
        )

    def respond(self, request):
        last = request["messages"][-1]
        if last.get("role") == "user":
            matches = re.findall(r"Desktop-loop-(\d+)", str(last["content"]))
            if not matches:
                return [], "Local test"
            self.turns.append(int(matches[-1]))
            if self.reuse_calls and self.turns == [1, 2]:
                # A relay can restart its numbering on each prompt. Reuse the
                # original Write and Read IDs for a different relative path.
                self.step = 0
                self.call_offset = 2
                self.actions = [
                    ("Write", {"path": SECOND_FILE, "contents": "SECOND"}),
                    ("Read", {"path": SECOND_FILE}),
                ]
        if self.turns == [1] and self.step == 2:
            self.read_original = last["role"] == "tool" and "BEFORE" in str(last["content"])
        # Check each read after a write independently of the files on disk.
        if last["role"] == "tool" and self.step >= 2:
            (prev, args), (current, _) = self.actions[self.step - 2:self.step]
            if prev == "Write" and current == "Read":
                self.readbacks.append(args["contents"] in str(last["content"]))
        if self.step < len(self.actions):
            action = self.actions[self.step]
            self.step += 1
            return [(f"call_{self.call_offset + self.step}", *action)], None
        if self.large_output:
            return [], self.build_log(self.turns[-1])
        if self.stream and self.turns[-1] % 5 == 0:
            return [], self.rich_reply(self.turns[-1])
        return [], f"Round {self.turns[-1]} ready\n\n- **Desktop**\n- `local`\n"


    @staticmethod
    def rich_reply(turn):
        table = "".join(f"| 模块 {i} | 已完成 | {turn * i} |\n" for i in range(1, 13))
        return (f"Round {turn} ready\n\n**检查结果**\n\n"
                f"| 模块 | 状态 | 记录 |\n| --- | --- | ---: |\n{table}\n"
                f"```ts\nexport const turn = {turn};\n```\n\nEnd {turn}")

    @staticmethod
    def build_log(turn):
        # The API previews the first 2000 characters. Keep the viewport's
        # marker at the very end so a partially streamed row cannot pass.
        lines = "".join(
            f"12:{i // 60:02}:{i % 60:02}.{(i * 17) % 1000:03} INFO build[{turn:03}] worker={i % 8} "
            f"target=packages/module-{i % 32:02}/src/component-{i:04}.tsx "
            f"status=passed cache={'hit' if i % 3 else 'miss'} duration_ms={i % 800:03} "
            f"chunks={1 + i % 12:02} output_bytes={turn * 500 + i:06}\n"
            for i in range(640))
        return f"Round {turn} build log\n\n### 检查结果\n\n```text\n{lines}```\n\nRound {turn} ready"

    def stream_chunks(self, text):
        if self.large_output and text.startswith("Round "):
            for start in range(0, len(text), 1024):
                yield text[start:start + 1024], .015
            return
        if not self.stream or not text.startswith("Round ") or "**检查结果**" not in text:
            yield text, 0
            return
        # The relay applies this delay after each actual SSE flush. Only one
        # reply must span WebView2's ten-second background grace period.
        delay = 2.5 if self.focus_turn and text.startswith(f"Round {self.focus_turn} ready") else .035
        for i in range(16):
            yield text[i * len(text) // 16:(i + 1) * len(text) // 16], delay

    def check_replies(self, rows):
        replies = [row["content"].strip() for row in rows if row.get("role") == "assistant"
                   and row["content"].strip().startswith("Round ")]
        if len(replies) != len(self.turns):
            raise RuntimeError("Missing or duplicated assistant replies in journal")
        for turn, text in zip(self.turns, replies):
            if self.large_output:
                if text != self.build_log(turn):
                    raise RuntimeError(f"Incomplete or misplaced build log on turn {turn}")
                continue
            if (not text.startswith(f"Round {turn} ready")
                    or (turn % 5 == 0 and text != self.rich_reply(turn))):
                raise RuntimeError(f"Incomplete or misplaced streamed reply on turn {turn}")


def responses_stream(request, model):
    """Encode the same deterministic desktop tool calls as Responses SSE."""
    actions, text = [], "Local test"
    tools = {t.get("name") for t in request.get("tools", [])}
    if {"Read", "Write"} <= tools:
        if not request.get("stream") or request.get("model") != "grok-4.7":
            raise RuntimeError("Expected streaming Grok Responses request")
        last = request["input"][-1]
        result = last.get("type") == "function_call_output"
        message = {"role": "tool" if result else "user",
                   "content": last["output"] if result else last.get("content", "")}
        actions, text = model.respond({"messages": [message]})

    response = dict(id="resp_" + uuid.uuid4().hex, object="response", created_at=int(time.time()),
                    status="in_progress", output=[], model=request["model"])
    chunks = []

    def event(name, **fields):
        data = dict(type=name, sequence_number=len(chunks), **fields)
        chunks.append(f"event: {name}\ndata: {json.dumps(data)}\n\n")

    event("response.created", response=response)
    event("response.in_progress", response=response)
    item_id = "item_" + uuid.uuid4().hex
    if actions:
        (call_id, name, arguments), = actions
        item = dict(id=item_id, type="function_call", name=name, call_id=call_id,
                    status="in_progress", arguments="")
        event("response.output_item.added", output_index=0, item=item)
        item["arguments"] = json.dumps(arguments)
        event("response.function_call_arguments.delta", item_id=item_id, output_index=0, delta=item["arguments"])
        event("response.function_call_arguments.done", item_id=item_id, output_index=0, arguments=item["arguments"])
    else:
        item = dict(id=item_id, type="message", role="assistant", status="in_progress", content=[])
        part = dict(type="output_text", text="", annotations=[])
        event("response.output_item.added", output_index=0, item=item)
        position = dict(item_id=item_id, output_index=0, content_index=0)
        event("response.content_part.added", part=part, **position)
        event("response.output_text.delta", delta=text, **position)
        event("response.output_text.done", text=text, **position)
        part["text"] = text
        event("response.content_part.done", part=part, **position)
        item["content"] = [part]
    item["status"] = "completed"
    event("response.output_item.done", output_index=0, item=item)
    response.update(status="completed", output=[item], usage=dict(input_tokens=5, output_tokens=4, total_tokens=9))
    event("response.completed", response=response)
    return "".join(chunks).encode()


def responses_relay(model):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if self.path.split("?")[0] != "/v1/responses":
                self.send_error(404)
                return
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            body = responses_stream(request, model)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    return ThreadingHTTPServer(("127.0.0.1", 0), Handler)


def prepare(root, app, cli, sid, port, project=None, policy="accept_edits"):
    model_id = "grok-4.7" if project else "local-test"
    backend = "responses" if project else "chat_completions"
    now = datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")
    project_id = None
    if project:
        project_id = str(uuid.uuid4())
        record = dict(id=project_id, name=project.name, path=str(project), trusted=True,
                      pathOk=True, lastOpenedAt=now)
        (app / "projects.json").write_text(json.dumps([record]), encoding="utf-8")
    session = dict(id=sid, projectId=project_id, title="长会话验收", agentSessionId=None,
                   createdAt=now, updatedAt=now, modelId=model_id, archived=False,
                   pinned=False, effort="high", scheduled=False, worktreeBranch=None,
                   providerId="localtest")
    settings = dict(theme="dark", locale="zh", sessionDataMode="shared" if project else "independent",
                    manualCliPath=str(cli), cliBackend="native", permissionPolicy=policy,
                    modelId=model_id, effort="high", mode="agent", onboardingDone=True,
                    setupSkipped=True, setupWizardCompleted=True, authSetupDeferred=True,
                    storeApiKeysInKeychain=False, sandboxProfile="workspace", officialAuxInject=False,
                    notifyOnTurnDone=False, notifyOnPermission=False, reopenLastSession=True,
                    lastSessionId=sid, startupNewChatDefaultMigrated=True, officialModelDefaultMigrated=True,
                    officialModel47Migrated=True, officialEffortXhighMigrated=True,
                    autoWakeEnabled=False, closeToTray=False)
    (app / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    (app / "sessions_index.json").write_text(json.dumps([session]), encoding="utf-8")
    folder = app / "sessions" / sid
    folder.mkdir(parents=True)
    (folder / "messages.json").write_text("[]", encoding="utf-8")
    home = app / "agent-home"
    home.mkdir()
    (home / "config.toml").write_text(f"""[models]
default = "localtest"
[model.localtest]
model = "{model_id}"
base_url = "http://127.0.0.1:{port}/v1"
name = "本机测试"
api_backend = "{backend}"
api_key = "local-placeholder"
[compat.claude]
hooks = false
[compat.cursor]
hooks = false
""", encoding="utf-8")
    env = HARNESS["isolated_env"](root, root / ".grok")
    env["GROK_APP_HOME"] = str(app)
    if os.name == "nt":
        for k in ("ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "SystemDrive", "WINDIR",
                  "ALLUSERSPROFILE", "ProgramData", "OS", "PROCESSOR_ARCHITECTURE"):
            if k in os.environ:
                env[k] = os.environ[k]
        env["WEBVIEW2_USER_DATA_FOLDER"] = str(root / "WebView2")
    return env


def seed_large_history(app, sid, *, standby=False):
    """Start over both replay limits, with rows unrelated to the new CLI turn."""
    namespace = uuid.NAMESPACE_URL if standby else uuid.NAMESPACE_DNS
    rows = []
    for i in range(4100):
        for role in ("user", "assistant"):
            text = "早先的消息" if role == "user" else "长会话历史记录" * 95
            rows.append(dict(id=str(uuid.uuid5(namespace, f"{role}-{i}")),
                             role=role, content=f"{i} {text}", thought=None,
                             createdAt="2026-12-01T00:00:00Z", isError=False))
    if standby:
        # Reserved marker for the sidebar-only destination. No turn is sent here.
        rows[-1]["content"] = "Round 0 ready"
    history = app / "sessions" / sid / "messages.json"
    history.write_text(json.dumps(rows, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    (app / "journal-stats").touch()
    print(f"Large history: {len(rows)} rows, {history.stat().st_size} bytes", flush=True)
    return rows


def seed_standby(app):
    index = app / "sessions_index.json"
    sessions = json.loads(index.read_text(encoding="utf-8"))
    sid = str(uuid.uuid4())
    sessions.append(dict(sessions[0], id=sid, title="长会话验收二"))
    index.write_text(json.dumps(sessions), encoding="utf-8")
    (app / "sessions" / sid).mkdir()
    return sid, seed_large_history(app, sid, standby=True)


def journal_transfers(app):
    stats = [tuple(map(int, line.split())) for line in
             (app / "journal-stats").read_text(encoding="ascii").splitlines()]
    # Older debug hosts report only the transfer type and row count.
    if any(len(row) not in (2, 6) for row in stats):
        raise RuntimeError("Malformed journal transfer stats")
    return stats


def check_transfers(stats, min_rows, limit):
    full = sum(1 for delta, n, *_ in stats if not delta and n >= min_rows)
    tails = sum(1 for delta, n, *_ in stats if delta and n > 0)
    transferred = sum(n for _, n, *_ in stats)
    print(f"Journal repair: full={full} appends={tails} transferred_rows={transferred}", flush=True)
    details = [row for row in stats if len(row) == 6]
    if details:
        print(f"Journal transfers: known={sum(row[2] for row in details)} "
              f"append_after={sum(row[3] for row in details)} "
              f"boundary={sum(row[4] for row in details)} "
              f"max_host_read_ms={max(row[5] for row in details)}", flush=True)
    if not full or not tails or transferred >= limit:
        raise RuntimeError("Missing journal reads or repeated full-history transfers")


def check_large_history(app, sid, seed, turns):
    rows = journal_rows(app, sid)
    if rows[:len(seed)] != seed:
        raise RuntimeError("Persisted history changed during the soak")
    check_transfers(journal_transfers(app), len(seed), len(seed) * turns // 2)
    print("PASS history preserved and new turns repaired incrementally")


def check_large_output(app, turns, checkpoint):
    stats = journal_transfers(app)
    # Two new rows per turn. Full reads at every turn transfer at least
    # 2 + 4 + ... + 2N rows. Also require a real append above 8 MiB.
    check_transfers(stats, 1, turns * (turns + 1) // 2)
    if not any(delta and rows > 0 for delta, rows, *_ in stats[checkpoint:]):
        raise RuntimeError("No incremental repair after the journal exceeded 8 MiB")
    print("PASS large streamed replies repaired incrementally above 8 MiB")


def check_profile(app):
    # Only check our synthetic routing markers. Never log configuration contents.
    profile = (app / "agent-home" / "config.toml").read_text(encoding="utf-8").replace(" ", "")
    if not all(marker in profile for marker in (
        'default="localtest"', '[model.localtest]', 'http://127.0.0.1:',
    )):
        raise RuntimeError("Desktop lost its synthetic provider configuration")


def check_alive(child):
    if child.poll() is not None:
        raise RuntimeError(f"Desktop exited early ({child.returncode})")


def check_no_webview_recovery(app):
    # The same browser can survive a wedged renderer's reload. Check the
    # synchronous main-window diagnostics, not arbitrary log message bodies.
    marker = "grok_app::logging: webview_recovery: label=main "
    files = [p for p in (app / "logs").glob("app.log.*") if p.stat().st_size]
    if not files:
        raise RuntimeError("Missing desktop logs for WebView2 stability check")
    for path in files:
        with path.open(encoding="utf-8", errors="replace") as log:
            for line in log:
                record = line.partition(marker)[2]
                failure = re.match(r"kind=(browser_process_exited|render_process_(?:exited|unresponsive))\b",
                                   record)
                if failure or record.startswith(("action=recreate_done", "action=recreate_failed")):
                    kind = failure.group(1) if failure else "recreated"
                    raise RuntimeError(f"Unexpected main WebView2 failure: {kind}")
    print("PASS no main WebView2 exit, hang or recovery")


def journal_rows(app, sid):
    journal = app / "sessions" / sid / "messages.json"
    return json.loads(journal.read_text(encoding="utf-8"))


def first_turn_stage(app, sid, receipt, model):
    """Best-effort snapshot only. Never retry or consume the queued request."""
    if model.turns:
        return "model_received"
    try:
        if any(row.get("role") == "user" for row in journal_rows(app, sid)):
            return "journaled"
        item_id = receipt.get("queueItemId")
        if receipt.get("status") == "queued" and item_id:
            queue = json.loads((app / "session-api-queue.json").read_text(encoding="utf-8"))
            for item in queue["items"]:
                if item.get("sessionId") == sid and item.get("itemId") == item_id:
                    return "auth_paused" if item.get("authPaused") else "queued"
    except (OSError, ValueError, TypeError, AttributeError, KeyError):
        pass
    return "unknown"


def last_connect_stage(app, sid):
    """Only classify host markers for this chat. Never print log text or paths."""
    stage = "unknown"
    try:
        for path in sorted((app / "logs").glob("app.log.*")):
            with path.open(encoding="utf-8", errors="replace") as log:
                for line in log:
                    if f" session={sid} " not in line or " session: connect " not in line:
                        continue
                    marker = line.partition(" session: connect ")[2]
                    if marker.startswith("session_open_fail "):
                        error = marker.partition(" error=")[2]
                        if error.removeprefix("initialize: ").startswith("rpc timeout on initialize "):
                            stage = "initialize_timeout"
                        elif error.startswith("session/new: rpc timeout on session/new "):
                            stage = "session_new_timeout"
                        else:
                            stage = "session_open_fail"
                    elif marker.startswith(("session_open_ok ", "warm-reuse ok ")):
                        stage = "ready"
                    elif marker.startswith(("session_open_begin ", "prewarm reuse ")):
                        stage = "opening"
                    elif marker.startswith("spawn_fail "):
                        stage = "spawn_fail"
    except OSError:
        pass
    return stage


def completed_edits(app, sid):
    return [r["content"] for r in journal_rows(app, sid) if r.get("role") == "tool"
            and r["content"].startswith(("tool_step|completed|write|", "tool_step|completed|edit|"))]


def check_project_journal(rows):
    """Verify each write and its readback under the right prompt after reconciliation."""
    expected = {
        (1, "tool-call_3"): ("write", "__init__.py"),
        (1, "tool-call_4"): ("read_file", "__init__.py"),
        (1, "tool-call_5"): ("write", "新建 文件.md"),
        (1, "tool-call_6"): ("read_file", "新建 文件.md"),
        (2, "tool-call_3"): ("write", SECOND_FILE),
        (2, "tool-call_4"): ("read_file", SECOND_FILE),
    }
    turn = 0
    prompt_id = None
    seen_ids = set()
    for row in rows:
        content = row["content"]
        if row["role"] == "user":
            turn += 1
            prompt_id = row["id"]
            if content != f"Desktop-loop-{turn}":
                raise RuntimeError("Unexpected journal prompt order")
        if row["role"] != "tool":
            continue
        call, _, owner = row["id"].partition("::turn:")
        if call not in ("tool-call_3", "tool-call_4", "tool-call_5", "tool-call_6"):
            if content.startswith(("tool_step|completed|write|", "tool_step|completed|edit|")):
                raise RuntimeError("Unexpected completed edit in project journal")
            continue
        key = (turn, call)
        if key not in expected or owner != prompt_id or row["id"] in seen_ids:
            raise RuntimeError("Duplicate or misplaced project tool in journal")
        seen_ids.add(row["id"])
        kind, path = expected.pop(key)
        details = content.partition("\n\x01output")[0].splitlines()
        if (row.get("isError") or not content.startswith(f"tool_step|completed|{kind}|")
                or not any(line.startswith("input:") and line.endswith(path) for line in details)):
            raise RuntimeError(f"Wrong journal tool or path for turn {turn} {call}")
    if turn != 2 or expected:
        raise RuntimeError("Missing project calls after tool ID reuse")


def check_pending_write(app, sid, project, model):
    # needs_input also covers plans and questions. Verify this exact Write.
    lease = json.loads((app / "sessions" / sid / "turn_lease.json").read_text(encoding="utf-8"))
    pending = lease.get("pendingTool") or {}
    if (model.step != 3 or model.turns != [1] or not model.read_original
            or lease.get("sessionId") != sid or lease.get("phase") != "permission_prompt"
            or not lease.get("permissionPending") or pending.get("toolCallId") != "call_3"):
        raise RuntimeError("Expected approval for the first project Write")
    if ((project / "__init__.py").read_bytes() != b"BEFORE"
            or (project / "新建 文件.md").exists() or (project / SECOND_FILE).exists()
            or completed_edits(app, sid)):
        raise RuntimeError("Pending project edit changed disk or was marked completed")


def check_project_location(root, app):
    for other in (root, app, app / "workspaces" / "general"):
        if any((other / name).exists() for name in ("__init__.py", "新建 文件.md", SECOND_FILE)):
            raise RuntimeError("Relative project write escaped into a fallback directory")


def check_viewport(values, turn):
    if not (isinstance(values, list) and len(values) == 7 and all(type(v) is int for v in values)):
        return False
    n, matches, visible, rows, nodes, virtualized, _ = values
    return (n == turn and matches == visible == 1 and 0 < rows <= nodes
            and (turn < 100 or (virtualized == 1 and rows < 100)))


def window_sample(app, turn, seq, action):
    request = app / "focus-request.json"
    response = app / "focus-result.json"
    request.write_text(json.dumps([seq, action, turn]), encoding="ascii")
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        time.sleep(.1)
        try:
            values = json.loads(response.read_text(encoding="ascii"))
        except (FileNotFoundError, PermissionError, ValueError):
            continue
        # A previous sample of the same turn cannot confirm a focus change.
        if not (isinstance(values, list) and len(values) == 5 and
                all(type(v) is int for v in values) and values[0] == seq):
            continue
        _, focused, minimized, level, visible = values
        if focused not in (-1, 0, 1) or minimized not in (0, 1) or level not in (0, 1) or visible < 0:
            raise RuntimeError("WebView2 focus or memory target unavailable")
        return focused, minimized, level, visible
    raise RuntimeError("No fresh WebView2 focus sample")


def check_focus_stream(app, turn, call):
    """Drive the real main window while one synthetic reply is streaming."""
    normal, low = 0, 1
    sample, minimize, restore = 0, 1, 2
    seq = 0

    def wait_for(phase, condition, *, action=sample, budget=7):
        nonlocal seq
        deadline = time.monotonic() + budget
        while time.monotonic() < deadline:
            seq += 1
            focused, minimized, level, visible = window_sample(app, turn, seq, action)
            action = sample
            state = call()
            content = state.get("lastAssistantMessage") or ""
            if (state.get("status") != "running" or not content.startswith(f"Round {turn} ready")
                    or f"End {turn}" in content):
                raise RuntimeError(f"Stream interrupted during {phase} code={agent_code(state.get('errorCode'))}")
            if condition(focused, minimized, level, visible, len(content)):
                return visible, len(content)
        raise RuntimeError(f"WebView2 focus check timed out during {phase}")

    # An already focused window need not emit an initial Focused(true).
    # Positive visible length additionally requires document.hasFocus().
    before, _ = wait_for("foreground", lambda f, m, level, v, _: not m and level == normal and v > 0,
                         action=restore)
    started = time.monotonic()
    wait_for("minimize", lambda f, m, level, *_: f == 0 and m and level == normal, action=minimize)

    def background(focused, minimized, level, *_):
        if focused != 0 or not minimized:
            raise RuntimeError("Window regained focus before restore")
        return level == low

    _, initial = wait_for("background LOW", background, budget=18)
    if time.monotonic() - started < 9:
        raise RuntimeError("WebView2 entered LOW without the background grace period")

    def advanced(focused, minimized, level, visible, length):
        if not background(focused, minimized, level):
            raise RuntimeError("WebView2 left LOW before restore")
        return length > initial

    wait_for("streaming in LOW", advanced)
    print(f"PASS turn {turn} minimized, Focused=false, LOW with background progress", flush=True)
    restored, progress = wait_for("restore", lambda f, m, level, v, _:
                                  f == 1 and not m and level == normal and v > before, action=restore)
    wait_for("render after restore", lambda f, m, level, v, length:
             f == 1 and not m and level == normal and v > restored and length > progress)
    print(f"PASS turn {turn} restored, Focused=true, NORMAL with visible stream progress", flush=True)


def inspect_transcript(app, turn, *, timeout=8):
    request = app / "viewport-turn"
    response = app / "viewport-result.json"
    deadline = time.monotonic() + timeout
    values = None
    try:
        request.write_text(str(turn), encoding="ascii")
        while time.monotonic() < deadline:
            time.sleep(.2)
            try:
                values = json.loads(response.read_text(encoding="ascii"))
            except (FileNotFoundError, PermissionError, json.JSONDecodeError):
                continue
            if check_viewport(values, turn):
                _, _, _, rows, nodes, virtualized, gap = values
                print(f"PASS rendered turn {turn}: visible=1 rows={rows} nodes={nodes} "
                      f"virtualized={virtualized} gap={gap}", flush=True)
                return
        if not values:
            raise RuntimeError("No viewport result from debug build with desktop-viewport-test")
        if isinstance(values, list) and len(values) == 7 and all(type(v) is int for v in values):
            raise RuntimeError(f"Viewport turn, matches, visible, rows, nodes, virtualized, gap: {values}")
        raise RuntimeError("Malformed viewport result")
    finally:
        request.unlink(missing_ok=True)


def session_client(child, app, sid):
    path = app / "session-api.json"
    deadline = time.monotonic() + 45
    while not path.is_file():
        check_alive(child)
        if time.monotonic() >= deadline:
            raise TimeoutError("No desktop session API")
        time.sleep(.25)
    api = json.loads(path.read_text(encoding="utf-8"))
    if api["pid"] != child.pid or not re.fullmatch(r"http://127\.0\.0\.1:\d+/?", api["url"]):
        raise RuntimeError("Unexpected API owner or address")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def call(suffix="", data=None, session_id=sid):
        url = api["url"].rstrip("/") + "/v1/sessions/" + session_id + suffix
        request = urllib.request.Request(url, data=json.dumps(data).encode() if data else None,
                                         headers={"Authorization": "Bearer " + api["token"],
                                                  "Content-Type": "application/json"})
        # A cold Windows spawn can outlast the session API's 15s dispatch
        # budget. Retry only its explicit retry_later and reuse the same key.
        started = time.monotonic()
        for attempt in range(4):
            try:
                with opener.open(request, timeout=25) as response:
                    return json.load(response)
            except urllib.error.HTTPError as exc:
                result = json.load(exc)
                if exc.code == 503 and result.get("status") == "retry_later" and attempt < 3:
                    print(f"Desktop retry_later attempt={attempt + 1} elapsed={time.monotonic() - started:.1f}s",
                          flush=True)
                    time.sleep(5)
                    continue
                code = dispatch_failure_kind(result.get("message"))
                raise RuntimeError(f"Desktop HTTP {exc.code} {code} elapsed={time.monotonic() - started:.1f}s") from None

    time.sleep(25 if os.name == "nt" else 5)
    check_profile(app)
    return call


class ConcurrentModel:
    """Use the same tool IDs and request keys in two overlapping sessions."""

    def __init__(self, project, sid):
        self.project = project
        self.ids = {"A": sid, "B": str(uuid.uuid4())}
        self.barrier = threading.Barrier(2, timeout=35)
        self.steps = {}

    def seed(self, app):
        index = app / "sessions_index.json"
        rows = json.loads(index.read_text(encoding="utf-8"))
        rows.append(dict(rows[0], id=self.ids["B"], title="并发会话二"))
        index.write_text(json.dumps(rows), encoding="utf-8")
        folder = app / "sessions" / self.ids["B"]
        folder.mkdir()
        (folder / "messages.json").write_text("[]", encoding="utf-8")
        for owner in self.ids:
            (self.project / f"测试-{owner}.txt").write_text("ORIGINAL", encoding="utf-8")

    def respond(self, request):
        last = next((r for r in reversed(request["messages"]) if r["role"] == "user"), {})
        matches = re.findall(r"Pair-([AB])-([0-9]+)-check", str(last.get("content")))
        if not matches:
            return [], "local test"
        owner, n = matches[-1]
        key = (owner, n)
        step = self.steps.get(key, 0)
        self.steps[key] = step + 1
        self.barrier.wait()
        if owner == "AB"[int(n) % 2]:
            time.sleep(.06)
        marker = f"SAVED-{owner}-{n}"
        if step == 3:
            read = request["messages"][-1]
            if read["role"] != "tool" or marker not in str(read.get("content")):
                raise RuntimeError("Concurrent readback differs")
            return [], f"FINISHED-{owner}-{n}"
        if step > 3:
            raise RuntimeError("Unexpected concurrent inference")
        args = {"path": str(self.project / f"测试-{owner}.txt")}
        if step == 1:
            args["contents"] = marker
        return [(f"same_{n}_{step}", "Write" if step == 1 else "Read", args)], None

    def check_receipt(self, owner, n, receipt):
        # The window can be reconnecting its restored chat on the first POST.
        # A queue receipt is only acceptance. Both requests still have to cross
        # the model barrier, write the right file and finish exactly once.
        if (receipt.get("ok") is not True or receipt.get("sessionId") != self.ids[owner]
                or receipt.get("idempotencyKey") != f"duplicate-{n}"):
            raise RuntimeError(f"Concurrent pair {n} chat {owner} has a mismatched receipt")
        status = receipt.get("status")
        if status == "queued" and n == 1:
            if (not receipt.get("queueItemId")
                    or receipt.get("queuedPrompt") != f"Pair-{owner}-{n}-check"):
                raise RuntimeError("Concurrent startup has an invalid queue receipt")
        elif status != "turn_started":
            raise RuntimeError(f"Concurrent pair {n} chat {owner} did not start")
        if n == 1:
            print(f"Concurrent first pair chat {owner}: {status}", flush=True)

    def exercise(self, child, app, count):
        call = session_client(child, app, self.ids["A"])
        with ThreadPoolExecutor(max_workers=2) as pool:
            for n in range(1, count + 1):
                starts = {owner: pool.submit(call, "/turns", {
                    "prompt": f"Pair-{owner}-{n}-check", "idempotencyKey": f"duplicate-{n}",
                }, self.ids[owner]) for owner in ("AB" if n % 2 else "BA")}
                for owner, job in starts.items():
                    self.check_receipt(owner, n, job.result())
                deadline = time.monotonic() + 45
                while True:
                    check_alive(child)
                    states = {o: call(session_id=sid) for o, sid in self.ids.items()}
                    for owner, state in states.items():
                        if state["status"] in ("needs_input", "error"):
                            code = agent_code(state.get("errorCode"))
                            raise RuntimeError(f"Concurrent pair {n} chat {owner} stopped code={code}")
                    if all(state["status"] == "idle" and f"FINISHED-{o}-{n}" in
                           str(state.get("lastAssistantMessage")) for o, state in states.items()):
                        break
                    if time.monotonic() >= deadline:
                        raise TimeoutError(f"Concurrent pair {n} did not finish")
                    time.sleep(.2)
                for owner in self.ids:
                    target = self.project / f"测试-{owner}.txt"
                    if target.read_text(encoding="utf-8").strip() != f"SAVED-{owner}-{n}":
                        raise RuntimeError(f"Concurrent pair {n} disk mismatch")
                if n % 25 == 0 or n == count:
                    print(f"Concurrent pairs {n} / {count}", flush=True)
        time.sleep(3)
        for owner, sid in self.ids.items():
            writes = completed_edits(app, sid)
            if len(writes) != count or not all(f"测试-{owner}.txt" in row for row in writes):
                raise RuntimeError("Missing or misplaced concurrent writes")
            rows = journal_rows(app, sid)
            users = [r for r in rows if r.get("role") == "user"]
            if len(users) != count or any(f"Pair-{owner}-{n}-check" not in row["content"]
                                          for n, row in enumerate(users, 1)):
                raise RuntimeError("Concurrent prompts are missing, duplicated or out of order")
            other = "A" if owner == "B" else "B"
            if any(f"测试-{other}.txt" in r["content"] or f"FINISHED-{other}-" in r["content"]
                   for r in rows):
                raise RuntimeError("Foreign message in concurrent session")
            print(f"PASS session {owner}: {count} writes, no foreign rows", flush=True)


def switch_history(app, turn, switches):
    # Match the sampler's UTC clock. The desktop probe actually clicks the
    # inactive sidebar row and verifies the destination's rendered last line.
    def now():
        return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")

    before = now()
    inspect_transcript(app, 0, timeout=30)
    # Let the warm-open debounce elapse even on subsequent cached visits.
    time.sleep(.7)
    inspect_transcript(app, turn, timeout=30)
    switches.append((turn, before, now()))
    print(f"PASS sidebar round trip after turn {turn}", flush=True)


def exercise(child, app, sid, project, model, turns, policy="accept_edits", inspect_view=False, switches=None):
    startup = time.monotonic()
    call = session_client(child, app, sid)
    start = time.monotonic()
    print(f"Desktop first turn submit at {start - startup:.1f}s", flush=True)
    missing = []
    inspect_turns = {1, turns // 2, model.focus_turn, turns}
    if switches is not None:
        inspect_turns.update(range(10, turns + 1, 10))
        checkpoint = 0
    elif model.large_output:
        inspect_turns.update((turns // 4, turns * 3 // 4, turns - 10))
    for turn in range(1, turns + 1):
        check_alive(child)
        data = {"prompt": f"Desktop-loop-{turn}", "idempotencyKey": f"desktop-{turn}"}
        receipt = call("/turns", data)
        if turn == 1:
            accepted = receipt.get("status")
            if accepted not in ("queued", "turn_started"):
                raise RuntimeError("Unexpected first turn receipt")
            print(f"Desktop first turn {accepted} dispatch={time.monotonic() - start:.1f}s", flush=True)
        if turn % 10 == 0 and receipt != call("/turns", data):
            raise RuntimeError("Idempotency mismatch")
        deadline = time.monotonic() + 90
        check_focus = turn == model.focus_turn
        preview = f"Round {turn} build log" if model.large_output else f"Round {turn} ready"
        while True:
            time.sleep(.25)
            check_alive(child)
            state = call()
            if state.get("status") not in ("idle", "running", "needs_input", "error"):
                raise RuntimeError("Unexpected desktop session status")
            if policy == "ask" and state["status"] == "needs_input":
                # Confirm it stays pending rather than briefly flashing an approval.
                time.sleep(1)
                check_alive(child)
                if call()["status"] != "needs_input":
                    raise RuntimeError("Approval disappeared without a decision")
                check_pending_write(app, sid, project, model)
                print("PASS pending Write approval, unchanged project and journal", flush=True)
                return
            if state["status"] in ("needs_input", "error") or time.monotonic() > deadline:
                detail = f"code={agent_code(state.get('errorCode'))} elapsed={time.monotonic() - startup:.1f}s"
                if turn == 1:
                    detail += (f" stage={first_turn_stage(app, sid, receipt, model)}"
                               f" connect={last_connect_stage(app, sid)}")
                raise RuntimeError(f"Turn {turn}, status {state['status']}, actions {model.step}, {detail}")
            if (check_focus and state["status"] == "running" and
                    str(state.get("lastAssistantMessage")).startswith(f"Round {turn} ready")):
                check_focus_stream(app, turn, call)
                check_focus = False
            if state["status"] == "idle" and preview in str(state.get("lastAssistantMessage")):
                if check_focus:
                    raise RuntimeError("Missed the streaming window for focus checks")
                if policy == "ask":
                    raise RuntimeError("Project turn finished without waiting for approval")
                break
        if turn == 1 or (turn == 2 and model.reuse_calls):
            if not model.writes_match(project):
                raise RuntimeError("Disk or CLI readback differs")
            if turn == 1:
                print("PASS Unicode paths, edit and create, CLI readbacks and disk agree", flush=True)
            else:
                print("PASS reused call_3 and call_4, CLI readbacks and all three files agree", flush=True)
        if inspect_view and turn in inspect_turns:
            try:
                inspect_transcript(app, turn, timeout=20 if model.large_output else 8)
            except (OSError, subprocess.SubprocessError, RuntimeError) as error:
                detail = str(error) if isinstance(error, RuntimeError) else type(error).__name__
                print(f"Desktop transcript check failed on turn {turn}: {detail}", flush=True)
                missing.append(turn)
        if switches is not None and turn % 10 == 0:
            if missing:
                raise RuntimeError(f"Expected the main history before switching: {missing}")
            if not any(delta and n > 0 for delta, n, *_ in journal_transfers(app)[checkpoint:]):
                raise RuntimeError(f"No incremental repair in the ten turns ending at {turn}")
            switch_history(app, turn, switches)
            checkpoint = len(journal_transfers(app))
        elif switches is None and model.large_output and turn == turns - 10:
            size = (app / "sessions" / sid / "messages.json").stat().st_size
            if size <= 8 * 1024 * 1024:
                raise RuntimeError("Large output did not cross the 8 MiB replay limit")
            checkpoint = len(journal_transfers(app))
            print(f"Large output: {size} bytes on disk at turn {turn}, transfers={checkpoint}", flush=True)
        if turn % 25 == 0 or turn == turns:
            print(f"Turns {turn} / {turns}, elapsed {time.monotonic() - start:.1f}s", flush=True)
        time.sleep(.25)
    if model.turns != list(range(1, turns + 1)):
        raise RuntimeError("Lost or duplicate inference")
    time.sleep(10)
    check_alive(child)
    if model.large_output:
        rows = journal_rows(app, sid)
        model.check_replies(rows)
        size = sum(len(r["content"].encode()) for r in rows
                   if r.get("role") == "assistant" and r["content"].strip().startswith("Round "))
        print(f"PASS {turns} streamed build logs, verified {size} reply bytes", flush=True)
        if switches is None:
            check_large_output(app, turns, checkpoint)
    elif model.stream:
        model.check_replies(journal_rows(app, sid))
        print(f"PASS {turns // 5} streamed Markdown replies of 16 chunks each, full journal bodies")
    if model.reuse_calls:
        check_project_journal(journal_rows(app, sid))
        print("PASS separate write and read records per turn after tool ID reuse")
    else:
        edits = completed_edits(app, sid)
        if len(edits) != 2 or any(
            sum(name in row for row in edits) != 1 for name in ("__init__.py", "新建 文件.md")
        ):
            raise RuntimeError("Missing or duplicated confirmed edit in desktop journal")
        print("PASS one edit and one creation in the desktop journal")
    print(f"PASS desktop: {turns} turns, {turns // 10} duplicate submissions")
    return missing


def summarize(root, expected_version=None, *, browser_limit_mib=None, switches=None):
    report = next(root.glob("grok-wv2-*.csv"), None)
    if report is None:
        raise RuntimeError("Missing WebView2 sampler report")
    with report.open(encoding="utf-8-sig") as f:
        rows = list(csv.DictReader(f))

    # Recovery can leave the desktop and test session alive after an OOM.
    # Never splice another browser's small baseline onto a growing series,
    # including when Windows has assigned the replacement the same PID.
    browsers = {}
    indices = set()
    for row in rows:
        if row["Role"] != "browser":
            continue
        index = int(row["Sample"])
        indices.add(index)
        key = (row["PID"], row["StartUtc"])
        series, versions = browsers.setdefault(key, ({}, set()))
        series[index] = int(row["PrivateBytes"]) / 1048576
        if row["FileVersion"]:
            versions.add(row["FileVersion"])
    for (pid, started), (series, versions) in browsers.items():
        mib = list(series.values())
        print(f"Browser PID={pid} start={started} private MiB samples:",
              ",".join(f"{m:.1f}" for m in mib))
        print(f"browser: {len(mib)} samples, {sorted(versions)}; "
              f"private MiB first={mib[0]:.1f} max={max(mib):.1f} last={mib[-1]:.1f}")
        # A successful launch alone doesn't prove the loader used Fixed Version.
        # Require a positive match for each browser, even across PID reuse.
        if expected_version and versions != {expected_version}:
            raise RuntimeError(f"Expected WebView2 {expected_version}, observed {sorted(versions)}")
    if len(indices) < 2:
        raise RuntimeError("Missing live samples for browser")
    first, last = min(indices), max(indices)
    continuous = [key for key, (series, _) in browsers.items() if first in series and last in series]
    if not continuous:
        raise RuntimeError("No single WebView2 browser process spans the run; check for recovery")
    if switches is not None:
        if not switches or len(continuous) != 1:
            raise RuntimeError("Need sidebar round trips on one identifiable browser")
        key = continuous[0]
        timeline = [(r["SampleUtc"], int(r["PrivateBytes"]) / 1048576) for r in rows
                    if r["Role"] == "browser" and (r["PID"], r["StartUtc"]) == key]
        for turn, start, end in switches:
            before = [mib for utc, mib in timeline if utc <= start]
            after = [mib for utc, mib in timeline if utc >= end]
            if not before or not after:
                raise RuntimeError(f"No browser samples bracketing sidebar round trip {turn}")
            print(f"Browser PID={key[0]} private MiB around turn {turn}: "
                  f"before={before[-1]:.1f} returned={after[0]:.1f}")
        print(f"Browser PID={key[0]} private MiB after final idle={timeline[-1][1]:.1f}")

    for role in ("app", "renderer", "GPU"):
        samples = {}
        pids = set()
        versions = set()
        for row in rows:
            if row["Role"] == role:
                index = int(row["Sample"])
                samples[index] = samples.get(index, 0) + int(row["PrivateBytes"])
                pids.add(row["PID"])
                versions.add(row["FileVersion"])
        if not samples and role == "GPU":
            continue
        if len(samples) < 2:
            raise RuntimeError(f"Missing live samples for {role}")
        mib = [v / 1048576 for v in samples.values()]
        print(f"{role}: {len(samples)} samples, {len(pids)} processes, {sorted(versions)}; "
              f"private MiB first={mib[0]:.1f} max={max(mib):.1f} last={mib[-1]:.1f}")
    if browser_limit_mib is not None and any(
            max(series.values()) >= browser_limit_mib for series, _ in browsers.values()):
        raise RuntimeError(f"Browser private memory reached the {browser_limit_mib} MiB test limit")


def run(args, root, policy):
    app = root / "app"
    app.mkdir()
    project = root / "项目 示例" if args.project_writes else app / "workspaces" / "general"
    project.mkdir(parents=True)
    (project / "MEMORY.md").write_text("PROJECT", encoding="utf-8")
    (project / "__init__.py").write_text("BEFORE", encoding="utf-8")
    sid = str(uuid.uuid4())
    switches = [] if args.switch_history else None
    focus_turn = focus_test_turn(os.name, args.inspect_transcript, args.stream, args.turns)
    model = (ConcurrentModel(project, sid) if args.concurrent_pairs else
             RuntimeModel(project, relative=args.project_writes, stream=args.stream, focus_turn=focus_turn,
                          large_output=args.large_output or args.switch_history))
    with (responses_relay(model) if args.project_writes else HARNESS["relay"](project, model)) as server:
        env = prepare(root, app, args.cli, sid, server.server_port,
                      project=project if args.project_writes else None, policy=policy)
        if args.concurrent_pairs:
            model.seed(app)
        if args.switch_history:
            standby, standby_seed = seed_standby(app)
            env["GROK_APP_TEST_SWITCH_HISTORY"] = "1"
        if args.large_history or args.switch_history:
            seed = seed_large_history(app, sid)
        if args.large_output:
            (app / "journal-stats").touch()
        if args.large_history or args.large_output or args.switch_history:
            env["GROK_APP_TEST_JOURNAL"] = "1"
        if args.fixed_webview2:
            env["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] = str(Path(args.fixed_webview2[0]).resolve())
        if args.disable_gpu_compositing:
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = "--disable-gpu-compositing"
            print("Requested WebView2 --disable-gpu-compositing", flush=True)
        if args.inspect_transcript:
            env["GROK_APP_TEST_VIEWPORT"] = "1"
        if focus_turn:
            env["GROK_APP_TEST_FOCUS"] = "1"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        sampler = None
        # The sampler writes beside its script. Neither it nor a lingering
        # WebView2 helper should inherit the profile as a working directory.
        cwd = root.parent if os.name == "nt" and not args.project_writes else root
        with subprocess.Popen([str(args.app)], cwd=cwd, env=env, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL) as child:
            job = None
            try:
                job = runtime_job(child)
                if args.concurrent_pairs:
                    model.exercise(child, app, args.concurrent_pairs)
                    if os.name == "nt":
                        check_no_webview_recovery(app)
                    return
                if os.name == "nt" and not args.project_writes:
                    script = shutil.copy(HERE / "Sample-GrokWebView2.ps1", root)
                    sampler = subprocess.Popen(["powershell.exe", "-NoProfile", "-File", script,
                                                "-AppPid", str(child.pid), "-DurationSeconds", "1800",
                                                "-IntervalSeconds", "3"], cwd=root.parent)
                missing = exercise(child, app, sid, project, model,
                                   2 if args.project_writes else args.turns, policy, args.inspect_transcript, switches)
                if args.switch_history and (len(switches) != args.turns // 10 or
                                            journal_rows(app, standby) != standby_seed):
                    raise RuntimeError("Missing sidebar switch or changed standby history")
                if args.large_history or args.switch_history:
                    check_large_history(app, sid, seed, args.turns)
                if args.project_writes:
                    check_project_location(root, app)
                    print(f"PASS Responses project, shared, workspace, relative paths, {policy}", flush=True)
                check_profile(app)
                if sampler and sampler.poll() is not None:
                    raise RuntimeError("WebView2 sampling ended before the desktop run finished")
                if os.name == "nt":
                    check_no_webview_recovery(app)
            finally:
                server.shutdown()
                stop_runtime(child, job)
                if sampler:
                    try:
                        sampler.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        sampler.kill()
                        sampler.wait()
                    if sampler.returncode:
                        raise RuntimeError("WebView2 sampler failed")
                    # Keep peak diagnostics even when a turn or journal check
                    # failed before completion. Both large-output soaks have a limit.
                    summarize(root, args.fixed_webview2[1] if args.fixed_webview2 else None,
                              browser_limit_mib=1024 if model.large_output else None,
                              switches=switches if switches else None)
        if missing:
            raise RuntimeError(f"Desktop did not show the expected replies: {missing}")


def runtime_job(child):
    """Own the disposable process tree even after a WebView2 parent exits."""
    if os.name != "nt":
        return None
    import ctypes
    from ctypes import wintypes

    class JobAccounting(ctypes.Structure):
        _fields_ = [
            ("user_time", ctypes.c_longlong), ("kernel_time", ctypes.c_longlong),
            ("period_user", ctypes.c_longlong), ("period_kernel", ctypes.c_longlong),
            ("faults", wintypes.DWORD), ("total", wintypes.DWORD),
            ("active", wintypes.DWORD), ("terminated", wintypes.DWORD),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.argtypes = (ctypes.c_void_p, wintypes.LPCWSTR)
    kernel.CreateJobObjectW.restype = wintypes.HANDLE
    kernel.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel.AssignProcessToJobObject.restype = wintypes.BOOL
    kernel.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    kernel.TerminateJobObject.restype = wintypes.BOOL
    kernel.QueryInformationJobObject.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p,
                                                  wintypes.DWORD, ctypes.c_void_p)
    kernel.QueryInformationJobObject.restype = wintypes.BOOL
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel.CloseHandle.restype = wintypes.BOOL
    job = kernel.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())
    # Popen keeps the exact process handle alive. Do not reopen by PID or
    # enumerate unrelated desktop processes on the runner.
    if not kernel.AssignProcessToJobObject(job, int(child._handle)):
        error = ctypes.get_last_error()
        kernel.CloseHandle(job)
        raise ctypes.WinError(error)

    def finish():
        try:
            if not kernel.TerminateJobObject(job, 1):
                raise ctypes.WinError(ctypes.get_last_error())
            # JobObjectBasicAccountingInformation. Termination can return
            # before the last helper has released its directory handles.
            counts = JobAccounting()
            deadline = time.monotonic() + 8
            while True:
                if not kernel.QueryInformationJobObject(job, 1, ctypes.byref(counts),
                                                        ctypes.sizeof(counts), None):
                    raise ctypes.WinError(ctypes.get_last_error())
                if not counts.active:
                    print(f"PASS Windows test job released all {counts.total} processes", flush=True)
                    break
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"{counts.active} test processes still running")
                time.sleep(.05)
        finally:
            kernel.CloseHandle(job)

    return finish


def stop_runtime(child, job=None):
    if job is not None:
        # A replaced browser's helpers need not be descendants of any
        # current PID. They are still members of our private job.
        try:
            job()
            child.wait(timeout=8)
            return
        except (OSError, subprocess.TimeoutExpired):
            stop_runtime(child)
            raise
    # Only target this live Popen while its process handle is still held.
    # Stopping the host alone leaves the CLI and WebView2 holding profile locks.
    if child.poll() is not None:
        return
    try:
        if os.name == "nt":
            taskkill = os.path.join(os.environ["SystemRoot"], "System32", "taskkill.exe")
            subprocess.run([taskkill, "/PID", str(child.pid), "/T", "/F"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15)
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=8)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=8)


def cleanup_runtime(root):
    # WebView2 can still hold a lock or remove it between scandir and unlink.
    for attempt in range(20):
        try:
            shutil.rmtree(root)
            return
        except OSError as error:
            if isinstance(error, FileNotFoundError) and not root.exists():
                return
            # Sharing/lock violation or a late file appearing before rmdir.
            if (not isinstance(error, (PermissionError, FileNotFoundError))
                    and getattr(error, "winerror", None) not in (32, 33, 145)):
                raise
            if attempt == 19:
                raise
            time.sleep(.5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--fixed-webview2", nargs=2, metavar=("DIRECTORY", "VERSION"),
                        help="Run the Windows soak against a specific runtime and verify its live version")
    parser.add_argument("--disable-gpu-compositing", action="store_true",
                        help="Request the WebView2 compositing setting reported in #1411")
    parser.add_argument("--stream", action="store_true",
                        help="Send tables and code in 16 timed chunks every fifth turn")
    parser.add_argument("--large-history", action="store_true",
                        help="Seed over 8 MiB and 8192 rows, verify on-disk history and repair transfers")
    parser.add_argument("--large-output", action="store_true",
                        help="Stream about 100 KiB of build logs per reply, verify rendering and journal repair")
    parser.add_argument("--switch-history", action="store_true",
                        help="Stream large replies and click between two 8200-row histories every ten turns")
    parser.add_argument("--inspect-transcript", action="store_true",
                        help="Check rendering with --features desktop-viewport-test. On Windows, "
                             "--stream and at least 10 turns also minimize and restore the test window")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--turns", type=int, default=100)
    mode.add_argument("--concurrent-pairs", type=int,
                      help="Start two overlapping sessions per round, with matching request and tool IDs")
    mode.add_argument("--project-writes", action="store_true",
                      help="Exercise Responses project writes with approval granted and pending")
    args = parser.parse_args()
    if args.switch_history and (not args.inspect_transcript or args.turns < 20
                                or args.turns % 10 or args.large_history or args.large_output or args.stream):
        parser.error("--switch-history requires --inspect-transcript and a multiple of ten turns >=20, "
                     "with no other stream/history mode")
    if args.large_history and (not args.inspect_transcript or args.turns < 8):
        parser.error("--large-history requires --inspect-transcript and at least eight turns")
    if args.large_output and (args.large_history or args.stream or not args.inspect_transcript or args.turns < 100):
        parser.error("--large-output requires --inspect-transcript, >=100 turns and no other stream/history mode")
    if args.concurrent_pairs is not None and (args.concurrent_pairs <= 0 or args.stream or
            args.inspect_transcript or args.fixed_webview2 or args.disable_gpu_compositing):
        parser.error("--concurrent-pairs requires a positive count and no soak options")
    if args.project_writes and args.inspect_transcript:
        parser.error("--inspect-transcript requires a session soak")
    if (args.fixed_webview2 or args.disable_gpu_compositing) and (os.name != "nt" or args.project_writes):
        parser.error("WebView2 options require a Windows soak with sampling")
    if args.fixed_webview2:
        if not (Path(args.fixed_webview2[0]) / "msedgewebview2.exe").is_file():
            parser.error("Missing Fixed Version msedgewebview2.exe")
    for name in ("app", "cli"):
        setattr(args, name, getattr(args, name).absolute())
        if not getattr(args, name).is_file():
            parser.error(f"Missing {name} binary")
    if args.stream and (args.project_writes or args.turns < 5):
        parser.error("--stream requires a soak of at least five turns")
    if args.turns <= 0:
        parser.error("Need at least one turn")
    for policy in (("accept_edits", "ask") if args.project_writes else ("accept_edits",)):
        root = Path(tempfile.mkdtemp(prefix="Grok App 验收 "))
        try:
            run(args, root, policy)
        finally:
            cleanup_runtime(root)
