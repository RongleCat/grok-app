"""Exercise a built Grok App against a real CLI and a synthetic loopback model.

Close other copies of the desktop app first. The Windows sampler only sees the
test instance's own WebView2 tree. Never reuse existing homes, tokens or logs.
Default: Chat Completions soak with WebView2 sampling on Windows.
--project-writes: two separate Responses projects for accept_edits and ask (#1401).
"""
import argparse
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


class RuntimeModel:
    def __init__(self, project, relative=False):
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
        self.turns = []
        self.readbacks = []

    def writes_match(self, project):
        return self.readbacks == [True, True] and all(
            (project / filename).read_text(encoding="utf-8").strip() == expected
            for filename, expected in (("__init__.py", "AFTER"), ("新建 文件.md", "CREATED"))
        )

    def respond(self, request):
        last = request["messages"][-1]
        if last.get("role") == "user":
            matches = re.findall(r"Desktop-loop-(\d+)", str(last["content"]))
            if not matches:
                return [], "Local test"
            self.turns.append(int(matches[-1]))
        if self.step == 2:
            self.read_original = last["role"] == "tool" and "BEFORE" in str(last["content"])
        # Each read follows a write. Verify what the CLI returned, then
        # independently verify both files from the test process.
        if len(self.turns) == 1 and self.step >= 2:
            (prev, args), (current, _) = self.actions[self.step - 2:self.step]
            if prev == "Write" and current == "Read":
                self.readbacks.append(last["role"] == "tool" and args["contents"] in str(last["content"]))
        if self.step < len(self.actions):
            action = self.actions[self.step]
            self.step += 1
            return [(f"call_{self.step}", *action)], None
        return [], f"Round {self.turns[-1]} ready\n\n- **Desktop**\n- `local`\n"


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


def completed_edits(app, sid):
    journal = app / "sessions" / sid / "messages.json"
    rows = json.loads(journal.read_text(encoding="utf-8"))
    return [r["content"] for r in rows if r.get("role") == "tool" and
            r["content"].startswith(("tool_step|completed|write|", "tool_step|completed|edit|"))]


def check_pending_write(app, sid, project, model):
    # needs_input also covers plans and questions. Verify this exact Write.
    lease = json.loads((app / "sessions" / sid / "turn_lease.json").read_text(encoding="utf-8"))
    pending = lease.get("pendingTool") or {}
    if (model.step != 3 or model.turns != [1] or not model.read_original
            or lease.get("sessionId") != sid or lease.get("phase") != "permission_prompt"
            or not lease.get("permissionPending") or pending.get("toolCallId") != "call_3"):
        raise RuntimeError("Expected approval for the first project Write")
    if ((project / "__init__.py").read_bytes() != b"BEFORE"
            or (project / "新建 文件.md").exists() or completed_edits(app, sid)):
        raise RuntimeError("Pending project edit changed disk or was marked completed")


def check_project_location(root, app):
    for other in (root, app, app / "workspaces" / "general"):
        if any((other / name).exists() for name in ("__init__.py", "新建 文件.md")):
            raise RuntimeError("Relative project write escaped into a fallback directory")


def exercise(child, app, sid, project, model, turns, policy="accept_edits"):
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

    def call(suffix="", data=None):
        url = api["url"].rstrip("/") + "/v1/sessions/" + sid + suffix
        request = urllib.request.Request(url, data=json.dumps(data).encode() if data else None,
                                         headers={"Authorization": "Bearer " + api["token"],
                                                  "Content-Type": "application/json"})
        # A cold Windows spawn can outlast the session API's 15s dispatch
        # budget. Retry only its explicit retry_later and reuse the same key.
        for attempt in range(4):
            try:
                with opener.open(request, timeout=25) as response:
                    return json.load(response)
            except urllib.error.HTTPError as exc:
                result = json.load(exc)
                if exc.code == 503 and result.get("status") == "retry_later" and attempt < 3:
                    time.sleep(5)
                    continue
                message = str(result.get("message", ""))
                code = re.match(r"[A-Z_]{3,32}\b", message)
                raise RuntimeError(f"Desktop HTTP {exc.code} {code[0] if code else 'unknown'}") from None

    time.sleep(25 if os.name == "nt" else 5)
    check_profile(app)
    start = time.monotonic()
    for turn in range(1, turns + 1):
        check_alive(child)
        data = {"prompt": f"Desktop-loop-{turn}", "idempotencyKey": f"desktop-{turn}"}
        receipt = call("/turns", data)
        if turn % 10 == 0 and receipt != call("/turns", data):
            raise RuntimeError("Idempotency mismatch")
        deadline = time.monotonic() + 90
        while True:
            time.sleep(.25)
            check_alive(child)
            state = call()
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
                raise RuntimeError(f"Turn {turn}, status {state['status']}, actions {model.step}")
            if state["status"] == "idle" and f"Round {turn} ready" in str(state.get("lastAssistantMessage")):
                if policy == "ask":
                    raise RuntimeError("Project turn finished without waiting for approval")
                break
        if turn == 1:
            if not model.writes_match(project):
                raise RuntimeError("Disk or CLI readback differs")
            print("PASS Unicode paths, edit and create, CLI readbacks and disk agree", flush=True)
        if turn % 25 == 0 or turn == turns:
            print(f"Turns {turn} / {turns}, elapsed {time.monotonic() - start:.1f}s", flush=True)
        time.sleep(.25)
    if model.turns != list(range(1, turns + 1)):
        raise RuntimeError("Lost or duplicate inference")
    time.sleep(10)
    check_alive(child)
    edits = completed_edits(app, sid)
    if len(edits) != 2 or any(
        sum(name in row for row in edits) != 1 for name in ("__init__.py", "新建 文件.md")
    ):
        raise RuntimeError("Missing or duplicated confirmed edit in desktop journal")
    print("PASS one edit and one creation in the desktop journal")
    print(f"PASS desktop: {turns} turns, {turns // 10} duplicate submissions")


