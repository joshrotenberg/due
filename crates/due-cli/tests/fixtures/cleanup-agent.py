#!/usr/bin/env python3
"""Fake provider for bounded process observation tests."""

import ctypes as c
import json
import os
import sys
import time
from pathlib import Path


class BsdInfo(c.Structure):
    _fields_ = [
        ("ids_and_flags", c.c_uint32 * 12),
        ("comm", c.c_char * 16),
        ("name", c.c_char * 32),
        ("group_and_tty", c.c_uint32 * 6),
        ("start_sec", c.c_uint64),
        ("start_usec", c.c_uint64),
    ]


if sys.platform == "darwin":
    proc_pidinfo = c.CDLL("/usr/lib/libproc.dylib", use_errno=True).proc_pidinfo
    proc_pidinfo.argtypes = (c.c_int, c.c_int, c.c_uint64, c.c_void_p, c.c_int)
    proc_pidinfo.restype = c.c_int


def start_time(pid):
    if sys.platform == "darwin":
        info = BsdInfo()
        size = c.sizeof(info)
        if proc_pidinfo(pid, 3, 0, c.byref(info), size) != size:
            raise OSError(c.get_errno(), "proc_pidinfo")
        return info.start_sec, info.start_usec
    stat = Path(f"/proc/{pid}/stat").read_bytes()
    return int(stat.rsplit(b") ", 1)[1].split()[19]), 0


def publish_pid(file):
    pid = os.getpid()
    sec, usec = start_time(pid)
    temporary = Path(f".{file}.{pid}")
    temporary.write_text(f"{pid} {sec} {usec}")
    try:
        # The test guard seals each filename before killing any processes.
        os.link(temporary, file)
    finally:
        temporary.unlink()


def wait_for(file):
    deadline = time.monotonic() + 10
    while not Path(file).exists():
        if time.monotonic() >= deadline:
            raise RuntimeError(f"fixture did not see {file}")
        time.sleep(0.005)


def start_detached():
    first = os.fork()
    if first:
        os.waitpid(first, 0)
        wait_for("tool-sampled")
        return
    os.closerange(0, 3)
    publish_pid("intermediate.pid")
    os.setsid()
    if os.fork():
        # Stay in the parent's chain until the tool is observed.
        wait_for("tool-sampled")
        os._exit(0)
    publish_pid("tool.pid")
    time.sleep(30)
    os._exit(0)


def start_same_group():
    if os.fork():
        return
    publish_pid("intermediate.pid")
    # Holding the output pipes open lets the exit scan run before settlement.
    wait_for("exit-sampled")
    if os.fork():
        wait_for("tool.pid")
        os._exit(0)
    publish_pid("tool.pid")
    os.closerange(0, 3)
    time.sleep(30)
    os._exit(0)


def run_group_child(wait):
    child = os.fork()
    if not child:
        os.closerange(0, 3)
        publish_pid("tool.pid")
        try:
            if wait:
                time.sleep(30)
            else:
                wait_for("tool-sampled")
        except KeyboardInterrupt:
            pass
        os._exit(0)
    if wait:
        wait_for("tool.pid")
        Path("ready").touch()
        try:
            time.sleep(30)
        except KeyboardInterrupt:
            pass
    os.waitpid(child, 0)


def write_answer():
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


def main():
    # Due probes one-shot Codex with --version before the turn.
    if sys.argv[1:] == ["--version"]:
        print("codex-cli 0.0.0")
        return
    publish_pid("provider.pid")
    sys.stdin.read()
    mode = os.environ["FIXTURE_MODE"]
    if mode == "escape":
        start_detached()
    elif mode == "stop":
        try:
            Path("ready").touch()
            time.sleep(30)
        except KeyboardInterrupt:
            start_detached()
    elif mode == "late":
        start_same_group()
    elif mode in ("clean", "wait"):
        run_group_child(mode == "wait")
    write_answer()


if __name__ == "__main__":
    main()
