#!/usr/bin/env python3
"""Offline provenance fixture. No provider, tool, or network calls.

Claude message.model follows claude-wrapper 79ffb15/tests/fake-claude.sh.
Codex thread/turn shapes follow codex-wrapper e91e627 app_server.rs.
Codex rollout turn_context records follow a codex-cli 0.172.0 rollout line.
Model IDs, unknown fields, counters, and failures below are synthetic.
"""
import json
import os
import signal
import sys
import time


def emit(value):
    print(json.dumps(value), flush=True)


def messages(prompt):
    if "unknown" in prompt:
        return []
    models = ["held-native"] if "hold" in prompt else ["native-a", "native-b", "native-a"]
    return [
        {"type": "assistant", "session_id": "native-id", "message": {
            "role": "assistant", "model": model, "future": 42,
            "content": [{"type": "text", "text": "partial"}]}}
        for model in models
    ]


def turn_context(model, effort):
    return {"timestamp": "2026-12-01T00:00:00.000Z", "type": "turn_context", "payload": {
        "turn_id": "turn-" + model, "model": model, "effort": effort,
        "sandbox_policy": {"type": "read-only"}, "approval_policy": "never", "cwd": "/work"}}


def write_rollout(args, prompt):
    """Write or extend the session's rollout the way a persisted run does."""
    home = os.environ.get("CODEX_HOME")
    # Codex requires its home to exist. Never create one.
    if not home or not os.path.isdir(home) or "--ephemeral" in args or "norollout" in prompt:
        return
    directory = os.path.join(home, "sessions", "2026", "12", "01")
    os.makedirs(directory, exist_ok=True)
    path = os.path.join(directory, "rollout-2026-12-01T00-00-00-native-id.jsonl")
    records = []
    if not os.path.exists(path):
        records.append({"type": "session_meta", "payload": {
            "id": "native-id", "model": "meta", "cli_version": "0.160.0"}})
    if "lockfail" in prompt:
        # Another client's turn, appended while this run waits on the lock.
        records.append(turn_context("other-client", "high"))
    elif "several" in prompt:
        # This run's turn, then a later client's.
        records += [turn_context("resumed-model-1", "low"), turn_context("other-client", "high")]
    elif "malformed" in prompt:
        records.append({"type": "turn_context", "payload": {"model": 42, "effort": ["high"]}})
    elif "silent" not in prompt:
        records.append(turn_context("rollout-model", "xhigh"))
    records.append({"type": "response_item", "payload": {"type": "message", "role": "assistant",
                                                          "content": [{"type": "output_text", "text": "turn_context"}]}})
    with open(path, "a") as rollout:
        for record in records:
            rollout.write(json.dumps(record) + "\n")


def terminal(prompt):
    failed = "fail" in prompt
    return {"type": "result", "subtype": "error_during_execution" if failed else "success",
            "is_error": failed, "session_id": "native-id", "result": "partial" if failed else "",
            "usage": {"input_tokens": 10, "output_tokens": 2},
            "modelUsage": {"old-session-model": {"costUSD": 1}}, "effort": "high"}


args = sys.argv[1:]
version_mode = os.environ.get("FIXTURE_VERSION_MODE")
if args == ["--version"]:
    if version_mode:
        with open("version-invocations", "a") as record:
            record.write("version\n")
        assert os.fstat(sys.stdin.fileno()).st_rdev == os.stat(os.devnull).st_rdev
    if version_mode in ("hang", "short-hang"):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        with open("version-pid", "w") as record:
            record.write(str(os.getpid()))
        time.sleep(30 if version_mode == "hang" else 1.5)
    if version_mode == "unlink":
        os.unlink(sys.argv[0])
    version = os.environ.get("FIXTURE_CODEX_VERSION", "0.172.0")
    print("unrecognized output" if version_mode == "garbage" else f"codex-cli {version}")
    sys.exit(9 if version_mode == "fail" else 0)
