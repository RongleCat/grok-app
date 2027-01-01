"""Offline checks for the desktop runtime sampler and project writes."""

import contextlib
from concurrent.futures import ThreadPoolExecutor
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import urllib.error

runtime = runpy.run_path(str(Path(__file__).with_name("test-desktop-runtime.py")))
summarize = runtime["summarize"]


class RuntimeCleanupTest(unittest.TestCase):
    def test_private_job_is_reaped_even_when_the_desktop_has_already_exited(self):
        child, finish = Mock(), Mock()
        child.poll.return_value = 0
        with patch("subprocess.run") as task:
            runtime["stop_runtime"](child, finish)
            finish.assert_called_once_with()
            child.wait.assert_called_once_with(timeout=8)
            task.assert_not_called()
            with self.assertRaises(OSError):
                runtime["stop_runtime"](child, Mock(side_effect=OSError("job failure")))
            task.assert_not_called()

    @unittest.skipUnless(os.name == "nt", "Windows job object")
    def test_windows_job_releases_a_helper_after_its_parent_has_exited(self):
        # Synchronize on stdin so the parent cannot exit before assignment.
        # The helper inherits a real Windows working-directory lock.
        root = Path(tempfile.mkdtemp(prefix="desktop-job-"))
        script = ("import subprocess,sys; sys.stdin.readline(); "
                  "subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'], "
                  "stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)")
        try:
            with subprocess.Popen([sys.executable, "-c", script], cwd=root, stdin=subprocess.PIPE) as child:
                job = None
                try:
                    job = runtime["runtime_job"](child)
                    child.communicate(b"go\n", timeout=10)
                    self.assertEqual(child.returncode, 0)
                    with self.assertRaises(PermissionError):
                        root.rmdir()
                finally:
                    runtime["stop_runtime"](child, job)
        finally:
            runtime["cleanup_runtime"](root)
        self.assertFalse(root.exists())

    def test_stop_runtime_targets_only_the_live_windows_host_tree(self):
        stop = runtime["stop_runtime"]
        windows = SimpleNamespace(name="nt", path=os.path, environ={"SystemRoot": "test-windows"})
        child = Mock(pid=4123)
        child.poll.side_effect = [None, 1, 1]
        with patch.dict(stop.__globals__, os=windows), patch("subprocess.run") as task:
            stop(child)
            stop(child)  # An exited PID must never be targeted again.
        task.assert_called_once()
        self.assertEqual(task.call_args.args[0], [
            os.path.join("test-windows", "System32", "taskkill.exe"), "/PID", "4123", "/T", "/F",
        ])
        child.terminate.assert_not_called()

        child = Mock(pid=4124)
        child.poll.return_value = None
        with patch.dict(stop.__globals__, os=windows), patch(
                "subprocess.run", side_effect=subprocess.TimeoutExpired("taskkill.exe", 15)):
            with self.assertRaises(subprocess.TimeoutExpired):
                stop(child)
        child.terminate.assert_called_once()
        child.wait.assert_called_once_with(timeout=8)

    def test_recovery_keeps_inherited_cwd_outside_profile_and_cleans_up_on_failure(self):
        recovery = runpy.run_path(str(Path(__file__).with_name("test-webview-recovery.py")))
        run = recovery["run"]
        stop = Mock()
        job = Mock()
        server = Mock()
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "disposable"
            env = {"WEBVIEW2_USER_DATA_FOLDER": str(root / "WebView2")}
            relay = Mock(return_value=contextlib.nullcontext(server))
            fail = Mock(side_effect=RuntimeError("simulated failed check"))
            with patch.dict(run.__globals__, exercise=fail), patch("subprocess.Popen") as launch, \
                    patch.dict(recovery["runtime"], prepare=Mock(return_value=env), stop_runtime=stop,
                               runtime_job=job), \
                    patch.dict(recovery["runtime"]["HARNESS"], relay=relay):
                with self.assertRaisesRegex(RuntimeError, "simulated failed check"):
                    run(Mock(app="desktop", cli="cli"), root)
            self.assertEqual(launch.call_args.kwargs["cwd"], Path(temp))
            self.assertEqual(fail.call_args.args[3], root / "app/workspaces/general")
            self.assertEqual(fail.call_args.args[5], root / "WebView2")
            child = launch.return_value.__enter__.return_value
            job.assert_called_once_with(child)
            stop.assert_called_once_with(child, job.return_value)
            server.shutdown.assert_called_once()

    def test_windows_directory_locks_retry_only_for_a_bounded_time(self):
        def windows_error(code):
            error = OSError("directory busy")
            error.winerror = code
            return error

        with tempfile.TemporaryDirectory() as parent, patch("time.sleep"):
            root = Path(parent)
            with patch("shutil.rmtree", side_effect=[
                    windows_error(32), windows_error(33), windows_error(145), None]) as remove:
                runtime["cleanup_runtime"](root)
                self.assertEqual(remove.call_count, 4)
            for code, count in [(32, 20), (87, 1)]:
                with patch("shutil.rmtree", side_effect=windows_error(code)) as remove:
                    with self.assertRaises(OSError):
                        runtime["cleanup_runtime"](root)
                    self.assertEqual(remove.call_count, count)

    def test_webview_lock_removed_during_cleanup(self):
        with tempfile.TemporaryDirectory() as parent:
            root = Path(parent) / "runtime"
            root.mkdir()
            with patch("time.sleep"), patch("shutil.rmtree", side_effect=[
                    FileNotFoundError("lockfile"), PermissionError("busy"), None]) as remove:
                runtime["cleanup_runtime"](root)
                self.assertEqual(remove.call_count, 3)
            with patch("time.sleep"), patch("shutil.rmtree", side_effect=PermissionError("busy")):
                with self.assertRaises(PermissionError):
                    runtime["cleanup_runtime"](root)