def summarize(root, expected_version=None):
    with next(root.glob("grok-wv2-*.csv")).open(encoding="utf-8-sig") as f:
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
    if not any(first in series and last in series for series, _ in browsers.values()):
        raise RuntimeError("No single WebView2 browser process spans the run; check for recovery")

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


def run(args, root, policy):
    app = root / "app"
    app.mkdir()
    project = root / "项目 示例" if args.project_writes else app / "workspaces" / "general"
    project.mkdir(parents=True)
    (project / "MEMORY.md").write_text("PROJECT", encoding="utf-8")
    (project / "__init__.py").write_text("BEFORE", encoding="utf-8")
    model = RuntimeModel(project, relative=args.project_writes)
    sid = str(uuid.uuid4())
    with (responses_relay(model) if args.project_writes else HARNESS["relay"](project, model)) as server:
        env = prepare(root, app, args.cli, sid, server.server_port,
                      project=project if args.project_writes else None, policy=policy)
        if args.fixed_webview2:
            env["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] = str(Path(args.fixed_webview2[0]).resolve())
        if args.disable_gpu_compositing:
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = "--disable-gpu-compositing"
            print("Requested WebView2 --disable-gpu-compositing", flush=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        sampler = None
        with subprocess.Popen([str(args.app)], cwd=root, env=env, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL) as child:
            try:
                if os.name == "nt" and not args.project_writes:
                    script = shutil.copy(HERE / "Sample-GrokWebView2.ps1", root)
                    sampler = subprocess.Popen(["powershell.exe", "-NoProfile", "-File", script,
                                                "-AppPid", str(child.pid), "-DurationSeconds", "1800",
                                                "-IntervalSeconds", "3"], cwd=root)
                exercise(child, app, sid, project, model, 1 if args.project_writes else args.turns, policy)
                if args.project_writes:
                    check_project_location(root, app)
                    print(f"PASS Responses project, shared, workspace, relative paths, {policy}", flush=True)
                check_profile(app)
                if sampler and sampler.poll() is not None:
                    raise RuntimeError("WebView2 sampling ended before the desktop run finished")
            finally:
                server.shutdown()
                if os.name == "nt" and child.poll() is None:
                    # Stop only our test tree, including the CLI and WebView2.
                    subprocess.run(["taskkill.exe", "/PID", str(child.pid), "/T", "/F"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15)
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        child.kill()
                if sampler:
                    try:
                        sampler.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        sampler.kill()
                        sampler.wait()
        if sampler:
            if sampler.returncode:
                raise RuntimeError("WebView2 sampler failed")
            summarize(root, args.fixed_webview2[1] if args.fixed_webview2 else None)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--fixed-webview2", nargs=2, metavar=("DIRECTORY", "VERSION"),
                        help="Run the Windows soak against a specific runtime and verify its live version")
    parser.add_argument("--disable-gpu-compositing", action="store_true",
                        help="Request the WebView2 compositing setting reported in #1411")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--turns", type=int, default=100)
    mode.add_argument("--project-writes", action="store_true",
                      help="Exercise Responses project writes with approval granted and pending")
    args = parser.parse_args()
    if (args.fixed_webview2 or args.disable_gpu_compositing) and (os.name != "nt" or args.project_writes):
        parser.error("WebView2 options require a Windows soak with sampling")
    if args.fixed_webview2:
        if not (Path(args.fixed_webview2[0]) / "msedgewebview2.exe").is_file():
            parser.error("Missing Fixed Version msedgewebview2.exe")
    for name in ("app", "cli"):
        setattr(args, name, getattr(args, name).absolute())
        if not getattr(args, name).is_file():
            parser.error(f"Missing {name} binary")
    if args.turns <= 0:
        parser.error("Need at least one turn")
    for policy in (("accept_edits", "ask") if args.project_writes else ("accept_edits",)):
        root = Path(tempfile.mkdtemp(prefix="Grok App 验收 "))
        try:
            run(args, root, policy)
        finally:
            # On Windows the OS can still be releasing the last runtime lock.
            for n in range(20):
                try:
                    shutil.rmtree(root)
                    break
                except PermissionError:
                    if n == 19:
                        raise
                    time.sleep(.5)
