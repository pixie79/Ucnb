"""ucnb's Python cell runner. Started by ucnb; talks JSON lines on stdin/stdout.

Request:  {"code": "...", "sqldf": revision of the last SQL cell's result | null}
Reply:    {"stdout": str, "error": str|null, "text": str|null,
           "arrow": base64 Arrow IPC stream|null, "truncated": bool}

The only way to data is ucnb.sql(), which calls back into ucnb over
loopback with a token that is valid for this process only. ucnb.table()
hands a table back, as a local table that later SQL cells can read.
"""
import ast
import base64
import contextlib
import io
import json
import os
import re
import sys
import threading
import traceback
import types
import urllib.request

import pyarrow as pa

URL = os.environ.pop("UCNB_PY_URL")
TOKEN = os.environ.pop("UCNB_PY_TOKEN")
MAX_ROWS = int(os.environ.pop("UCNB_MAX_ROWS", "10000"))
# "1": give cells a `spark`. Empty: not switched on. Anything else: why it could not be.
SPARK = os.environ.pop("UCNB_SPARK", "")
# ucnb's own process id. Taken out of the environment here, like the rest, so no cell sees it.
UCNB_PID = int(os.environ.pop("UCNB_PID", "0"))
# This process's private folder; ucnb picks up tables left here by name.
DIR = os.path.dirname(os.path.abspath(__file__))

# Replies go out on a private copy of stdout; anything else that writes to
# file descriptor 1 (a C library, a child process) lands on stderr instead
# of corrupting the protocol.
_reply = os.fdopen(os.dup(1), "w", encoding="utf-8")
os.dup2(2, 1)
# ucnb writes UTF-8 whatever this platform's default encoding is.
_requests = io.TextIOWrapper(sys.stdin.buffer, encoding="utf-8")
sys.stdin = open(os.devnull)


def _end_with_ucnb():
    """Stop when ucnb has gone, even in the middle of a cell.

    ucnb ends this process when it stops normally. A job that hits its time
    limit ends at once and cannot, and a busy cell never reads the closed
    pipe, so watch for the parent changing (the sign of being orphaned).
    On Linux the kernel also ends this process the moment ucnb dies, which
    covers what this thread cannot: native code holding the interpreter lock.
    """
    import time

    # ucnb's own id, not whoever the parent is by now: ucnb may already have gone.
    parent = UCNB_PID or os.getppid()
    while os.getppid() == parent:
        time.sleep(1)
    os._exit(1)


if os.name == "posix":
    threading.Thread(target=_end_with_ucnb, daemon=True).start()


def _call(path, body, info=None):
    request = urllib.request.Request(
        URL.rsplit("/", 1)[0] + path,
        data=json.dumps(body).encode(),
        headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"},
    )
    # No proxy: this is a call to ucnb on this machine.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(request) as response:
            if info is not None:
                info["truncated"] = response.headers.get("x-ucnb-truncated") == "1"
            return response.read()
    except urllib.error.HTTPError as e:
        try:
            message = json.loads(e.read()).get("error") or str(e)
        except Exception:
            message = str(e)
        raise RuntimeError(message) from None


def sql(query):
    """Run SQL in ucnb (read-only) and return a pyarrow.Table."""
    return pa.ipc.open_stream(_call("/sql", {"sql": str(query)})).read_all()


def table(name, data):
    """Make `data` (a pyarrow, pandas or polars table) readable by SQL cells as `name`.

    Like createOrReplaceTempView: the table is local to ucnb, replaces one
    of the same name, and is gone when ucnb stops. Nothing is written to
    Unity Catalog.
    """
    if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,62}", name):
        raise ValueError("a table name is letters, digits and _ only, and does not start with a digit")
    converted = _as_table(data)
    if converted is None:
        raise TypeError("ucnb.table() takes a pyarrow, pandas or polars table, not " + type(data).__name__)
    import pyarrow.parquet

    path = os.path.join(DIR, name + ".parquet")
    # One at a time: two threads giving the same name would share this file.
    with _table_lock:
        pyarrow.parquet.write_table(converted, path)
        try:
            _call("/table", {"name": name})
        finally:
            if os.path.exists(path):
                os.remove(path)


_table_lock = threading.Lock()


_module = types.ModuleType("ucnb")
_module.sql = sql
_module.table = table
_module.__doc__ = (
    "ucnb.sql(query) runs SQL in ucnb and returns a pyarrow.Table. "
    "ucnb.table(name, data) makes a table that SQL cells can read."
)
sys.modules["ucnb"] = _module
# Cells run as the real __main__ module, so what they define can be pickled.
_main = types.ModuleType("__main__")
sys.modules["__main__"] = _main
_scope = _main.__dict__
_scope["ucnb"] = _module


