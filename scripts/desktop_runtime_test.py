"""Offline checks for the desktop runtime sampler and project writes."""

import contextlib
from concurrent.futures import ThreadPoolExecutor
import io
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

runtime = runpy.run_path(str(Path(__file__).with_name("test-desktop-runtime.py")))
summarize = runtime["summarize"]


class RuntimeCleanupTest(unittest.TestCase):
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
    def test_viewport_requires_one_visible_current_reply_and_bounded_long_chats(self):
        check = runtime["check_viewport"]
        self.assertTrue(check([1, 1, 1, 2, 42, 0, 0], 1))
        self.assertTrue(check([350, 1, 1, 14, 432, 1, 0], 350))
        for invalid in (None, [], [349, 1, 1, 14, 432, 1, 0], [350, 2, 1, 14, 432, 1, 0],
                        [350, 1, 0, 14, 432, 1, 0], [350, 1, 1, 14, 432, 0, 0],
                        [350, 1, 1, 700, 5021, 1, 0]):
            self.assertFalse(check(invalid, 350))

    def summarize_browsers(self, browsers, *, expected=None, version="155"):
        rows = ["Sample,Role,PID,PrivateBytes,FileVersion,StartUtc"]
        for index, instances in enumerate(browsers, start=1):
            rows += [f"{index},app,1,4096,0.2.54,start", f"{index},renderer,2,4096,155,start"]
            for pid, created, mib in instances:
                rows.append(f"{index},browser,{pid},{mib * 1048576},{version},{created}")
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()) as output:
            root = Path(tmp)
            (root / "grok-wv2-test.csv").write_text("\n".join(rows), encoding="utf-8-sig")
            summarize(root, expected)
            return output.getvalue()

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
