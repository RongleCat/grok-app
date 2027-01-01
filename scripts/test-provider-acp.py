#!/usr/bin/env python3
"""Exercise Grok Build 2's real ACP tools against a loopback-only model stub.

Run manually with python3 scripts/test-provider-acp.py [--cli /path/to/grok].
Use --app /path/to/grok-app to test a freshly built native hook (required on
Windows except for --case resume). With --case pipe this needs only the binary.
--case resume verifies native context after replacing the entire process home,
both in the app's workspace sandbox and with the sandbox off.
Each case uses an empty home, a temporary project and deterministic tool calls.
No external inference endpoint, user settings or credentials are required.
"""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
from queue import Empty, Queue
import shutil
import subprocess
import sys
import tempfile
from threading import Event, Thread
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HOOKS = Path(__file__).resolve().parents[1] / "src-tauri" / "src" / "official_aux"
HOOK_FLAG = "--grok-app-native-media-hook"
TASK_CASES = ("parallel", "cancel")
CASES = ("allow", "deny", "timeout", "resume") + TASK_CASES


class Resume:
    first = "Remember the local fixture apricot."
    answer = "Recorded the local fixture, confirmation saffron."
    follow_up = "What were the fixture and confirmation?"

    def __init__(self):
        self.messages = []

    def respond(self, request):
        self.messages = request["messages"]
        return [], self.answer

    def verify(self):
        # Require distinct, ordered model messages. Replaying a journal as a
        # single user prompt or starting an empty session cannot pass.
        messages = iter(self.messages)
        for role, text in (("user", self.first), ("assistant", self.answer), ("user", self.follow_up)):
            if not any(m["role"] == role and text in str(m["content"]) for m in messages):
                raise RuntimeError(f"Model request lacks the expected {role} message after load")


def link_session_store(home, store, sandbox):
    base = home / ("agent-host" if sandbox == "off" else f"daemon/run/{sandbox}")
    base.mkdir(parents=True)
    grants = []
    for name in ("sessions", "session-writers", "session-leases"):
        target = store / name
        target.mkdir(parents=True, exist_ok=True)
        grants.append(str(target))
        link = base / name
        if os.name == "nt":
            subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(link), str(target)],
                           capture_output=True, check=True, timeout=10)
        else:
            link.symlink_to(target, target_is_directory=True)
    if sandbox != "off":
        (home / "sandbox.toml").write_text(
            f'[profiles.{sandbox}]\nextends = "workspace"\nread_write = {json.dumps(grants)}\n',
            encoding="utf-8")