def _as_table(value, shown=False):
    """`value` as a pyarrow.Table, or None if it is not tabular.

    `shown`: it is only being displayed, so a query need not fetch more
    rows than the grid will hold.
    """
    if isinstance(value, _NoSpark):
        return None
    if type(value).__module__.startswith("sqlframe.") and hasattr(value, "toArrow"):
        if not shown:
            return value.toArrow()
        # Only to look at: ucnb cuts it at max_rows and says whether there was more.
        # For this thread alone, so a query another thread is computing with is never cut.
        _preview.on, _preview.cut = True, False
        try:
            return value.toArrow()
        finally:
            _preview.on = False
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


class _NoSpark:
    """Stands in for `spark` when it is not available; says why when used."""

    def __init__(self, why):
        self._why = why

    def __getattr__(self, name):
        if name.startswith("__") or name == "_why":
            raise AttributeError(name)
        raise RuntimeError("spark: " + self._why)

    def __repr__(self):
        return "<spark unavailable: %s>" % self._why


class _Preview(threading.local):
    """Whether this thread is only displaying a result, and whether ucnb cut the last one."""

    on = False
    cut = False


_preview = _Preview()


def _spark_sql(query):
    """What `spark` runs its SQL with: ucnb.sql(), or a capped look when only displaying."""
    if not _preview.on:
        return sql(query)
    info = {}
    table = pa.ipc.open_stream(_call("/preview", {"sql": str(query)}, info)).read_all()
    _preview.cut = info["truncated"]
    return table


def _make_spark():
    if not SPARK:
        return _NoSpark("not switched on. Set spark = true under [python] in ucnb's config; it runs PySpark-style code as SQL")
    if SPARK != "1":
        return _NoSpark(SPARK)
    try:
        import ucnb_spark

        return ucnb_spark.session(_spark_sql, MAX_ROWS)
    except Exception as e:  # a SQLFrame this shim does not fit must not take Python cells down with it
        return _NoSpark("could not be set up with the installed SQLFrame (%s: %s)" % (type(e).__name__, e))


_scope["spark"] = _make_spark()
_displayed = None


def display(value):
    """Like Databricks: show a table as the cell's result. Anything else is printed."""
    global _displayed
    if threading.current_thread() is not threading.main_thread():
        # A cell's result is set by the cell, not by a thread an earlier cell left running.
        print(value)
        return
    # Each table's own answer: not left over from the one displayed before it.
    _preview.cut = False
    table = _as_table(value, shown=True)
    if table is None:
        print(value)
    else:
        _displayed = (table, _preview.cut)


_scope["display"] = display
_sqldf_rev = None


class _NoSqldf:
    """Stands in for `_sqldf` when there is no result to give; says why when used."""

    def __init__(self, why):
        self._why = why

    def __getattr__(self, name):
        if name.startswith("__") or name == "_why":
            raise AttributeError(name)
        raise RuntimeError("_sqldf: " + self._why)

    def __repr__(self):
        return "<_sqldf unavailable: %s>" % self._why


def _load_sqldf(rev):
    """Like Databricks: `_sqldf` is the result of the last SQL cell that ran.

    `rev` changes each time a SQL cell runs, so this is the result the user
    saw, fetched once and never a re-run of the query.
    """
    global _sqldf_rev
    if rev == _sqldf_rev:
        return
    _sqldf_rev = rev
    if rev is None:
        # ucnb keeps only the newest few notebooks' results; an old table must not pass for current.
        _scope["_sqldf"] = _NoSqldf("this notebook's last SQL result is no longer kept; run the SQL cell again")
        return
    try:
        _scope["_sqldf"] = pa.ipc.open_stream(_call("/sqldf", {})).read_all()
    except RuntimeError as e:
        _scope["_sqldf"] = _NoSqldf(str(e))


def _run(code, sqldf=None):
    global _displayed
    reply = {"stdout": "", "error": None, "text": None, "arrow": None, "truncated": False}
    out = io.StringIO()
    _displayed = None
    try:
        _load_sqldf(sqldf)
        tree = ast.parse(code, "<cell>")
        # Like a notebook: the value of a final expression is the cell's result.
        last = tree.body.pop() if tree.body and isinstance(tree.body[-1], ast.Expr) else None
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            exec(compile(tree, "<cell>", "exec"), _scope)
            value = eval(compile(ast.Expression(last.value), "<cell>", "eval"), _scope) if last else None
        _preview.cut = False
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            table = _as_table(value, shown=True)
        cut = _preview.cut
        if table is None and _displayed is not None:
            # The last display() of the cell, when the cell does not end in a table itself.
            table, cut = _displayed
        if table is not None:
            reply["truncated"] = cut or table.num_rows > MAX_ROWS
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
    _displayed = None  # not held on to between cells
    if not isinstance(_scope.get("spark"), _NoSpark) and hasattr(getattr(_scope.get("spark"), "_conn", None), "forget"):
        _scope["spark"]._conn.forget()
    return reply


for line in _requests:
    _request = json.loads(line)
    _reply.write(json.dumps(_run(_request["code"], _request.get("sqldf"))) + "\n")
    _reply.flush()
