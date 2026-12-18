# SPDX-License-Identifier: GPL-3.0-or-later
"""A worker's server: runs the code `gg art` sends, inside a headless Blender.

`gg art` starts it as

    blender --background --factory-startup --python-exit-code 1 --python serve.py

with two variables in its environment:

- `GG_ART_TOKEN`, the secret every request must carry, kept out of the command line, which any
  user's `ps` shows.
- `GG_ART_PORT_FILE`, where it writes the loopback port it listens on, once listening.

Each connection carries one request and its reply, each UTF-8 JSON followed by a NUL byte:

    {"token": "...", "op": "run", "code": "...", "args": {...}}
    {"token": "...", "op": "run", "path": "/abs/recipe.py", "args": {...}}
    {"token": "...", "op": "ping"}
    {"token": "...", "op": "quit"}

`run` executes the code, or the file at `path`, with these globals: `bpy`; `gg`, this folder's
`gg_blender`; `args`, the request's object; and `result`, None until the code sets it. The reply
is

    {"ok": true, "result": ..., "stdout": "...", "stderr": "...", "seconds": 0.1}
    {"ok": false, "error": {"type": "...", "message": "...", "traceback": "..."}, ...}

`result` is JSON, with `repr` for any value JSON can't hold. A file run starts from an empty
Blender file (`gg.empty()`); a `code` run keeps Blender's data from the request before, unless
`"empty": true` asks to empty it. Python's globals never persist. A file's folder is on `sys.path`
while it runs, and the modules imported from that folder are forgotten after it, so an edited
module is read anew. `gg_blender` is read anew whenever one of its files changed.

Requests are served one at a time. A request still running can't be interrupted: `gg art` stops
the worker instead.
"""

import contextlib
import hmac
import io
import json
import math
import os
import socket
import sys
import time
import traceback

import bpy

SERVE_FILE = os.path.abspath(__file__)
HERE = os.path.dirname(SERVE_FILE)
LIBRARY = os.path.join(HERE, "gg_blender")
# A request larger than this is refused, so a stray client can't fill memory.
MOST_BYTES = 256 << 20
# How long a client has to send its whole request once connected.
READ_SECONDS = 30.0


def read_message(conn):
    """Reads one NUL-terminated message, or None if the client closed early."""
    chunks = []
    size = 0
    while True:
        chunk = conn.recv(1 << 20)
        if not chunk:
            return None
        end = chunk.find(b"\0")
        if end >= 0:
            if size + end > MOST_BYTES:
                raise ValueError(f"a request over {MOST_BYTES} bytes")
            chunks.append(chunk[:end])
            return b"".join(chunks)
        chunks.append(chunk)
        size += len(chunk)
        if size > MOST_BYTES:
            raise ValueError(f"a request over {MOST_BYTES} bytes")


def _sanitize_json(value, seen=None):
    """Replaces non-finite floats with their `repr`, so `json.dumps` never emits NaN or Infinity."""
    if isinstance(value, float):
        return value if math.isfinite(value) else repr(value)
    if isinstance(value, dict):
        if seen is None:
            seen = set()
        marker = id(value)
        if marker in seen:
            raise ValueError("circular reference in reply")
        seen.add(marker)
        try:
            return {
                (repr(key) if isinstance(key, float) and not math.isfinite(key) else key): (
                    _sanitize_json(item, seen)
                )
                for key, item in value.items()
            }
        finally:
            seen.remove(marker)
    if isinstance(value, (list, tuple)):
        if seen is None:
            seen = set()
        marker = id(value)
        if marker in seen:
            raise ValueError("circular reference in reply")
        seen.add(marker)
        try:
            return [_sanitize_json(item, seen) for item in value]
        finally:
            seen.remove(marker)
    return value


def encode_reply(reply):
    """Encodes `reply` as RFC 8259 JSON bytes followed by NUL, rejecting NaN and Infinity."""
    try:
        text = json.dumps(reply, default=repr, allow_nan=False)
    except ValueError:
        try:
            text = json.dumps(_sanitize_json(reply), default=repr, allow_nan=False)
        except Exception as error:
            text = _encode_error_reply(reply, error)
    except Exception as error:
        text = _encode_error_reply(reply, error)
    return text.encode("utf-8") + b"\0"


def _encode_error_reply(reply, error):
    fallback = {
        "ok": False,
        "error": {
            "type": type(error).__name__,
            "message": f"reply couldn't be encoded as JSON: {error}",
            "traceback": "",
        },
    }
    if isinstance(reply, dict):
        for key in ("stdout", "stderr"):
            if isinstance(reply.get(key), str):
                fallback[key] = reply[key]
        seconds = reply.get("seconds")
        if isinstance(seconds, (int, float)) and not isinstance(seconds, bool) and math.isfinite(seconds):
            fallback["seconds"] = seconds
    return json.dumps(fallback, allow_nan=False)


def send(conn, reply):
    conn.sendall(encode_reply(reply))


class Library:
    """Keeps `gg_blender` imported, reading it anew when one of its files changes."""

    def __init__(self):
        self.stamp = None

    def files_stamp(self):
        stamp = []
        for root, _, names in os.walk(LIBRARY):
            for name in sorted(names):
                if name.endswith(".py"):
                    path = os.path.join(root, name)
                    stamp.append((path, os.stat(path).st_mtime_ns))
        return stamp

    def module(self):
        stamp = self.files_stamp()
        if stamp != self.stamp:
            for name in [n for n in sys.modules if n == "gg_blender" or n.startswith("gg_blender.")]:
                del sys.modules[name]
            self.stamp = stamp
        import gg_blender

        return gg_blender