class Tasks:
    """Hold both child model requests open to prove overlap without sleeps."""

    def __init__(self, inbox, cancel):
        self.inbox = inbox
        self.cancel = cancel
        self.release = Event()
        self.inflight = set()
        self.spawned = set()
        self.task_ids = {}
        self.finished = {}
        self.messages = {}

    def respond(self, request):
        last = request["messages"][-1]
        query = str(last["content"]) if last["role"] == "user" else ""
        if "Local integration test" in query:
            return [(f"task_{i}", "Task", {
                "description": f"测试子任务{i}", "prompt": f"Worker #{i}", "model": "localtest",
                "run_in_background": False, "subagent_type": "generalPurpose",
            }) for i in range(2)], None
        for i in range(2):
            if f"Worker #{i}" in query:
                self.inbox.put(i)
                if not self.release.wait(30) or self.cancel:
                    return [], None
                return [], f"Child {i} done"
        return [], "Parent ready"

    def observe(self, sid, params, update):
        kind = update.get("sessionUpdate")
        session = params.get("sessionId")
        if kind in ("subagent_spawned", "subagent_finished"):
            child = update["child_session_id"]
            if session != sid or child == sid or child != update["subagent_id"]:
                raise RuntimeError("Incorrect parent/child routing")
            if kind == "subagent_spawned":
                if (child in self.spawned or update["parent_session_id"] != sid
                        or update["model"] != "localtest"):
                    raise RuntimeError("Unexpected subagent spawn")
                self.spawned.add(child)
            else:
                if child not in self.spawned or child in self.finished:
                    raise RuntimeError("Missing spawn or duplicate subagent result")
                self.finished[child] = update["status"]
        if kind == "user_message_chunk" and session != sid:
            self.task_ids[update["_meta"]["taskCallId"]] = session
        if kind == "agent_message_chunk":
            self.messages[session] = self.messages.get(session, "") + update["content"]["text"]

    def verify(self, sid, terminal, result, permissions):
        cancelled = self.cancel
        ids = {"task_0", "task_1"}
        if permissions != ids or self.inflight != {0, 1} or len(self.spawned) != 2:
            raise RuntimeError("Two approved concurrent child requests required")
        if set(self.task_ids) != ids or set(self.task_ids.values()) != self.spawned:
            raise RuntimeError("Child session/task IDs did not match")
        expected = "cancelled" if cancelled else "completed"
        if self.finished != dict.fromkeys(self.spawned, expected):
            raise RuntimeError(f"Unexpected child results {self.finished}")
        if result["stopReason"] != ("cancelled" if cancelled else "end_turn"):
            raise RuntimeError("Unexpected parent stop reason")
        # On cancellation 2.0.25 emits subagent_finished without a final Task update.
        if cancelled:
            if self.messages or "completed" in terminal.values():
                raise RuntimeError("Cancelled tasks produced output")
        else:
            expected_text = {self.task_ids[f"task_{i}"]: f"Child {i} done" for i in range(2)}
            expected_text[sid] = "Parent ready"
            if self.messages != expected_text or terminal != dict.fromkeys(ids, "completed"):
                raise RuntimeError("Subagent output leaked across sessions")


def relay(project, responder):
    """A scripted Chat Completions SSE stream. The CLI executes every tool."""
    target = str(project / "test.txt")
    calls = [
        ("Read", {"path": str(project / "MEMORY.md")}),
        ("Read", {"path": target}),
        ("Write", {"path": target, "contents": "AFTER"}),
        ("Read", {"path": target}),
    ]

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def handle_one_request(self):
            # A cancelled CLI may close an unused preconnected socket on
            # Windows. Resets after a request has started must stay visible.
            try:
                super().handle_one_request()
            except ConnectionResetError:
                if hasattr(self, "raw_requestline"):
                    raise
                self.close_connection = True

        def do_POST(self):
            if not self.path.endswith("/chat/completions"):
                self.send_error(404)
                return
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            tools = {t["function"]["name"] for t in request.get("tools", [])}
            # Session title and other background prompts aren't part of this turn.
            index = self.server.step if {"Read", "Write"} <= tools else len(calls)
            frames = []
            delays = {}

            def frame(delta, reason=None):
                chunk = {
                    "id": f"chatcmpl-{index}",
                    "object": "chat.completion.chunk",
                    "created": int(time.time()),
                    "model": request["model"],
                    "choices": [{"index": 0, "delta": delta, "finish_reason": reason}],
                }
                frames.append(f"data: {json.dumps(chunk)}\n\n")

            frame({"role": "assistant"})
            actions, content = [], "Local test complete."
            if responder and {"Read", "Write"} <= tools:
                actions, content = responder.respond(request)
            elif not responder and index < len(calls):
                actions = [(f"call_{index}", *calls[index])]
                self.server.step += 1
            for i, (call_id, name, arguments) in enumerate(actions):
                frame({"tool_calls": [{
                    "index": i, "id": call_id, "type": "function",
                    "function": {"name": name, "arguments": json.dumps(arguments)},
                }]})
            if actions:
                frame({}, "tool_calls")
            elif content:
                # Desktop stress fixtures opt in. Other ACP fixtures retain
                # their original single-write timing and cancellation behavior.
                chunker = getattr(responder, "stream_chunks", None)
                if chunker and {"Read", "Write"} <= tools:
                    for text, delay in chunker(content):
                        frame({"content": text})
                        delays[len(frames) - 1] = delay
                else:
                    frame({"content": content})
                frame({}, "stop")
            else:
                return  # A cancelled child request gets no model response.
            body = ("".join(frames) + "data: [DONE]\n\n").encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if not any(delays.values()):
                self.wfile.write(body)
                return
            for i, event in enumerate(frames):
                self.wfile.write(event.encode())
                self.wfile.flush()
                if delays.get(i):
                    time.sleep(delays[i])
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.step = 0
    return server


