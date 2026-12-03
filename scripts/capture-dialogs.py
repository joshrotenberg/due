#!/usr/bin/env python3
"""Capture the dialogs that due-session recognizes, with a fake model server.

Each case runs the real TUI in a private tmux server with its own config
folder, so it uses no model and no user settings. A short OUT path keeps folder
names on one line. Copy the results to crates/due-session/tests/fixtures/dialogs.

Usage: capture-dialogs.py OUT [CASE...]
"""

import json, os, re, shutil, subprocess, sys, threading, time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

if len(sys.argv) < 2:
    sys.exit(__doc__)
OUT = os.path.abspath(sys.argv[1])
os.makedirs(OUT, exist_ok=True)
ONLY = sys.argv[2:]
TMP = os.path.join(OUT, ".tmp")
SOCK = "due-pilot-lab"
KEY = "sk-ant-api03-lab-" + "0" * 40
ERRORS = {
    "err401": (401, "authentication_error", "invalid x-api-key"),
    "err529": (529, "overloaded_error", "Overloaded"),
}
CLAUDE_TOOLS = {
    "bash": ("Bash", {"command": "touch probe.txt", "description": "Create a probe file"}),
    "write": ("Write", {"file_path": "@CWD@/probe.txt", "content": "probe\n"}),
    "webfetch": ("WebFetch", {"url": "https://example.com/", "prompt": "Summarize"}),
    "ask": (
        "AskUserQuestion",
        {
            "questions": [
                {
                    "question": "Which color should I use?",
                    "header": "Color",
                    "multiSelect": False,
                    "options": [
                        {"label": "Red", "description": "Use red"},
                        {"label": "Blue", "description": "Use blue"},
                    ],
                }
            ]
        },
    ),
    "plan": ("ExitPlanMode", {"plan": "1. Create probe.txt\n2. Check it"}),
}


def text_of(content):
    if isinstance(content, str):
        return content
    return "\n".join(b.get("text", "") for b in content or [] if isinstance(b, dict))


class Model(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def send(self, code, body, kind="application/json"):
        body = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(code)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        self.send(200, b"")

    def do_GET(self):
        self.send(200, {"data": [], "models": [], "has_more": False})

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        path = self.path.split("?")[0]
        if path.endswith("/messages"):
            return self.claude(req)
        if path.endswith("/responses"):
            return self.codex(req)
        self.send(200, {"input_tokens": 1})

    def sse(self, events):
        body = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
        self.send(200, body, "text/event-stream")

    def claude(self, req):
        last = (req.get("messages") or [{}])[-1]
        tools = [t.get("name") for t in req.get("tools") or []]
        done = any(
            isinstance(b, dict) and b.get("type") == "tool_result"
            for b in last.get("content") or []
        )
        found = re.findall(
            r"CASE:(\w+)",
            "\n".join(
                text_of(m.get("content"))
                for m in req.get("messages") or []
                if m.get("role") == "user"
            ),
        )
        case = found[-1] if found else None
        if case in ERRORS and tools:
            code, kind, msg = ERRORS[case]
            return self.send(code, {"type": "error", "error": {"type": kind, "message": msg}})
        block, delta, stop = (
            {"type": "text", "text": ""},
            {"type": "text_delta", "text": "Done."},
            "end_turn",
        )
        if case in CLAUDE_TOOLS and tools and not done:
            name, args = CLAUDE_TOOLS[case]
            block = {"type": "tool_use", "id": "toolu_lab01", "name": name, "input": {}}
            delta = {
                "type": "input_json_delta",
                "partial_json": json.dumps(args).replace("@CWD@", os.path.join(TMP, "work")),
            }
            stop = "tool_use"
        msg = {
            "id": "msg_lab",
            "type": "message",
            "role": "assistant",
            "model": req.get("model", "lab"),
            "content": [],
            "stop_reason": None,
            "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }
        if not req.get("stream"):
            return self.send(
                200,
                {**msg, "content": [{"type": "text", "text": "Done."}], "stop_reason": "end_turn"},
            )
        self.sse(
            [
                {"type": "message_start", "message": msg},
                {"type": "content_block_start", "index": 0, "content_block": block},
                {"type": "content_block_delta", "index": 0, "delta": delta},
                {"type": "content_block_stop", "index": 0},
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": stop, "stop_sequence": None},
                    "usage": {"output_tokens": 5},
                },
                {"type": "message_stop"},
            ]
        )

    def codex(self, req):
        items = req.get("input") or []
        tools = [t.get("name") or t.get("type") for t in req.get("tools") or []]
        found = re.findall(r"CASE:(\w+)", json.dumps([i for i in items if i.get("role") == "user"]))
        case = found[-1] if found else None
        done = bool(items) and str(items[-1].get("type", "")).endswith("_output")
        if case in ERRORS:
            code, kind, msg = ERRORS[case]
            return self.send(code, {"error": {"type": kind, "code": kind, "message": msg}})
        item = {
            "type": "message",
            "id": "msg_lab",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "Done."}],
        }
        scripts = {
            "escalate": {
                "cmd": "touch probe.txt",
                "sandbox_permissions": "require_escalated",
                "justification": "Create a probe file?",
            }
        }
        if not done and case in scripts:
            item = {
                "type": "custom_tool_call",
                "id": "ct_lab",
                "call_id": "call_lab",
                "name": "exec",
                "input": "const r = await tools.exec_command(%s); text(typeof r === 'string' ? r : JSON.stringify(r));"
                % json.dumps(scripts[case]),
            }
        if not done and case == "ask":
            item = {
                "type": "function_call",
                "id": "fc_lab",
                "call_id": "call_lab",
                "name": "request_user_input_async",
                "arguments": json.dumps(
                    {
                        "questions": [
                            {"title": "Which color should I use?", "options": ["Red", "Blue"]}
                        ]
                    }
                ),
            }
        if not done and case == "patch":
            item = {
                "type": "custom_tool_call",
                "id": "ct_lab",
                "call_id": "call_lab",
                "name": "apply_patch",
                "input": "*** Begin Patch\n*** Add File: probe.txt\n+probe\n*** End Patch\n",
            }
        self.sse(
            [
                {"type": "response.created", "response": {"id": "resp_lab"}},
                {"type": "response.output_item.done", "output_index": 0, "item": item},
                {
                    "type": "response.completed",
                    "response": {
                        "id": "resp_lab",
                        "usage": {
                            "input_tokens": 1,
                            "output_tokens": 1,
                            "total_tokens": 2,
                            "input_tokens_details": {"cached_tokens": 0},
                            "output_tokens_details": {"reasoning_tokens": 0},
                        },
                    },
                },
            ]
        )


