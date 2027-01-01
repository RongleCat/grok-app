"""Two real WebView2 exits on a disposable GitHub-hosted Windows runner.

Requires the embedded debug UI with desktop-viewport-test. No PID input,
global process scans, remote debugging, kill-by-name, or third-party modules.
"""
import argparse
import ctypes
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import threading
import time
import uuid

runtime = runpy.run_path(str(Path(__file__).with_name("test-desktop-runtime.py")))


def require_runner(args):
    if not (args.allow_browser_exit and os.name == "nt" and
            os.environ.get("GITHUB_ACTIONS") == "true" and
            os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch" and
            os.environ.get("GROK_APP_RUNNER_ENVIRONMENT") == "github-hosted" and
            os.environ.get("RUNNER_OS") == "Windows"):
        raise RuntimeError("Only the opt-in GitHub-hosted Windows workflow may run this test")
    workspace = Path(os.environ["GITHUB_WORKSPACE"]).resolve(strict=True)
    temp = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    if (args.app != workspace / "src-tauri/target/debug/grok-app.exe"
            or args.cli != temp / "grok.exe" or not args.app.is_file() or not args.cli.is_file()):
        raise RuntimeError("Expected this checkout's debug binary and the runner's verified CLI")
    return temp


def windows_argv(command):
    parse = ctypes.windll.shell32.CommandLineToArgvW
    parse.argtypes = (ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_int))
    parse.restype = ctypes.POINTER(ctypes.c_wchar_p)
    count = ctypes.c_int()
    argv = parse(command, ctypes.byref(count))
    if not argv:
        raise RuntimeError("Missing WebView2 arguments")
    try:
        return argv[:count.value]
    finally:
        ctypes.windll.kernel32.LocalFree(ctypes.cast(argv, ctypes.c_void_p))


def verify_browser(info, argv, host, pid, data, installed):
    # No substring matches: WebView2 may append its EBWebView subfolder.
    image = Path(info["ExecutablePath"]).resolve(strict=True)
    profiles = [a.split("=", 1)[1] for a in argv if a.startswith("--user-data-dir=")]
    roles = [a for a in argv if a == "--type" or a.startswith("--type=")]
    if not (info["ParentProcessId"] == host and info["ProcessId"] == pid
            and image.name.lower() == "msedgewebview2.exe"
            and image.parent.parent == installed and re.fullmatch(r"\d+(?:\.\d+){3}", image.parent.name)):
        raise RuntimeError("Unexpected process identity or WebView2 installation")
    if roles not in ([], ["--type=browser"]) or "--embedded-browser-webview=1" not in argv:
        raise RuntimeError("Expected a direct WebView2 browser, not a helper process")
    if (len(profiles) != 1 or "--user-data-dir" in argv or not Path(profiles[0]).is_absolute()
            or Path(profiles[0]).resolve() not in (data, data / "EBWebView") or not Path(profiles[0]).is_dir()):
        raise RuntimeError("Refusing to exit a process outside this test's WebView2 profile")


def wait_for_browser(child, app, generation):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        runtime["check_alive"](child)
        try:
            sample = json.loads((app / "viewport-browser.json").read_text(encoding="ascii"))
        except (OSError, ValueError):
            sample = None
        if sample is not None:
            if not (isinstance(sample, list) and len(sample) == 3 and
                    all(type(n) is int and 0 < n < 2**32 for n in sample) and
                    sample[1] == child.pid and sample[2] != child.pid and sample[0] <= generation):
                raise RuntimeError("Unexpected main control identity or extra rebuild")
            if sample[0] == generation:
                return sample[2]
        time.sleep(.2)
    raise RuntimeError(f"No main WebView2 control for generation {generation}")


def exit_browser(child, app, data, generation):
    import _winapi

    pid = wait_for_browser(child, app, generation)
    # Pin the process before querying WMI. A reused PID can never redirect
    # TerminateProcess, which receives this same handle, never a PID.
    terminate, synchronize, query_limited = 0x1, 0x100000, 0x1000
    handle = _winapi.OpenProcess(terminate | synchronize | query_limited, False, pid)
    try:
        query = (f"Name='msedgewebview2.exe' AND ParentProcessId={child.pid} "
                 f"AND ProcessId={pid}")
        command = (
            "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; "
            f'Get-CimInstance Win32_Process -Filter "{query}" '
            "-Property ProcessId,ParentProcessId,ExecutablePath,CommandLine | "
            "Select-Object ProcessId,ParentProcessId,ExecutablePath,CommandLine | ConvertTo-Json -Compress"
        )
        result = subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
                                capture_output=True, timeout=12, check=True)
        if not result.stdout.strip():
            raise RuntimeError("No direct WebView2 child matched the main control")
        info = json.loads(result.stdout.decode("utf-8-sig"))
        installed = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft/EdgeWebView/Application"
        verify_browser(info, windows_argv(info["CommandLine"]), child.pid, pid, data, installed.resolve(strict=True))
        if (wait_for_browser(child, app, generation) != pid or
                _winapi.WaitForSingleObject(handle, 0) != _winapi.WAIT_TIMEOUT):
            raise RuntimeError("Main WebView2 changed during identity verification")
        runtime["check_alive"](child)
        code = 4100 + generation
        _winapi.TerminateProcess(handle, code)
        if (_winapi.WaitForSingleObject(handle, 10000) != _winapi.WAIT_OBJECT_0 or
                _winapi.GetExitCodeProcess(handle) != code):
            raise RuntimeError("Could not confirm the requested browser exit")
    finally:
        _winapi.CloseHandle(handle)