class LargeJournalTest(unittest.TestCase):
    def test_second_history_has_an_independent_marker_and_ids(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()):
            app = Path(tmp)
            (app / "sessions/main").mkdir(parents=True)
            index = app / "sessions_index.json"
            index.write_text('[{"id":"main"}]', encoding="utf-8")
            main = runtime["seed_large_history"](app, "main")
            other, standby = runtime["seed_standby"](app)
            self.assertEqual([r["id"] for r in json.loads(index.read_text(encoding="utf-8"))], ["main", other])
            self.assertEqual(len(standby), 8200)
            self.assertEqual(standby[-1]["content"], "Round 0 ready")
            self.assertNotIn("Round 0 ready", main[-1]["content"])
            self.assertTrue({r["id"] for r in main}.isdisjoint(r["id"] for r in standby))
            self.assertEqual(runtime["journal_rows"](app, other), standby)

    def test_switches_visit_both_views_and_require_appends_after_return(self):
        exercise = runtime["exercise"]

        def run(stall):
            model = runtime["RuntimeModel"](Path("project"), large_output=True)
            model.writes_match = Mock(return_value=True)
            rows, transfers, switches = [], [], []
            def call(path="", data=None):
                if not path:
                    return {"status": "idle", "lastAssistantMessage": rows[-1]["content"][:2000]}
                n = int(data["prompt"].split("-")[-1])
                if n > len(rows):
                    rows.append(dict(role="assistant", content=model.build_log(n)))
                    model.turns.append(n)
                    transfers.append((0, 8200) if stall and switches else (1, 2))
                return {"status": "turn_started"}

            inspect = Mock()
            with patch.dict(exercise.__globals__, session_client=lambda *_: call, inspect_transcript=inspect,
                            journal_transfers=lambda *_: transfers, journal_rows=lambda *_: rows,
                            completed_edits=lambda *_: ["__init__.py", "新建 文件.md"]), \
                    patch("time.sleep"), contextlib.redirect_stdout(io.StringIO()):
                exercise(Mock(**{"poll.return_value": None}), None, "sid", None, model, 20,
                         inspect_view=True, switches=switches)
            self.assertEqual([c.args[1] for c in inspect.call_args_list], [1, 10, 0, 10, 20, 0, 20])
            self.assertEqual([n for n, *_ in switches], [10, 20])

        run(False)
        with self.assertRaisesRegex(RuntimeError, "No incremental repair.*20"):
            run(True)

    def test_build_logs_cross_replay_limit_and_only_expose_the_viewport_marker_at_the_end(self):
        model = runtime["RuntimeModel"](Path("workspace"), large_output=True)
        model.step = len(model.actions)
        rows = []
        size = 0
        for turn in range(1, 101):
            actions, text = model.respond({"messages": [{"role": "user", "content": f"Desktop-loop-{turn}"}]})
            self.assertFalse(actions)
            chunks = list(model.stream_chunks(text))
            self.assertGreater(len(chunks), 90)
            self.assertTrue(all(0 < len(s) <= 1024 and delay > 0 for s, delay in chunks))
            self.assertTrue(text.startswith(f"Round {turn} build log"))
            self.assertNotIn(f"Round {turn} ready", text[:-1])
            self.assertTrue(text.endswith(f"Round {turn} ready"))
            size += len(text.encode())
            if turn == 90:
                self.assertGreater(size, 8 * 1024 * 1024)
            rows.append(dict(role="assistant", content="".join(s for s, _ in chunks)))
        self.assertLess(size, 15 * 1024 * 1024)
        model.check_replies(rows)
        rows[90]["content"] = rows[90]["content"].replace("status=passed", "status=failed", 1)
        with self.assertRaisesRegex(RuntimeError, "build log on turn 91"):
            model.check_replies(rows)

    def test_build_logs_require_incremental_reads_after_replay_limit(self):
        with tempfile.TemporaryDirectory() as root, contextlib.redirect_stdout(io.StringIO()):
            app = Path(root)
            stats = app / "journal-stats"
            check = runtime["check_large_output"]
            early = "0 8 0 0 0 12\n" + "1 2 1 1 1 23\n" * 89
            stats.write_text(early + "1 2 1 1 1 34\n", encoding="ascii")
            check(app, 100, 90)
            stats.write_text(early + "1 0\n0 208\n", encoding="ascii")
            with self.assertRaisesRegex(RuntimeError, "after the journal exceeded"):
                check(app, 100, 90)
            stats.write_text("0 100\n" * 90 + "1 2\n", encoding="ascii")
            with self.assertRaisesRegex(RuntimeError, "full-history"):
                check(app, 100, 90)

    def test_requires_preserved_prefix_and_real_appends(self):
        with tempfile.TemporaryDirectory() as root:
            app = Path(root)
            folder = app / "sessions" / "sid"
            folder.mkdir(parents=True)
            seed = runtime["seed_large_history"](app, "sid")
            self.assertGreater(len(seed), 8192)
            self.assertGreater((folder / "messages.json").stat().st_size, 8 * 1024 * 1024)
            stats = app / "journal-stats"
            check = runtime["check_large_history"]
            for bad in ("", "0 8200\n1 0\n", "0 8200\n" * 4 + "1 2\n"):
                stats.write_text(bad, encoding="ascii")
                with self.assertRaisesRegex(RuntimeError, "journal reads"):
                    check(app, "sid", seed, 8)
            stats.write_text("0 8200\n" + "1 2\n" * 7, encoding="ascii")
            check(app, "sid", seed, 8)
            stats.write_text("0 8200 0 0 0 512\n" + "1 2 1 1 1 123\n" * 7, encoding="ascii")
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                check(app, "sid", seed, 8)
            self.assertIn("full=1 appends=7 transferred_rows=8214", output.getvalue())
            self.assertIn("known=7 append_after=7 boundary=7 max_host_read_ms=512", output.getvalue())
            stats.write_text("".join(f"0 {8206 + 2 * n} 0 0 0 920\n" for n in range(2, 17)), encoding="ascii")
            output = io.StringIO()
            with contextlib.redirect_stdout(output), self.assertRaisesRegex(RuntimeError, "journal reads"):
                check(app, "sid", seed, 16)
            self.assertIn("full=15 appends=0 transferred_rows=123360", output.getvalue())
            self.assertIn("known=0 append_after=0 boundary=0 max_host_read_ms=920", output.getvalue())
            seed[0]["content"] = "changed"
            with self.assertRaisesRegex(RuntimeError, "history changed"):
                check(app, "sid", seed, 8)


class ProjectWritesTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.app = self.root / "app"
        self.app.mkdir()
        self.project = self.root / "项目 示例"
        self.project.mkdir()
        (self.project / "__init__.py").write_bytes(b"BEFORE")
        self.model = runtime["RuntimeModel"](self.project, relative=True)
        runtime["prepare"](self.root, self.app, self.root / "cli", "sid", 12345,
                           project=self.project, policy="ask")

    def test_first_turn_error_stops_immediately_and_discloses_only_fixed_markers(self):
        logs = self.app / "logs"
        logs.mkdir()
        (logs / "app.log.1").write_text(
            "INFO session: connect session_open_begin session=sid resume_agent=None\n"
            "WARN session: connect session_open_fail session=sid code=NETWORK_PROVIDER "
            "error=initialize: rpc timeout on initialize (id=1) after 45s; stderr: PRIVATE\n"
            "INFO session: connect session_open_ok resumed=false session=sid2 agent=PRIVATE\n",
            encoding="utf-8")
        receipt = dict(status="queued", queueItemId="PRIVATE", queuedPrompt="PRIVATE")
        queue = self.app / "session-api-queue.json"
        queue.write_text(json.dumps({"items": [dict(sessionId="sid", itemId="PRIVATE")]}), encoding="utf-8")
        state = dict(status="error", errorCode="NETWORK_PROVIDER", lastAssistantMessage="PRIVATE")
        call = Mock(side_effect=[receipt, state])
        child = Mock()
        child.poll.return_value = None
        exercise = runtime["exercise"]
        with patch.dict(exercise.__globals__, session_client=lambda *_: call), patch("time.sleep"), \
                contextlib.redirect_stdout(io.StringIO()) as out, self.assertRaises(RuntimeError) as caught:
            exercise(child, self.app, "sid", self.project, self.model, 2)
        report = out.getvalue() + str(caught.exception)
        self.assertIn("Turn 1, status error, actions 0, code=NETWORK_PROVIDER", report)
        self.assertIn("stage=queued connect=initialize_timeout", report)
        self.assertRegex(report, r"queued dispatch=\d+\.\ds")
        self.assertRegex(report, r"elapsed=\d+\.\ds")
        self.assertNotIn("PRIVATE", report)
        self.assertEqual(call.call_count, 2)

    def test_local_initialize_timeout_marker_without_phase_prefix(self):
        logs = self.app / "logs"
        logs.mkdir()
        (logs / "app.log.1").write_text(
            "WARN session: connect session_open_fail session=sid code=CONNECT_FAILED "
            "error=rpc timeout on initialize (id=1) after 60s\n",
            encoding="utf-8")
        self.assertEqual(runtime["last_connect_stage"](self.app, "sid"), "initialize_timeout")

    def test_first_turn_stage_tracks_only_this_receipt_and_tolerates_missing_files(self):
        receipt = dict(status="queued", queueItemId="A")
        def stage():
            return runtime["first_turn_stage"](self.app, "sid", receipt, self.model)

        queue = self.app / "session-api-queue.json"
        self.assertEqual(stage(), "unknown")
        for bad in ("{", "null", '{"items": [null]}'):
            queue.write_text(bad, encoding="utf-8")
            self.assertEqual(stage(), "unknown")
        rows = [dict(sessionId="other", itemId="A"), dict(sessionId="sid", itemId="B")]
        queue.write_text(json.dumps({"items": rows}), encoding="utf-8")
        self.assertEqual(stage(), "unknown")
        rows.append(dict(sessionId="sid", itemId="A", authPaused=True))
        queue.write_text(json.dumps({"items": rows}), encoding="utf-8")
        self.assertEqual(stage(), "auth_paused")
        (self.app / "sessions" / "sid" / "messages.json").write_text('[{"role":"user"}]', encoding="utf-8")
        self.assertEqual(stage(), "journaled")
        self.model.turns = [1]
        self.assertEqual(stage(), "model_received")

    def test_journal_failure_stage_does_not_echo_paths_or_os_errors(self):
        classify = runtime["dispatch_failure_kind"]
        self.assertEqual(classify("JOURNAL_WRITE_FAILED: rename into place: PRIVATE"),
                         "journal_rename_into_place")
        self.assertEqual(classify("JOURNAL_WRITE_FAILED: write temp: PRIVATE"), "journal_write_temp")
        self.assertEqual(classify("JOURNAL_WRITE_FAILED: PRIVATE"), "journal_write_failed")
        self.assertEqual(classify("connect failed: PRIVATE"), "connect_failed")
        self.assertEqual(classify("AUTH_FAILED"), "AUTH_FAILED")
        for unsafe in (None, [], "PRIVATE", "AUTH_FAILED: PRIVATE", "PRIVATE: rename into place: "):
            self.assertEqual(classify(unsafe), "unknown")

    def test_error_codes_are_exact_and_http_retries_never_echo_provider_messages(self):
        for unsafe in (None, {}, ["AUTH_FAILED"], "PRIVATE_KEY", "AUTH_FAILED: secret", "AUTH_FAILED\n"):
            self.assertEqual(runtime["agent_code"](unsafe), "unknown")
        api = dict(pid=1, url="http://127.0.0.1:12345", token="PRIVATE")
        (self.app / "session-api.json").write_text(json.dumps(api), encoding="utf-8")

        def error(code, status):
            body = json.dumps(dict(status=status, message="PRIVATE_KEY: detail")).encode()
            return urllib.error.HTTPError(api["url"], code, "PRIVATE", {}, io.BytesIO(body))

        with patch("urllib.request.build_opener") as opener, patch("time.sleep"), \
                contextlib.redirect_stdout(io.StringIO()) as out, self.assertRaises(RuntimeError) as caught:
            send = opener.return_value.open
            send.side_effect = [error(503, "retry_later"), error(400, "error")]
            call = runtime["session_client"](Mock(pid=1), self.app, "sid")
            call("/turns", dict(prompt="PRIVATE", idempotencyKey="PRIVATE"))
        self.assertEqual(send.call_count, 2)
        self.assertIs(send.call_args_list[0].args[0], send.call_args_list[1].args[0])
        self.assertIn("retry_later attempt=1", out.getvalue())
        self.assertIn("Desktop HTTP 400 unknown", str(caught.exception))
        self.assertNotIn("PRIVATE", out.getvalue() + str(caught.exception))

    def test_only_matching_initial_concurrent_receipts_may_be_queued(self):
        model = runtime["ConcurrentModel"](self.project, "sid")
        receipt = dict(status="queued", ok=True, sessionId="sid", queueItemId="q",
                       queuedPrompt="Pair-A-1-check", idempotencyKey="duplicate-1")
        with contextlib.redirect_stdout(io.StringIO()):
            model.check_receipt("A", 1, receipt)
            model.check_receipt("A", 1, dict(receipt, status="turn_started"))
        for changed in [dict(ok=False), dict(sessionId=model.ids["B"]), dict(idempotencyKey="stale"),
                        dict(queuedPrompt="Pair-B-1-check"), dict(queueItemId=None), dict(status="error")]:
            with self.assertRaises(RuntimeError):
                model.check_receipt("A", 1, {**receipt, **changed})
        with self.assertRaises(RuntimeError):
            model.check_receipt("A", 2, dict(receipt, idempotencyKey="duplicate-2",
                                              queuedPrompt="Pair-A-2-check"))

    def test_concurrent_sessions_share_ids_but_require_distinct_readbacks(self):
        model = runtime["ConcurrentModel"](self.project, "sid")
        model.seed(self.app)
        self.assertNotEqual(model.ids["A"], model.ids["B"])
        requests = [{"messages": [{"role": "user", "content": f"Pair-{owner}-1-check"}]}
                    for owner in "AB"]
        with ThreadPoolExecutor(max_workers=2) as pool:
            for kind in ("Read", "Write", "Read"):
                left, right = [actions[0] for actions, _ in pool.map(model.respond, requests)]
                self.assertEqual(left[:2], right[:2])
                self.assertEqual(left[1], kind)
                self.assertNotEqual(left[2]["path"], right[2]["path"])
            for request in requests:
                request["messages"].append({"role": "tool", "content": "SAVED-A-1"})
            good, wrong = [pool.submit(model.respond, request) for request in requests]
            self.assertEqual(good.result()[1], "FINISHED-A-1")
            with self.assertRaisesRegex(RuntimeError, "readback"):
                wrong.result()

    def test_streamed_replies_are_complete_and_ordered(self):
        model = runtime["RuntimeModel"](self.project, stream=True)
        model.turns = [4, 5]
        parts = list(model.stream_chunks(model.rich_reply(5)))
        self.assertEqual(len(parts), 16)
        self.assertTrue(all(delay > 0 for _, delay in parts))
        rows = [dict(role="assistant", content="Round 4 ready"),
                dict(role="assistant", content="".join(part for part, _ in parts))]
        model.check_replies(rows)
        for invalid in [rows[1:], rows[::-1], rows + rows]:
            with self.assertRaises(RuntimeError):
                model.check_replies(invalid)
        rows[1]["content"] = rows[1]["content"][:-4]
        with self.assertRaisesRegex(RuntimeError, "Incomplete"):
            model.check_replies(rows)

    def test_project_uses_shared_home_and_responses(self):
        settings = json.loads((self.app / "settings.json").read_text(encoding="utf-8"))
        self.assertEqual(settings["permissionPolicy"], "ask")
        self.assertEqual(settings["sessionDataMode"], "shared")
        self.assertEqual(settings["sandboxProfile"], "workspace")
        session, = json.loads((self.app / "sessions_index.json").read_text(encoding="utf-8"))
        project, = json.loads((self.app / "projects.json").read_text(encoding="utf-8"))
        self.assertEqual(session["projectId"], project["id"])
        self.assertEqual(project["path"], str(self.project))
        self.assertTrue(project["trusted"])
        profile = (self.app / "agent-home" / "config.toml").read_text(encoding="utf-8")
        self.assertIn('api_backend = "responses"', profile)
        self.assertIn('model = "grok-4.7"', profile)
        self.assertIn('http://127.0.0.1:12345/v1', profile)

    def test_write_requires_the_matching_pending_approval_and_an_unchanged_project(self):
        request = dict(model="grok-4.7", tools=[{"name": "Read"}, {"name": "Write"}], stream=True)
        for i, content in enumerate(("Desktop-loop-1", "PROJECT", "BEFORE")):
            request["input"] = [{"type": "function_call_output", "output": content}
                                if i else {"role": "user", "content": content}]
            body = runtime["responses_stream"](request, self.model).decode()
            events = [json.loads(line[6:]) for line in body.splitlines() if line.startswith("data: ")]
            self.assertEqual([e["sequence_number"] for e in events], list(range(len(events))))
            item, = events[-1]["response"]["output"]
            self.assertEqual(item["name"], "Write" if i == 2 else "Read")
            self.assertEqual(json.loads(item["arguments"])["path"], "__init__.py" if i else "MEMORY.md")

        def check(call_id):
            lease = dict(sessionId="sid", phase="permission_prompt", permissionPending=True,
                         pendingTool={"toolCallId": call_id})
            path = self.app / "sessions" / "sid" / "turn_lease.json"
            path.write_text(json.dumps(lease), encoding="utf-8")
            runtime["check_pending_write"](self.app, "sid", self.project, self.model)

        check(item["call_id"])
        with self.assertRaisesRegex(RuntimeError, "first project Write"):
            check("wrong-call")
        (self.project / "__init__.py").write_bytes(b"AFTER")
        with self.assertRaisesRegex(RuntimeError, "changed disk"):
            check(item["call_id"])

    def test_second_prompt_reuses_ids_and_requires_both_readbacks_and_disk(self):
        def prompt(turn, results):
            actions, _ = self.model.respond({"messages": [{"role": "user", "content": f"Desktop-loop-{turn}"}]})
            calls = []
            for result in results:
                (call_id, name, args), = actions
                calls.append((call_id, name, args["path"]))
                actions, _ = self.model.respond({"messages": [{"role": "tool", "content": result}]})
            self.assertEqual(actions, [])
            return calls

        first = prompt(1, ["PROJECT", "BEFORE", "ok", "AFTER", "ok", "CREATED"])
        self.assertEqual(first[2:4], [("call_3", "Write", "__init__.py"), ("call_4", "Read", "__init__.py")])
        (self.project / "__init__.py").write_bytes(b"AFTER")
        (self.project / "新建 文件.md").write_bytes(b"CREATED")
        self.assertTrue(self.model.writes_match(self.project))
        second = prompt(2, ["ok", "SECOND"])
        self.assertEqual(second, [("call_3", "Write", "复用 编号.txt"), ("call_4", "Read", "复用 编号.txt")])
        (self.project / "复用 编号.txt").write_bytes(b"WRONG")
        self.assertFalse(self.model.writes_match(self.project))
        (self.project / "复用 编号.txt").write_bytes(b"SECOND")
        self.assertTrue(self.model.writes_match(self.project))
        self.model.readbacks[-1] = False
        self.assertFalse(self.model.writes_match(self.project))

    def test_journal_requires_distinct_ids_and_paths_in_the_correct_turn(self):
        def pair(turn, call, path):
            return [dict(role="tool", id=f"tool-call_{call + n}::turn:{turn}",
                         content=f"tool_step|completed|{kind}|label\ninput:{path}")
                    for n, kind in enumerate(("write", "read_file"))]

        first = [dict(role="user", id="1", content="Desktop-loop-1"),
                 *pair(1, 3, "__init__.py"), *pair(1, 5, "新建 文件.md")]
        second = [dict(role="user", id="2", content="Desktop-loop-2"), *pair(2, 3, "复用 编号.txt")]
        check = runtime["check_project_journal"]
        check(first + second)
        for broken in (
            first + second[:1],  # old deduplication dropped turn two
            first + second[1:] + second[:1],  # correct files under the wrong prompt
            first + second[:1] + pair(1, 3, "复用 编号.txt"),  # ID collision
            first + second[:1] + pair(2, 3, "__init__.py"),  # stale path
            first + second + second[1:],  # duplicate completion
        ):
            with self.subTest(rows=broken), self.assertRaises(RuntimeError):
                check(broken)

    def test_general_workspace_is_not_the_project(self):
        general = self.app / "workspaces" / "general"
        general.mkdir(parents=True)
        (general / "新建 文件.md").write_bytes(b"CREATED")
        with self.assertRaisesRegex(RuntimeError, "fallback directory"):
            runtime["check_project_location"](self.root, self.app)