def fixture(root, port, slow, app, sandbox=None):
    home = root / "grok"
    hooks = home / "hooks"
    hooks.mkdir(parents=True)
    (home / "config.toml").write_text(f"""
[models]
default = "localtest"
[model.localtest]
model = "local-test"
base_url = "http://127.0.0.1:{port}/v1"
name = "Local test"
api_backend = "chat_completions"
api_key = "local-placeholder"
[compat.claude]
hooks = false
[compat.cursor]
hooks = false
""", encoding="utf-8")

    if sandbox:
        link_session_store(home, root.parent / "store", sandbox)
        return isolated_env(root, home)

    guard = hooks / "grok-app-block-native-imagine.py"
    commands = [{"type": "command", "timeout": 2, "failClosed": False}]
    if app:
        commands[0].update(command=app, args=[HOOK_FLAG])
    else:
        shutil.copyfile(HOOKS / "native_media_hook.py", guard)
        guard.chmod(0o700)
        commands[0].update(command=guard.name)
    if slow:
        commands.append({"type": "command", "command": sys.executable,
                         "args": ["-I", "-S", "-c", "import time; time.sleep(10)"], "timeout": 1})
    doc = {"hooks": {"PreToolUse": [{
        "matcher": "^(image_gen|image_edit|image_to_video|reference_to_video|read_file|Read|NotebookRead|hashline_read)$",
        "hooks": commands,
    }]}}
    guard.with_suffix(".json").write_text(json.dumps(doc), encoding="utf-8")
    return isolated_env(root, home)