def check_view(app, turn):
    # The same reply must survive a rebuild. Never accept the old DOM sample.
    (app / "viewport-result.json").unlink(missing_ok=True)
    try:
        # A replacement WebView must bootstrap React, restore the transcript
        # and respond to two sidebar clicks before we proceed.
        runtime["inspect_transcript"](app, turn, timeout=20)
    except RuntimeError as error:
        raise RuntimeError(
            f"{error} (visible codes: -1 hidden window, -2 product tour, -3 sidebar count, "
            "-4 blocked/invalid toggle, -5 waiting for toggle, -6 waiting for restore)"
        ) from None


def check_rebuilds(app, count):
    # emit() writes both a tracing event and a synchronous diagnostic.
    marker = "grok_app::logging: webview_recovery: label=main "
    records = []
    for path in (app / "logs").glob("app.log.*"):
        with path.open(encoding="utf-8", errors="replace") as log:
            records.extend(line.partition(marker)[2] for line in log if marker in line)
    exits = sum("kind=browser_process_exited " in r and " action=recreate " in r for r in records)
    rebuilt = sum(r.strip() == "action=recreate_done" for r in records)
    if (exits != count or rebuilt != count or
            any("action=give_up" in r or "action=recreate_failed" in r for r in records)):
        raise RuntimeError(f"Expected {count} browser exits and rebuilds, got {exits} and {rebuilt}")


def exercise(child, app, sid, project, model, data):
    call = runtime["session_client"](child, app, sid)
    for turn in range(1, 4):
        wait_for_browser(child, app, turn)
        if turn > 1:
            check_view(app, turn - 1)
            check_rebuilds(app, turn - 1)
            print(f"PASS recovery {turn - 1}, history visible and sidebar toggled twice")
        receipt = call("/turns", {"prompt": f"Desktop-loop-{turn}", "idempotencyKey": f"recovery-{turn}"})
        if receipt.get("status") not in ("queued", "turn_started"):
            raise RuntimeError("Unexpected desktop receipt")
        deadline = time.monotonic() + 90
        while True:
            time.sleep(.25)
            runtime["check_alive"](child)
            state = call()
            if state["status"] == "idle" and f"Round {turn} ready" in str(state.get("lastAssistantMessage")):
                break
            if state["status"] not in ("running", "idle") or time.monotonic() >= deadline:
                raise RuntimeError(f"Desktop turn {turn} failed or timed out")
        check_view(app, turn)
        if model.turns != list(range(1, turn + 1)):
            raise RuntimeError("Lost or duplicated model turn")
        if turn < 3:
            exit_browser(child, app, data, turn)

    time.sleep(2)
    wait_for_browser(child, app, 3)
    check_rebuilds(app, 2)
    runtime["check_profile"](app)
    model.check_replies(runtime["journal_rows"](app, sid))
    if not model.writes_match(project) or len(runtime["completed_edits"](app, sid)) != 2:
        raise RuntimeError("Lost or duplicated file edit after recovery")
    print("PASS two WebView2 exits, one live desktop, three replies and two confirmed edits")


def run(args, root):
    app = root / "app"
    project = app / "workspaces/general"
    project.mkdir(parents=True)
    (project / "MEMORY.md").write_text("PROJECT", encoding="utf-8")
    (project / "__init__.py").write_text("BEFORE", encoding="utf-8")
    sid = str(uuid.uuid4())
    model = runtime["RuntimeModel"](project)
    with runtime["HARNESS"]["relay"](project, model) as server:
        env = runtime["prepare"](root, app, args.cli, sid, server.server_port)
        data = root / "WebView2"
        if Path(env["WEBVIEW2_USER_DATA_FOLDER"]) != data:
            raise RuntimeError("Expected a new, isolated WebView2 directory")
        data.mkdir()
        env.update(GROK_APP_TEST_VIEWPORT="1", GROK_APP_TEST_RECOVERY="1")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            # The hosted runner's temp directory is outside both the checkout
            # and this profile. Helpers from an exited browser can retain their
            # inherited working directory even after the host tree has stopped.
            with subprocess.Popen([str(args.app)], cwd=root.parent, env=env, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL) as child:
                job = None
                try:
                    job = runtime["runtime_job"](child)
                    exercise(child, app, sid, project, model, data)
                finally:
                    runtime["stop_runtime"](child, job)
        finally:
            server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--allow-browser-exit", action="store_true")
    args = parser.parse_args()
    args.app, args.cli = args.app.resolve(), args.cli.resolve()
    temp = require_runner(args)
    directory = Path(tempfile.mkdtemp(dir=temp, prefix="grok-recovery-"))
    try:
        run(args, directory)
    finally:
        runtime["cleanup_runtime"](directory)
