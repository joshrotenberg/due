#!/usr/bin/env python3
"""Leave a known process for the integration test to kill, when requested."""

import json
import os
import sys
import time
from pathlib import Path


def publish_pid(file):
    pid = os.getpid()
    temporary = Path(f".{file}.{pid}")
    temporary.write_text(str(pid))
    try:
        # The test guard seals each PID file before killing its contents.
        # If it got here first, this process must exit before it can linger.
        os.link(temporary, file)
    except FileExistsError:
        sys.exit(1)
    finally:
        temporary.unlink()


def start_tool(detach, wait):
    first = os.fork()
    if first:
        return first
    os.closerange(0, 3)
    if detach:
        publish_pid("intermediate.pid")
        os.setsid()
        if os.fork():
            # Keep the parent chain intact across at least two samples before
            # orphaning the final child in the detached session.
            deadline = time.monotonic() + 30
            while not Path("detach").exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            Path("intermediate.pid").unlink()
            os._exit(0)
    publish_pid("tool.pid")
    try:
        time.sleep(30 if wait or detach else 1.2)
    except KeyboardInterrupt:
        pass
    Path("tool.pid").unlink()
    os._exit(0)


def main():
    publish_pid("provider.pid")
    sys.stdin.read()
    detach = os.environ["FIXTURE_DETACH"] == "true"
    wait = os.environ["FIXTURE_WAIT"] == "true"
    first = start_tool(detach, wait)
    if detach:
        deadline = time.monotonic() + 10
        while not Path("tool.pid").exists():
            if time.monotonic() >= deadline:
                raise RuntimeError("tool did not publish its PID")
            time.sleep(0.01)
        time.sleep(1.2)
        Path("detach").touch()
        os.waitpid(first, 0)
    if wait:
        Path("ready").touch()
        try:
            time.sleep(30)
        except KeyboardInterrupt:
            pass
        if not detach:
            os.waitpid(first, 0)
        return
    if not detach:
        os.waitpid(first, 0)
    if os.environ["FIXTURE_PROVIDER"] == "claude":
        print(json.dumps({
            "type": "result", "subtype": "success", "result": "fixture answer",
            "session_id": "fixture-session", "is_error": False,
        }))
    else:
        output = sys.argv[sys.argv.index("--output-last-message") + 1]
        Path(output).write_text("fixture answer")
        print(json.dumps({"type": "thread.started", "thread_id": "fixture-session"}))
        print(json.dumps({"type": "turn.completed", "usage": {}}))


if __name__ == "__main__":
    provider_pid = os.getpid()
    try:
        main()
    finally:
        if os.getpid() == provider_pid:
            Path("provider.pid").unlink(missing_ok=True)