def isolated_env(root, home):
    env = {key: os.environ[key] for key in
           ("PATH", "SystemRoot", "ComSpec", "PATHEXT", "LANG") if key in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR", "TEMP", "TMP"):
        env[key] = str(root)
    env.update(GROK_HOME=str(home), GROK_CLAUDE_MCPS_ENABLED="false",
               GROK_CURSOR_MCPS_ENABLED="false", NO_PROXY="127.0.0.1,localhost",
               HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1")
    return env


def check_pipe(app):
    # Never close stdin until the child has exited. communicate(input=...) would
    # hide EOF hangs. The launcher must return within its production deadline.
    samples = [
        (b'{"toolName":"read_file","toolInput":{"target_file":"MEMORY.md"}}', False),
        (b'{"tool_name":"Read","tool_input":{"path":"image.PNG"}}', True),
        (b'{"toolName":"image_gen"}', True),
        (b'{"toolName":"official-aux__image_gen"}', False),
        (b'{"toolName":', False),
        (b'', False),
    ]
    with tempfile.TemporaryDirectory(prefix="grok hook ") as directory:
        root = Path(directory)
        env = isolated_env(root, root / "grok")
        if sys.platform == "darwin":
            # macOS uses a Python hook in production. Measure the first
            # launch of the desktop binary apart from the open-stdin tests.
            start = time.monotonic()
            cold = subprocess.run([app, HOOK_FLAG], env=env, cwd=root, check=True,
                                  input=b'{"toolName":"image_edit"}', stdout=subprocess.PIPE, timeout=10)
            if json.loads(cold.stdout).get("decision") != "deny":
                raise RuntimeError("Bad closed-pipe hook decision")
            print(f"macOS closed-pipe desktop launch: {time.monotonic() - start:.3f}s")
        for data, deny in samples:
            with subprocess.Popen([app, HOOK_FLAG], env=env, cwd=root, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
                try:
                    child.stdin.write(data)
                    child.stdin.flush()
                    child.wait(timeout=2)
                finally:
                    if child.poll() is None:
                        child.kill()
                output = child.stdout.read()
                valid = json.loads(output).get("decision") == "deny" if deny else not output
                if child.returncode or not valid:
                    raise RuntimeError(f"Bad native hook decision for {data!r}")
    print(f"PASS pipe — {len(samples)} native calls completed with stdin held open")


def exercise(process, project, case, inbox, tasks, resume_id=None):
    terminal = {}
    hooks_ok = timed_out = 0
    permissions = set()

    def pump():
        for line in process.stdout:
            inbox.put(line)
        inbox.put(None)

    Thread(target=pump, daemon=True).start()

    def send(**packet):
        packet["jsonrpc"] = "2.0"
        process.stdin.write((json.dumps(packet) + "\n").encode())
        process.stdin.flush()

    def call(number, method, **params):
        nonlocal hooks_ok, timed_out
        send(id=number, method=method, params=params)
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            try:
                line = inbox.get(timeout=max(0.01, deadline - time.monotonic()))
            except Empty:
                break
            if line is None:
                raise RuntimeError(f"{method}: CLI exited early")
            if isinstance(line, int):
                # The HTTP threads cannot finish until both children are in flight.
                if line in tasks.inflight:
                    raise RuntimeError("Duplicate child model request")
                tasks.inflight.add(line)
                if len(tasks.inflight) == 2:
                    if tasks.cancel:
                        send(method="session/cancel", params={"sessionId": sid})
                    else:
                        tasks.release.set()
                continue
            message = json.loads(line)
            if message.get("method") == "session/request_permission":
                request = message["params"]
                tool = request["toolCall"]
                call_id = tool.get("toolCallId")
                if tasks:
                    metadata = tool.get("_meta", {}).get("x.ai/tool", {})
                    allowed = call_id in ("task_0", "task_1") and metadata.get("name") == "spawn_subagent"
                else:
                    allowed = call_id == "call_2" and tool.get("kind") == "edit"
                if case == "resume" or not allowed or call_id in permissions:
                    raise RuntimeError("Unexpected permission request")
                permissions.add(call_id)
                choice = "reject_once" if case == "deny" else "allow_once"
                option = next(o for o in request["options"] if o["kind"] == choice)
                send(id=message["id"], result={"outcome": {
                    "outcome": "selected", "optionId": option["optionId"],
                }})
                continue
            update = message.get("params", {}).get("update", {})
            if tasks and number >= 4 and update:
                tasks.observe(sid, message["params"], update)
            if update.get("sessionUpdate") == "hook_execution":
                runs = update["runs"]
                hooks_ok += runs[0]["status"]["status"] == "success"
                timed_out += sum(bool(run["status"].get("timed_out")) for run in runs)
            if update.get("sessionUpdate") == "tool_call_update" and update.get("status"):
                terminal[update["toolCallId"]] = update["status"]
            if message.get("id") == number:
                if "error" in message:
                    raise RuntimeError(f"{method}: ACP error {message['error'].get('code')}")
                return message["result"]
        raise TimeoutError(f"{method} timed out")

    call(1, "initialize", protocolVersion=1, clientCapabilities={},
         clientInfo={"name": "grok-app", "version": "test"})
    if resume_id:
        loaded = call(2, "session/load", sessionId=resume_id, cwd=str(project),
                      mcpServers=[], _meta={"noReplay": True})
        sid = loaded.get("sessionId", resume_id)
        if sid != resume_id:
            raise RuntimeError("session/load changed the session ID")
    else:
        sid = call(2, "session/new", cwd=str(project), mcpServers=[])["sessionId"]
    call(3, "session/set_model", sessionId=sid, modelId="localtest")
    question = "Local integration test"
    if case == "resume":
        question = Resume.follow_up if resume_id else Resume.first
    result = call(4, "session/prompt", sessionId=sid,
                  prompt=[{"type": "text", "text": question}])
    if case == "resume":
        returned_id = result.get("_meta", {}).get("sessionId", sid)
        if not sid or result["stopReason"] != "end_turn" or returned_id != sid:
            raise RuntimeError("Unexpected session identity or stop reason")
        return sid
    if tasks:
        tasks.verify(sid, terminal, result, permissions)
        if tasks.cancel:
            tasks.release.set()
            resumed = call(5, "session/prompt", sessionId=sid,
                           prompt=[{"type": "text", "text": "Check recovery"}])
            if resumed["stopReason"] != "end_turn" or tasks.messages != {sid: "Parent ready"}:
                raise RuntimeError("Parent did not recover after cancellation")
        print(f"PASS {case} — 2 concurrent children, terminal events and parent verified")
        return
    denied = case == "deny"
    reads = 2 if denied else 3
    expected = {"call_0": "completed", "call_1": "completed",
                "call_2": "failed" if denied else "completed"}
    if not denied:
        expected["call_3"] = "completed"
    if terminal != expected or permissions != {"call_2"}:
        raise RuntimeError(f"Unexpected tool results {terminal} or permissions {permissions}")
    if hooks_ok != reads or timed_out != (reads if case == "timeout" else 0):
        raise RuntimeError(f"Unexpected hook results {hooks_ok} successes, {timed_out} timeouts")
    if result["stopReason"] != ("cancelled" if denied else "end_turn"):
        raise RuntimeError("Unexpected stop reason")
    if (project / "test.txt").read_text(encoding="utf-8").strip() != ("BEFORE" if denied else "AFTER"):
        raise RuntimeError("File contents disagree with permission outcome")
    print(f"PASS {case} — {reads} reads, {timed_out} timeouts, disk verified")


@contextmanager
def agent_process(args, project, env, graceful):
    with subprocess.Popen(args, cwd=project, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        try:
            yield child
        finally:
            if graceful:
                child.stdin.close()  # Let the CLI flush the session and release writer locks.
            else:
                child.terminate()
            try:
                child.wait(5)
            except subprocess.TimeoutExpired:
                child.kill()
                if graceful:
                    raise
        if graceful and child.returncode:
            raise RuntimeError(f"CLI exited with status {child.returncode}")


def run(cli, case, app, sandbox=None):
    with tempfile.TemporaryDirectory(prefix="grok acp ") as directory:
        root = Path(directory)
        project = root / "project"
        project.mkdir()
        (project / "MEMORY.md").write_text("PROJECT", encoding="utf-8")
        (project / "test.txt").write_text("BEFORE", encoding="utf-8")
        inbox = Queue()
        tasks = Tasks(inbox, case == "cancel") if case in TASK_CASES else None
        resume = Resume() if case == "resume" else None
        with relay(project, tasks or resume) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            try:
                args = [cli, "--no-auto-update", "--trust", "--permission-mode", "default"]
                # Match SandboxSpawnSpec, which omits the flag for the off profile.
                if sandbox and sandbox != "off":
                    args += ["--sandbox", sandbox]
                args += ["agent", "--no-leader", "--model", "localtest", "stdio"]
                sid = None
                for _ in range(2 if resume else 1):
                    # Delete the old home before loading in the next process.
                    with tempfile.TemporaryDirectory(dir=root) as private:
                        env = fixture(Path(private), server.server_port, case == "timeout", app, sandbox)
                        with agent_process(args, project, env, graceful=bool(resume)) as child:
                            sid = exercise(child, project, case, Queue() if resume else inbox, tasks, sid)
                if resume:
                    resume.verify()
                    print(f"PASS resume ({sandbox}) — same ID, prior turn and follow-up verified")
            finally:
                if tasks:
                    tasks.release.set()
                server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", default="grok", help="Grok Build 2 executable")
    parser.add_argument("--app", help="Freshly built Grok App binary (for the native media hook)")
    parser.add_argument("--case", choices=CASES + ("pipe",), help="Run just one case")
    args = parser.parse_args()
    app = os.path.abspath(args.app) if args.app else None
    if app and not os.path.isfile(app):
        parser.error("Grok App binary not found")
    if not app and ((os.name == "nt" and args.case != "resume") or args.case == "pipe"):
        parser.error("--app is required for the native media hook")
    if app and args.case in (None, "pipe"):
        check_pipe(app)
        if args.case == "pipe":
            sys.exit(0)
    executable = shutil.which(args.cli)
    if not executable:
        parser.error("Grok Build CLI not found")
    for scenario in ([args.case] if args.case else CASES):
        profiles = ("grok_app_sealed_workspace", "off") if scenario == "resume" else (None,)
        for profile in profiles:
            run(os.path.abspath(executable), scenario, app, profile)
