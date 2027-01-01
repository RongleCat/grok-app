"""Offline checks for the desktop runtime sampler's CSV contract."""

import contextlib
import io
from pathlib import Path
import runpy
import tempfile
import unittest

summarize = runpy.run_path(str(Path(__file__).with_name("test-desktop-runtime.py")))["summarize"]


class DesktopRuntimeTest(unittest.TestCase):
    def summarize_browsers(self, browsers):
        rows = ["Sample,Role,PID,PrivateBytes,FileVersion,StartUtc"]
        for index, instances in enumerate(browsers, start=1):
            rows += [f"{index},app,1,4096,0.2.54,start", f"{index},renderer,2,4096,155,start"]
            for pid, created, mib in instances:
                rows.append(f"{index},browser,{pid},{mib * 1048576},155,{created}")
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()) as output:
            root = Path(tmp)
            (root / "grok-wv2-test.csv").write_text("\n".join(rows), encoding="utf-8-sig")
            summarize(root)
            return output.getvalue()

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