def forget_modules_under(folder):
    """Drops the modules imported from `folder`, so the next run reads them anew.

    Never drops `__main__`, `serve.py` itself, or `gg_blender` (whose reloads `Library` tracks).
    """
    folder = os.path.join(os.path.abspath(folder), "")
    for name, module in list(sys.modules.items()):
        if (
            name in ("__main__", __name__)
            or name == "gg_blender"
            or name.startswith("gg_blender.")
        ):
            continue
        path = getattr(module, "__file__", None)
        if not isinstance(path, (str, os.PathLike)):
            continue
        resolved = os.path.abspath(path)
        if resolved == SERVE_FILE:
            continue
        if resolved.startswith(folder):
            del sys.modules[name]


def run(request, library):
    code = request.get("code")
    path = request.get("path")
    if (code is None) == (path is None):
        raise ValueError("a `run` request gives either `code` or `path`")
    if path is not None:
        path = os.path.abspath(path)
        with open(path, encoding="utf-8") as file:
            code = file.read()
    name = path or "<code>"
    gg = library.module()
    if request.get("empty", path is not None):
        gg.empty()
        use_gpu()
    scope = {
        "__name__": "__gg_art__",
        "__file__": path,
        "bpy": bpy,
        "gg": gg,
        "args": request.get("args") or {},
        "result": None,
    }
    folder = os.path.dirname(path) if path else None
    if folder:
        sys.path.insert(0, folder)
    try:
        exec(compile(code, name, "exec"), scope)
    finally:
        if folder:
            if folder in sys.path:
                sys.path.remove(folder)
            forget_modules_under(folder)
    return scope["result"]


def serve_one(conn, token, library):
    """Serves one connection; returns False once asked to quit."""
    raw = read_message(conn)
    if raw is None:
        return True
    request = json.loads(raw)
    if not isinstance(request, dict):
        send(
            conn,
            {
                "ok": False,
                "error": {"type": "request", "message": "a request must be a JSON object"},
            },
        )
        return True
    provided = request.get("token")
    if not isinstance(provided, str) or not hmac.compare_digest(provided.encode(), token.encode()):
        send(conn, {"ok": False, "error": {"type": "token", "message": "a wrong token"}})
        return True
    op = request.get("op")
    if op == "ping":
        send(conn, {"ok": True, "result": ping()})
        return True
    if op == "quit":
        send(conn, {"ok": True, "result": None})
        return False
    if op != "run":
        send(conn, {"ok": False, "error": {"type": "op", "message": f"no op {op!r}"}})
        return True
    out, err = io.StringIO(), io.StringIO()
    started = time.perf_counter()
    reply = {}
    conn.settimeout(None)
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            result = run(request, library)
        reply = {"ok": True, "result": result}
    except BaseException as error:  # noqa: BLE001 — a request's error, even SystemExit, is its reply
        reply = {
            "ok": False,
            "error": {
                "type": type(error).__name__,
                "message": str(error),
                "traceback": script_traceback(error),
            },
        }
    reply["stdout"] = out.getvalue()
    reply["stderr"] = err.getvalue()
    reply["seconds"] = round(time.perf_counter() - started, 4)
    send(conn, reply)
    return True


def script_traceback(error):
    """The error's traceback from the script's own frames on, without this server's."""
    tb = error.__traceback__
    while tb is not None and tb.tb_frame.f_code.co_filename == os.path.abspath(__file__):
        tb = tb.tb_next
    return "".join(traceback.format_exception(type(error), error, tb))


def ping():
    cycles = bpy.context.preferences.addons["cycles"].preferences
    return {
        "pid": os.getpid(),
        "blender": bpy.app.version_string,
        "gpu": [d.name for d in cycles.devices if d.use and d.type != "CPU"],
        "objects": len(bpy.data.objects),
        "file": bpy.data.filepath,
    }


def use_gpu():
    """Turns on every GPU Cycles finds, for this session alone: factory startup saves no preferences."""
    cycles = bpy.context.preferences.addons["cycles"].preferences
    for kind in ("METAL", "OPTIX", "CUDA", "HIP", "ONEAPI"):
        try:
            cycles.compute_device_type = kind
        except TypeError:
            continue
        cycles.refresh_devices()
        found = [d for d in cycles.devices if d.type == kind]
        if found:
            for device in cycles.devices:
                device.use = device.type == kind
            return
    cycles.compute_device_type = "NONE"


def main():
    token = os.environ.get("GG_ART_TOKEN")
    port_file = os.environ.get("GG_ART_PORT_FILE")
    if not token or not port_file:
        raise SystemExit("serve.py: GG_ART_TOKEN and GG_ART_PORT_FILE must be set")
    sys.path.insert(0, HERE)
    library = Library()
    library.module().empty()
    use_gpu()
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(8)
    # Written whole, then renamed, so `gg art` never reads half a port.
    partial = port_file + ".partial"
    with open(partial, "w", encoding="utf-8") as file:
        file.write(str(listener.getsockname()[1]))
    os.replace(partial, port_file)
    print(f"serve.py: listening on {listener.getsockname()[1]}", flush=True)
    serving = True
    while serving:
        conn, _ = listener.accept()
        with conn:
            conn.settimeout(READ_SECONDS)
            try:
                serving = serve_one(conn, token, library)
            except (OSError, ValueError) as error:
                print(f"serve.py: a connection failed: {error}", flush=True)
    listener.close()
    print("serve.py: asked to quit", flush=True)


if __name__ == "__main__":
    main()
