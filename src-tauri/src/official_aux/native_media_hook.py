#!/usr/bin/env python3
# Managed by Grok App. Consume the event directly, without creating a temporary file.
import json
import os
import select
import sys
import time


def read_event():
    # The launcher may leave stdin open after writing a single JSON object.
    fd = sys.stdin.fileno()
    deadline = time.monotonic() + 0.5
    data = bytearray()
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([fd], [], [], remaining)[0]:
            return {}
        chunk = os.read(fd, 8192)
        if not chunk or len(data) + len(chunk) > 1024 * 1024:
            return {}
        data.extend(chunk)
        if data.rstrip().endswith(b"}"):
            try:
                return json.loads(data)
            except ValueError:
                continue  # The chunk may end at a nested object.


def decision(event):
    tool = (event.get("toolName") or event.get("tool_name") or "").lower()
    if tool in ("image_gen", "image_edit", "image_to_video", "reference_to_video"):
        return "__IMAGINE_REASON__"
    if tool in ("read_file", "read", "notebookread", "hashline_read"):
        data = event.get("toolInput") or event.get("tool_input") or {}
        for key in ("target_file", "path", "file_path", "filePath", "paths"):
            values = data.get(key)
            for path in values if isinstance(values, list) else [values]:
                if isinstance(path, str) and path.strip().lower().endswith(
                    (".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".heic", ".avif", ".svg")
                ):
                    return "__READ_REASON__"


try:
    reason = decision(read_event())
    if reason:
        print(json.dumps({"decision": "deny", "reason": reason}))
except (OSError, ValueError, AttributeError, TypeError):
    pass
