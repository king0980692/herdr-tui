#!/bin/sh
# installed by herdr
# managed by herdr; reinstalling or updating the integration overwrites this file.
# add custom hooks beside this file instead of editing it.
# HERDR_INTEGRATION_ID=claude
# HERDR_INTEGRATION_VERSION=12

set -eu

action="${1:-}"
hook_input_file="$(mktemp "${TMPDIR:-/tmp}/herdr-claude-hook.XXXXXX")" || exit 0
trap 'rm -f "$hook_input_file"' EXIT HUP INT TERM
cat >"$hook_input_file" 2>/dev/null || true

case "$action" in
  session) ;;
  *) exit 0 ;;
esac

# hc resume record: tell an hc terminal how to bring this session back
# (OSC 7577), so a kept terminal can hibernate and wake into the same session.
if [ -n "${OSC7577_TOKEN:-}" ] && command -v python3 >/dev/null 2>&1; then
  HERDR_HOOK_INPUT_FILE="$hook_input_file" python3 - <<'PY' || true
import base64
import hashlib
import json
import os
import subprocess
import time

token = os.environ.get("OSC7577_TOKEN")
try:
    with open(os.environ.get("HERDR_HOOK_INPUT_FILE", ""), encoding="utf-8") as handle:
        hook = json.loads(handle.read() or "{}")
except Exception:
    hook = {}
session_id = hook.get("session_id")
transcript = hook.get("transcript_path")
cwd = hook.get("cwd")
if (
    not token
    or hook.get("agent_id")
    or not (isinstance(session_id, str) and session_id)
    or not (isinstance(cwd, str) and os.path.isabs(cwd))
):
    raise SystemExit(0)


def ps(pid, field):
    try:
        out = subprocess.run(["ps", "-o", field + "=", "-p", str(pid)], capture_output=True, text=True, timeout=5)
    except Exception:
        return ""
    return out.stdout.strip() if out.returncode == 0 else ""


def is_claude(pid):
    args = ps(pid, "args").split()
    argv0 = args[0] if args else ""
    return (
        os.path.basename(ps(pid, "comm")) == "claude"
        or os.path.basename(argv0) == "claude"
        or "/claude/versions/" in argv0
    )


# The record belongs to the long-lived claude process, not to this hook.
claude = None
pid = os.getppid()
for _ in range(16):
    if pid <= 1:
        break
    if is_claude(pid):
        claude = pid
        break
    parent = ps(pid, "ppid")
    if not parent.isdigit():
        break
    pid = int(parent)
tty = ps(claude, "tty") if claude else ""
if not tty or tty.strip("?") == "":
    raise SystemExit(0)
tty = tty if tty.startswith("/") else "/dev/" + tty

# Carry the flags that decide how the session behaves; the transcript holds the rest.
args = ps(claude, "args").split()[1:]
valued = ("--permission-mode", "--model", "--effort", "--agent", "--settings")
flags = []
index = 0
while index < len(args):
    arg = args[index]
    if arg in ("--dangerously-skip-permissions", "--allow-dangerously-skip-permissions"):
        flags.append(arg)
    elif arg in valued and index + 1 < len(args):
        flags += [arg, args[index + 1]]
        index += 1
    elif arg.split("=", 1)[0] in valued and "=" in arg:
        flags.append(arg)
    index += 1
argv = ["claude", *flags, "--resume", session_id]


def encode(text):
    return base64.b64encode(text.encode("utf-8")).decode("ascii")


def report():
    body = "pid=%d:time=%d:argv=%s:cwd=%s" % (claude, int(time.time()), ",".join(map(encode, argv)), encode(cwd))
    mac = hashlib.sha256((body + ":" + token).encode("utf-8")).hexdigest()
    sequence = ("\x1b]7577;" + body + ":mac=" + mac + "\x1b\\").encode("utf-8")
    if len(sequence) > 2048:
        return
    fd = os.open(tty, os.O_WRONLY | os.O_NOCTTY)
    try:
        os.write(fd, sequence)
    finally:
        os.close(fd)


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


# A new session has no transcript and cannot be resumed yet: report once it exists.
if isinstance(transcript, str) and transcript and not os.path.exists(transcript):
    if os.fork():
        raise SystemExit(0)
    os.setsid()
    if os.fork():
        os._exit(0)
    devnull = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(devnull, fd)
    while alive(claude) and not os.path.exists(transcript):
        time.sleep(5)
    if not alive(claude):
        os._exit(0)
try:
    report()
except OSError:
    pass
PY
fi

[ "${HERDR_ENV:-}" = "1" ] || exit 0
[ -n "${HERDR_SOCKET_PATH:-}" ] || exit 0
[ -n "${HERDR_PANE_ID:-}" ] || exit 0
command -v python3 >/dev/null 2>&1 || exit 0

HERDR_ACTION="$action" HERDR_HOOK_INPUT_FILE="$hook_input_file" python3 - <<'PY'
import json
import os
import random
import socket
import time

source = "herdr:claude"
action = os.environ.get("HERDR_ACTION", "")
pane_id = os.environ.get("HERDR_PANE_ID")
socket_path = os.environ.get("HERDR_SOCKET_PATH")
hook_input_file = os.environ.get("HERDR_HOOK_INPUT_FILE")

if not pane_id or not socket_path:
    raise SystemExit(0)

hook_input = {}
if hook_input_file:
    try:
        with open(hook_input_file, encoding="utf-8") as handle:
            content = handle.read()
        if content.strip():
            hook_input = json.loads(content)
    except Exception:
        hook_input = {}

if "CURSOR_VERSION" in os.environ or "cursor_version" in hook_input:
    raise SystemExit(0)
hook_event_name = str(hook_input.get("hook_event_name") or "")
if hook_event_name != "SessionStart":
    raise SystemExit(0)
is_subagent = bool(hook_input.get("agent_id"))
if is_subagent:
    raise SystemExit(0)
request_id = f"{source}:{int(time.time() * 1000)}:{random.randrange(1_000_000):06d}"
report_seq = time.time_ns()
session_id = hook_input.get("session_id")
agent_session_id = session_id if isinstance(session_id, str) and session_id else None
transcript_path = hook_input.get("transcript_path")
agent_session_path = transcript_path if isinstance(transcript_path, str) and transcript_path else None
session_start_source = hook_input.get("source") if hook_event_name == "SessionStart" else None
if not isinstance(session_start_source, str) or not session_start_source:
    session_start_source = None
if agent_session_id:
    params = {
        "pane_id": pane_id,
        "source": source,
        "agent": "claude",
        "seq": report_seq,
        "agent_session_id": agent_session_id,
    }
    if agent_session_path:
        params["agent_session_path"] = agent_session_path
    if session_start_source:
        params["session_start_source"] = session_start_source
    request = {
        "id": request_id,
        "method": "pane.report_agent_session",
        "params": params,
    }
else:
    raise SystemExit(0)

try:
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    client.settimeout(0.5)
    client.connect(socket_path)
    client.sendall((json.dumps(request) + "\n").encode())
    try:
        client.recv(4096)
    except Exception:
        pass
    client.close()
except Exception:
    pass
PY