codex = "app-server" in args or "exec" in args
resident = "app-server" in args or "--input-format" in args
if not resident:
    prompt = sys.stdin.read()
    if codex:
        if version_mode:
            with open("version-invocations", "a") as record:
                record.write("turn\n")
        path = args[args.index("--output-last-message") + 1]
        with open(path, "w") as output:
            output.write("partial" if "fail" in prompt else "")
        emit({"type": "thread.started", "thread_id": "native-id", "model": "configured"})
        if "lockfail" in prompt:
            # The resume stops before a turn starts, as on the writer lock.
            write_rollout(args, prompt)
            emit({"type": "error", "message": "thread is held by another writer"})
            sys.exit(1)
        emit({"type": "turn.started"})
        emit({"type": "item.completed", "item": {"type": "agent_message", "text": "partial",
                                                  "model": "unvalidated"}})
        write_rollout(args, prompt)
        emit({"type": "turn.failed", "error": {"message": "native failure"}} if "fail" in prompt
             else {"type": "turn.completed", "usage": {"input_tokens": 10, "output_tokens": 2}})
    else:
        init = [] if "unknown" in prompt else [
            {"type": "system", "subtype": "init", "session_id": "native-id", "model": "configured"}]
        if init and "no-version" not in prompt:
            init[0]["claude_code_version"] = "2.1.332"
        if "new-session-unversioned" in prompt:
            init[0]["session_id"] = "old-native-id"
            init.append({"type": "system", "subtype": "init", "session_id": "native-id"})
        records = init + messages(prompt) + [terminal(prompt)]
        if "stream-json" in args:
            for record in records:
                emit(record)
        else:
            emit(records)
    sys.exit(9 if "fail" in prompt else 0)

count = 0
held = False
for line in sys.stdin:
    request = json.loads(line)
    if not codex:
        if request.get("type") == "control_request":
            emit({"type": "control_response", "response": {
                "subtype": "success", "request_id": request["request_id"], "response": {}}})
            if held and request.get("request", {}).get("subtype") == "interrupt":
                # Settle only after the explicit native interrupt, never a timer.
                held = False
                result = terminal("unknown")
                result["terminal_reason"] = "aborted_streaming"
                emit(result)
        elif request.get("type") == "user":
            init = {"type": "system", "subtype": "init", "session_id": "native-id", "model": "configured"}
            if "unknown" not in line:
                init["claude_code_version"] = "2.1.332"
            if "switch" in line:
                init["model"] = "switched"
            if "newsession" in line:
                # Another native session whose init names no model.
                init = {"type": "system", "subtype": "init", "session_id": "other-id"}
            emit(init)
            held = "hold" in line
            for record in messages(line):
                emit(record)
            if not held:
                result = terminal(line)
                result["session_id"] = init["session_id"]
                emit(result)
        continue
    method = request.get("method")
    if method == "initialize":
        emit({"id": request["id"], "result": {"userAgent": "fixture/0.149.0"}})
    elif method in ("thread/start", "thread/resume"):
        emit({"id": request["id"], "result": {"thread": {"id": "native-id"},
                                               "model": "configured", "reasoningEffort": "medium"}})
    elif method == "turn/start":
        # Record the effort each turn/start carried, beside the executable.
        efforts = os.path.join(os.path.dirname(os.path.abspath(sys.argv[0])), "turn-start-efforts")
        with open(efforts, "a") as record:
            record.write(json.dumps(request.get("params", {}).get("effort")) + "\n")
        if "reject" in line:
            emit({"id": request["id"], "error": {"code": -32600, "message": "effort rejected"}})
            continue
        count += 1
        turn_id = "turn-" + str(count)
        emit({"id": request["id"], "result": {"turn": {"id": turn_id, "status": "inProgress"}}})
        failed = "fail" in line
        turn = {"id": turn_id, "status": "failed" if failed else "completed",
                "model": "unvalidated", "effort": "high", "items": [{"type": "agentMessage",
                "phase": "final_answer", "text": "partial" if failed else ""}]}
        if failed:
            turn["error"] = {"message": "native failure"}
        emit({"method": "turn/completed", "params": {"threadId": "native-id", "turn": turn}})