class DesktopRuntimeTest(unittest.TestCase):
    def test_only_one_streamed_turn_in_windows_viewport_tests_is_extended(self):
        select = runtime["focus_test_turn"]
        for args in (("posix", True, True, 350), ("nt", False, True, 350),
                     ("nt", True, False, 350), ("nt", True, True, 9)):
            self.assertIsNone(select(*args))
        self.assertEqual(select("nt", True, True, 10), 5)
        turn = select("nt", True, True, 350)
        self.assertEqual(turn, 175)
        model = runtime["RuntimeModel"](Path("."), stream=True, focus_turn=turn)
        for n in [5, turn, 350]:
            reply = model.rich_reply(n)
            parts = list(model.stream_chunks(reply))
            self.assertEqual(len(parts), 16)
            self.assertEqual("".join(text for text, _ in parts), reply)
            elapsed = sum(delay for _, delay in parts)
            self.assertTrue(30 < elapsed < 60 if n == turn else elapsed < 1)

    def test_window_sample_needs_a_fresh_sequence_and_a_real_memory_level(self):
        with tempfile.TemporaryDirectory() as tmp, patch("time.sleep"):
            app = Path(tmp)
            with patch.object(Path, "read_text", side_effect=[
                    "[1,0,1,1,0]", "[2,false,1,1,0]", "[2,0,1,1,0]"]):
                self.assertEqual(runtime["window_sample"](app, 175, 2, 1), (0, 1, 1, 0))
            self.assertEqual(json.loads((app / "focus-request.json").read_text()), [2, 1, 175])
            (app / "focus-result.json").write_text("[3,1,0,-1,0]")
            with self.assertRaisesRegex(RuntimeError, "unavailable"):
                runtime["window_sample"](app, 175, 3, 0)

    def test_focus_requires_real_transitions_with_live_background_and_visible_foreground_progress(self):
        check = runtime["check_focus_stream"]

        def simulate(fault=None):
            now = 0
            commands = []

            def probe(app, turn, seq, action):
                nonlocal now
                now += 1
                self.assertEqual(seq, now)
                if action:
                    commands.append(action)
                if commands == [2]:
                    return 1, 0, 0, 10
                if commands == [2, 1]:
                    low = now >= 12 and fault != "no_low"
                    if fault == "early":
                        low = now >= 3
                    return int(fault == "focused"), 1, int(low), 0
                return 1, 0, int(fault == "still_low"), 20 if fault == "frozen" else now * 2

            def call():
                length = 12 if fault == "stalled" else now
                status = "error" if fault == "failed" and now == 12 else "running"
                return dict(status=status, lastAssistantMessage="Round 175 ready PRIVATE" + "." * length)

            with patch.dict(check.__globals__, window_sample=probe), patch("time.monotonic", lambda: now), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                check(None, 175, call)
            self.assertNotIn("PRIVATE", output.getvalue())
            self.assertEqual(commands, [2, 1, 2])

        simulate()
        for fault in ("no_low", "early", "focused", "still_low", "frozen", "stalled", "failed"):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as caught:
                simulate(fault)
            self.assertNotIn("PRIVATE", str(caught.exception))

    def test_viewport_requires_one_visible_current_reply_and_bounded_long_chats(self):
        check = runtime["check_viewport"]
        self.assertTrue(check([1, 1, 1, 2, 42, 0, 0], 1))
        self.assertTrue(check([350, 1, 1, 14, 432, 1, 0], 350))
        for invalid in (None, [], [349, 1, 1, 14, 432, 1, 0], [350, 2, 1, 14, 432, 1, 0],
                        [350, 1, 0, 14, 432, 1, 0], [350, 1, 1, 14, 432, 0, 0],
                        [350, 1, 1, 700, 5021, 1, 0]):
            self.assertFalse(check(invalid, 350))

    def test_main_recovery_fails_even_with_a_continuous_browser(self):
        check = runtime["check_no_webview_recovery"]
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()):
            app = Path(tmp)
            folder = app / "logs"
            folder.mkdir()
            with self.assertRaisesRegex(RuntimeError, "Missing desktop logs"):
                check(app)
            prefix = "2026-12-01  WARN grok_app::logging: webview_recovery: label="
            (folder / "app.log.1").write_text(prefix + "other kind=render_process_unresponsive action=reload\n"
                                               + prefix + "main kind=other action=log_only\n", encoding="utf-8")
            check(app)
            for kind in ("render_process_unresponsive", "render_process_exited", "browser_process_exited"):
                (folder / "app.log.2").write_text(prefix + f"main kind={kind} action=reload PRIVATE\n", encoding="utf-8")
                with self.assertRaisesRegex(RuntimeError, kind) as error:
                    check(app)
                self.assertNotIn("PRIVATE", str(error.exception))

    def summarize_browsers(self, browsers, *, expected=None, version="155", limit=None, switches=None):
        rows = ["Sample,Role,PID,PrivateBytes,FileVersion,StartUtc,SampleUtc"]
        for index, instances in enumerate(browsers, start=1):
            rows += [f"{index},app,1,4096,0.2.54,start", f"{index},renderer,2,4096,155,start"]
            for pid, created, mib in instances:
                rows.append(f"{index},browser,{pid},{mib * 1048576},{version},{created},T{index}")
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()) as output:
            root = Path(tmp)
            (root / "grok-wv2-test.csv").write_text("\n".join(rows), encoding="utf-8-sig")
            summarize(root, expected, browser_limit_mib=limit, switches=switches)
            return output.getvalue()

    def test_sidebar_sample_compares_the_same_browser_before_after_and_idle(self):
        samples = [[(42, "a", mib)] for mib in [80, 220, 150, 90]]
        summary = self.summarize_browsers(samples, switches=[(10, "T1.5", "T2.5")])
        self.assertIn("before=80.0 returned=150.0", summary)
        self.assertIn("final idle=90.0", summary)
        with self.assertRaisesRegex(RuntimeError, "bracketing"):
            self.summarize_browsers(samples, switches=[(10, "T2", "T5")])

    def test_large_output_checks_the_peak_of_each_browser_even_if_memory_drops(self):
        samples = [[(42, "a", 80)], [(42, "a", 1024)], [(42, "a", 90)]]
        with self.assertRaisesRegex(RuntimeError, "1024 MiB test limit"):
            self.summarize_browsers(samples, limit=1024)
        self.summarize_browsers([[(42, "a", 650), (43, "b", 700)]] * 2, limit=1024)

    def test_fixed_version_needs_a_live_match(self):
        samples = [[(42, "a", 80)], [(42, "a", 81)]]
        self.summarize_browsers(samples, expected="155")
        for observed in ("", "158"):
            with self.subTest(version=observed), self.assertRaisesRegex(RuntimeError, "Expected WebView2"):
                self.summarize_browsers(samples, expected="155", version=observed)

    def test_new_browser_or_reused_pid_cannot_hide_recovery(self):
        for next_pid in (42, 43):
            with self.subTest(pid=next_pid), self.assertRaisesRegex(RuntimeError, "browser process"):
                self.summarize_browsers([[(42, "a", 3800)], [(next_pid, "b", 80)]])

    def test_concurrent_browsers_have_separate_curves(self):
        summary = self.summarize_browsers([
            [(42, "a", 100), (43, "b", 300)],
            [(42, "a", 101), (43, "b", 301)],
        ])
        self.assertIn("100.0,101.0", summary)
        self.assertIn("300.0,301.0", summary)
        self.assertNotIn("400.0,402.0", summary)

    def test_only_one_browser_sample_is_inconclusive(self):
        with self.assertRaisesRegex(RuntimeError, "Missing live samples for browser"):
            self.summarize_browsers([[], [(42, "a", 1)]])


if __name__ == "__main__":
    unittest.main()
