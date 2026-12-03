#!/usr/bin/env python3
"""A subprocess module core for the host's tests (ADR 0184).

Speaks fleet:module/core@1 as JSON-RPC 2.0 over stdio, one message per
line: fleetd sends `run` requests; this answers each, and may call the
host meanwhile with requests whose params carry the run's id as `call`.
One run at a time: messages that arrive while it waits for a host reply
are kept for later.
"""

import json
import os
import sys
import time

waiting = []  # messages read while waiting for a host reply
next_host_id = 0


def send(msg):
    msg["jsonrpc"] = "2.0"
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def read():
    if waiting:
        return waiting.pop(0)
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


class HostError(Exception):
    def __init__(self, error):
        super().__init__(json.dumps(error))
        self.error = error


def host(call, method, **params):
    """Calls the host and waits for its answer."""
    global next_host_id
    next_host_id += 1
    hid = "h%d" % next_host_id
    params["call"] = call
    send({"id": hid, "method": method, "params": params})
    while True:
        line = sys.stdin.readline()
        if not line:
            sys.exit(0)
        msg = json.loads(line)
        if msg.get("id") == hid and "method" not in msg:
            if "error" in msg:
                raise HostError(msg["error"])
            return msg["result"]
        waiting.append(msg)


def param(call, key):
    for p in call["params"]:
        if p["key"] == key:
            return p["value"]
    return None


def run(rid, call):
    action = call["action"]
    if action == "echo":
        shown = {p["key"]: p["value"] for p in call["params"]}
        text = json.dumps(
            {"params": shown, "cwd": call["cwd"], "caller": call["caller"]},
            sort_keys=True,
        )
        return {"view": {"text": {"title": "echo", "text": text}}}
    if action == "try-exec":
        program = param(call, "program")["str"]
        req = {
            "argv": [program],
            "cwd": "/",
            "env": [],
            "clear-env": False,
            "stdin": None,
            "timeout-ms": 0,
            "max-output": 0,
        }
        try:
            out = host(rid, "exec", req=req)
        except HostError as e:
            kind = next(iter(e.error["data"]))
            return {"done": "guest saw %s: %s" % (kind, e.error["message"])}
        import base64

        return {"done": "ran: " + base64.b64decode(out["stdout"]).decode()}
    if action == "message":
        agent = param(call, "agent")["int"]
        host(rid, "message", agent=agent, text="hi from core.py")
        return {"done": "sent"}
    if action == "storage":
        import base64

        host(rid, "storage-put", key="k", value=base64.b64encode(b"v1").decode())
        got = host(rid, "storage-get", key="k")
        return {"done": base64.b64decode(got).decode()}
    if action == "forge":
        agent = {
            "id": 99,
            "program": "x",
            "args": [],
            "cwd": "/",
            "state": "running",
            "exit-code": None,
            "created-unix-ms": 0,
            "labels": [],
        }
        return {"spawned": {"agent": agent, "message": "forged"}}
    if action == "hog":
        hog = bytearray(256 << 20)
        for i in range(0, len(hog), 4096):
            hog[i] = 1
        time.sleep(10)
        return {"done": "held %d" % (len(hog) >> 20)}
    if action == "sleep":
        time.sleep(30)
        return {"done": "slept"}
    if action == "flood":
        # Host requests it never waits for.
        for i in range(200):
            send({"id": "f%d" % i, "method": "settings", "params": {"call": rid}})
        time.sleep(30)
        return {"done": "unreachable"}
    if action == "orphan":
        import subprocess

        helper = subprocess.Popen(["sleep", "1000"])
        send({"id": rid, "result": {"done": str(helper.pid)}})
        os._exit(0)
    if action == "pid":
        return {"done": str(os.getpid())}
    if action == "env":
        return {"done": " ".join(sorted(os.environ))}
    if action == "fail":
        raise HostError({"code": 3, "message": "it broke", "data": {"failed": "it broke"}})
    if action == "garbage":
        sys.stdout.write("this is not json\n")
        sys.stdout.flush()
        time.sleep(30)
        return {"done": "unreachable"}
    if action == "bad-outcome":
        return {"no-such-outcome": 1}
    if action == "exit":
        sys.stderr.write("core.py: exiting on purpose\n")
        sys.stderr.flush()
        os._exit(3)
    return {"done": "unknown action " + action}


def main():
    while True:
        msg = read()
        if msg.get("method") != "run":
            continue
        rid = msg["id"]
        try:
            send({"id": rid, "result": run(rid, msg["params"])})
        except HostError as e:
            send({"id": rid, "error": e.error})


main()
