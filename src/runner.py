"""ucnb's Python cell runner. Started by ucnb; talks JSON lines on stdin/stdout.

Request:  {"code": "..."}
Reply:    {"stdout": str, "error": str|null, "text": str|null,
           "arrow": base64 Arrow IPC stream|null, "truncated": bool}

The only way to data is ucnb.sql(), which calls back into ucnb over
loopback with a token that is valid for this process only.
"""
import ast
import base64
import contextlib
import io
import json
import os
import sys
import traceback
import types
import urllib.request

import pyarrow as pa

URL = os.environ.pop("UCNB_PY_URL")
TOKEN = os.environ.pop("UCNB_PY_TOKEN")
MAX_ROWS = int(os.environ.pop("UCNB_MAX_ROWS", "10000"))

# Replies go out on a private copy of stdout; anything else that writes to
# file descriptor 1 (a C library, a child process) lands on stderr instead
# of corrupting the protocol.
_reply = os.fdopen(os.dup(1), "w", encoding="utf-8")
os.dup2(2, 1)
# ucnb writes UTF-8 whatever this platform's default encoding is.
_requests = io.TextIOWrapper(sys.stdin.buffer, encoding="utf-8")
sys.stdin = open(os.devnull)


def sql(query):
    """Run SQL in ucnb (read-only) and return a pyarrow.Table."""
    request = urllib.request.Request(
        URL,
        data=json.dumps({"sql": str(query)}).encode(),
        headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"},
    )
    # No proxy: this is a call to ucnb on this machine.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(request) as response:
            return pa.ipc.open_stream(response.read()).read_all()
    except urllib.error.HTTPError as e:
        try:
            message = json.loads(e.read()).get("error") or str(e)
        except Exception:
            message = str(e)
        raise RuntimeError(message) from None


_module = types.ModuleType("ucnb")
_module.sql = sql
_module.__doc__ = "ucnb.sql(query) runs SQL in ucnb and returns a pyarrow.Table."
sys.modules["ucnb"] = _module
# Cells run as the real __main__ module, so what they define can be pickled.
_main = types.ModuleType("__main__")
sys.modules["__main__"] = _main
_scope = _main.__dict__
_scope["ucnb"] = _module


def _as_table(value):
    """A table to show in the grid, or None if the value is not tabular."""
    if isinstance(value, pa.Table):
        return value
    if isinstance(value, pa.RecordBatch):
        return pa.Table.from_batches([value])
    kind = type(value)
    if kind.__module__.split(".")[0] == "pandas" and kind.__name__ == "DataFrame":
        return pa.Table.from_pandas(value)
    if kind.__module__.split(".")[0] == "polars" and kind.__name__ == "DataFrame":
        return value.to_arrow()
    return None


def _run(code):
    reply = {"stdout": "", "error": None, "text": None, "arrow": None, "truncated": False}
    out = io.StringIO()
    try:
        tree = ast.parse(code, "<cell>")
        # Like a notebook: the value of a final expression is the cell's result.
        last = tree.body.pop() if tree.body and isinstance(tree.body[-1], ast.Expr) else None
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            exec(compile(tree, "<cell>", "exec"), _scope)
            value = eval(compile(ast.Expression(last.value), "<cell>", "eval"), _scope) if last else None
        table = _as_table(value)
        if table is not None:
            reply["truncated"] = table.num_rows > MAX_ROWS
            table = table.slice(0, MAX_ROWS)
            sink = pa.BufferOutputStream()
            with pa.ipc.new_stream(sink, table.schema) as writer:
                writer.write_table(table)
            reply["arrow"] = base64.b64encode(sink.getvalue().to_pybytes()).decode()
        elif value is not None:
            reply["text"] = repr(value)[:100_000]
    except BaseException as e:  # including SystemExit and KeyboardInterrupt: the runner must answer
        lines = traceback.format_exception(type(e), e, e.__traceback__)
        # Drop the runner's own frames; keep the cell's.
        reply["error"] = "".join([lines[0]] + [l for l in lines[1:] if "runner.py" not in l]).strip()
    reply["stdout"] = out.getvalue()[:1_000_000]
    return reply


for line in _requests:
    _reply.write(json.dumps(_run(json.loads(line)["code"])) + "\n")
    _reply.flush()
