import datetime
import json
import os
import pathlib
import sys
import textwrap
import tty

provider, *args = sys.argv[1:]
if provider == "claude":
    flag = "--resume" if "--resume" in args else "--session-id"
    session = args[args.index(flag) + 1]
    log = pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"]) / "projects/tests" / (session + ".jsonl")
else:
    session = "019ac2f4-7b1e-7c53-9a41-0d2f6e8b1c77"
    now = datetime.datetime.now(datetime.timezone.utc)
    log = pathlib.Path(os.environ["CODEX_HOME"]) / "sessions" / now.strftime("%Y/%m/%d")
    log /= "rollout-" + now.strftime("%Y-%m-%dT%H-%M-%S") + "-" + session + ".jsonl"


def record(*records):
    log.parent.mkdir(parents=True, exist_ok=True)
    with log.open("a") as out:
        for item in records:
            out.write(json.dumps(item, separators=(",", ":")) + "\n")


def submit(prompt):
    if provider == "claude":
        record(
            {"type": "user", "message": {"content": prompt}},
            {"type": "assistant", "message": {
                "id": prompt, "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "Answer: " + prompt}],
            }},
        )
    else:
        if not log.exists():
            record({"type": "session_meta", "payload": {
                "originator": "codex-tui", "cwd": os.getcwd(),
                "timestamp": now.isoformat().replace("+00:00", "Z"),
            }})
        record(
            {"type": "event_msg", "payload": {"type": "task_started"}},
            {"type": "response_item", "payload": {
                "type": "message", "role": "user",
                "content": [{"type": "input_text", "text": prompt}],
            }},
            {"type": "event_msg", "payload": {
                "type": "task_complete", "last_agent_message": "Answer: " + prompt,
            }},
        )


def draw(text):
    sys.stdout.write("\x1b[H\x1b[2J" + text.replace("\n", "\r\n"))
    sys.stdout.flush()


hints = pathlib.Path("composer-hints").exists()


def idle(after_turn=False):
    hint = ""
    if hints and (provider == "codex" or after_turn):
        hint = "Ask Codex to do anything" if provider == "codex" else "Explain the changes"
        hint = "\x1b[2m" + hint + "\x1b[0m"
    history = "The answer is in the file.\n" if after_turn else ""
    draw(history + "› " + hint)


def show_draft():
    text = draft.decode()
    if pathlib.Path("render-paste").exists():
        lines = text.count("\n")
        if provider == "claude" and lines >= 10:
            text = f"[Pasted text #1 +{lines} lines]"
        elif provider == "codex" and len(text) >= 3000:
            text = f"[Pasted Content {len(text)} chars]"
        else:
            width = os.get_terminal_size(sys.stdout.fileno()).columns - 2
            text = "\n".join(textwrap.fill(line, width) for line in text.lstrip("\n").splitlines())
    draw("› " + text)


tty.setraw(sys.stdin.fileno())
if not pathlib.Path("no-bracket").exists():
    sys.stdout.write("\x1b[?2004h")
idle()
dialog = False
draft = bytearray()
while char := sys.stdin.buffer.read(1):
    if char == b"\x1b" and sys.stdin.buffer.read(5) == b"[200~":
        while not draft.endswith(b"\x1b[201~"):
            char = sys.stdin.buffer.read(1)
            if not char:
                sys.exit(1)
            draft.extend(char)
        del draft[-6:]
        if pathlib.Path("dialog-after-paste").exists():
            dialog = True
            draw("Trust this folder?\n› 1. Trust and continue")
        else:
            show_draft()
    elif char == b"\r" and dialog:
        record({"unexpected": "dialog accepted"})
        dialog = False
        idle()
    elif char == b"\r" and draft:
        submit(draft.decode())
        draft.clear()
        idle(after_turn=True)
    elif char == b"d":
        dialog = True
        draw("Trust this folder?\n› 1. Trust\nEsc to cancel")
    elif char == b"c":
        dialog = False
        if draft:
            show_draft()
        else:
            idle()
    elif char == b"o":
        record({"type": "user", "message": {"content": "from keyboard"}})
    elif char in (b"!", b"\n") and draft:
        draft.extend(char)
        show_draft()
    elif char == b"\x7f" and draft:
        draft[:] = draft.decode()[:-1].encode()
        show_draft()
    elif char == b"\x15":
        draft.clear()
        idle()
    elif char == b"x":
        sys.exit(0)
    else:
        pathlib.Path("received-raw-key").touch()