def tmux(*a):
    return subprocess.run(
        ["tmux", "-L", SOCK, "-f", "/dev/null", *a], capture_output=True, text=True
    )


def screen():
    return "\n".join(
        l.rstrip() for l in tmux("capture-pane", "-p", "-t", "lab").stdout.splitlines()
    ).strip("\n")


def settle(limit=15, quiet=1.5, first=1.0):
    time.sleep(first)
    end = time.time() + limit
    last, since = screen(), time.time()
    while time.time() < end:
        time.sleep(0.25)
        now = screen()
        if now != last:
            last, since = now, time.time()
        elif now and time.time() - since >= quiet:
            break
    return last


def keys(*k):
    tmux("send-keys", "-t", "lab", *k)


def say(text):
    tmux("send-keys", "-t", "lab", "-l", text)
    time.sleep(0.4)
    keys("Enter")


def launch(provider, args=(), env=None, config=None, trusted=True):
    tmux("kill-server")
    time.sleep(0.5)
    for _ in range(5):
        shutil.rmtree(TMP, ignore_errors=True)
        time.sleep(0.3 if os.path.exists(TMP) else 0)
    home, work = os.path.join(TMP, "home"), os.path.join(TMP, "work")
    os.makedirs(home)
    os.makedirs(work)
    env = dict(env or {})
    subprocess.run(["git", "init", "-q", work], capture_output=True)
    base = {
        "PATH": os.environ["PATH"],
        "HOME": os.environ["HOME"],
        "USER": os.environ["USER"],
        "TERM": "xterm-256color",
        "LANG": "en_US.UTF-8",
        "DISABLE_AUTOUPDATER": "1",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
    }
    if provider == "claude":
        base["CLAUDE_CONFIG_DIR"] = home
        base["ANTHROPIC_BASE_URL"] = URL
        if config is not None:
            cfg = {
                "hasCompletedOnboarding": True,
                "theme": "dark",
                "customApiKeyResponses": {"approved": [KEY[-20:]], "rejected": []},
                "projects": {
                    os.path.realpath(work): {
                        "hasTrustDialogAccepted": trusted,
                        "hasCompletedProjectOnboarding": True,
                    }
                },
                **config,
            }
            json.dump(cfg, open(os.path.join(home, ".claude.json"), "w"))
            base["ANTHROPIC_API_KEY"] = KEY
    else:
        base["CODEX_HOME"] = home
        base["LAB_KEY"] = "lab"
        if config is not None:
            trust = (
                f'[projects."{os.path.realpath(work)}"]\ntrust_level = "trusted"\n'
                if trusted
                else ""
            )
            open(os.path.join(home, "config.toml"), "w").write(
                f'model = "{MODEL[0]}"\nmodel_provider = "lab"\n{config}\n[model_providers.lab]\nname = "lab"\nbase_url = "{URL}/v1"\n'
                f'wire_api = "responses"\nenv_key = "LAB_KEY"\nrequest_max_retries = 0\nstream_max_retries = 0\n{trust}'
            )
    base.update(env)
    if provider == "codex":
        args = ["--no-daemon", *args]
    cmd = " ".join(
        ["exec", "env", "-i"] + [f"'{k}={v}'" for k, v in base.items()] + [provider, *args]
    )
    tmux("kill-server")
    tmux("new-session", "-d", "-s", "lab", "-x", "132", "-y", "43", "-c", work, cmd)
    tmux("set-option", "-g", "remain-on-exit", "on")
    return home


def save(name, text):
    text = text.replace(os.path.realpath(os.path.join(TMP, "work")), "/work")
    text = "\n".join(line for line in text.splitlines() if line.strip())
    open(os.path.join(OUT, name + ".txt"), "w").write(text + "\n")
    print("saved", name, flush=True)


MODEL = ["gpt-6-sol"]


def old_model():
    MODEL[0] = "gpt-5.5"
    try:
        launch("codex", config=NOUP)
        return settle(15, 2, 3)
    finally:
        MODEL[0] = "gpt-6-sol"


NOUP = "check_for_update_on_startup = false\n"


def c_prompt(case, args=(), wait=12):
    def run():
        launch("claude", args or ["--permission-mode", "manual"], config={})
        settle()
        say(f"CASE:{case}")
        return settle(wait, 2.5, 2)

    return run


def x_prompt(case, policy="on-request", sandbox="read-only", wait=12):
    def run():
        launch("codex", config=NOUP + f'approval_policy = "{policy}"\nsandbox_mode = "{sandbox}"')
        settle()
        say(f"CASE:{case}")
        return settle(wait, 2.5, 2)

    return run


def slash(provider, text):
    def run():
        launch(provider, config={} if provider == "claude" else NOUP)
        settle()
        say(text)
        return settle(8, 1.5, 1.5)

    return run


def update():
    launch("codex", config="")
    tmux("kill-server")
    home = os.path.join(TMP, "home")
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    cfg = open(os.path.join(home, "config.toml")).read()
    launch("codex", config="")
    tmux("kill-server")
    json.dump(
        {"latest_version": "99.0.0", "last_checked_at": now, "dismissed_version": None},
        open(os.path.join(home, "version.json"), "w"),
    )
    tmux(
        "new-session",
        "-d",
        "-s",
        "lab",
        "-x",
        "132",
        "-y",
        "43",
        "-c",
        os.path.join(TMP, "work"),
        f"exec env -i 'PATH={os.environ['PATH']}' 'HOME={os.environ['HOME']}' TERM=xterm-256color CODEX_HOME='{home}' LAB_KEY=lab CODEX_MANAGED_BY_NPM=1 codex --no-daemon",
    )
    return settle()


CASES = {
    "claude-setup": lambda: (launch("claude"), settle())[1],
    "claude-api-key": lambda: (launch("claude", config={"customApiKeyResponses": {}}), settle())[1],
    "claude-trust": lambda: (launch("claude", config={}, trusted=False), settle())[1],
    "claude-permission-bash": c_prompt("bash"),
    "claude-permission-write": c_prompt("write"),
    "claude-permission-fetch": c_prompt("webfetch"),
    **{f"claude-{c}": c_prompt(c) for c in ["ask", "err401", "err529"]},
    "claude-plan": c_prompt("plan", ["--permission-mode", "plan"]),
    **{
        f"claude-slash-{s}": slash("claude", "/" + s)
        for s in ["model", "resume", "permissions", "effort"]
    },
    "codex-login": lambda: (launch("codex"), settle())[1],
    "codex-trust": lambda: (launch("codex", config=NOUP, trusted=False), settle())[1],
    "codex-model-upgrade": old_model,
    "codex-update": update,
    "codex-permission-command": x_prompt("escalate", "on-request", "workspace-write"),
    "codex-permission-edit": x_prompt("patch"),
    "codex-ask": x_prompt("ask"),
    **{f"codex-{c}": x_prompt(c) for c in ["err401"]},
    **{f"codex-slash-{s}": slash("codex", "/" + s) for s in ["model", "permissions", "resume"]},
}

server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
URL = f"http://127.0.0.1:{server.server_port}"
threading.Thread(target=server.serve_forever, daemon=True).start()
try:
    for name, run in CASES.items():
        if ONLY and not any(name.startswith(o) for o in ONLY):
            continue
        try:
            save(name, run())
        except Exception as e:
            print("!!", name, repr(e))
finally:
    tmux("kill-server")
    shutil.rmtree(TMP, ignore_errors=True)
