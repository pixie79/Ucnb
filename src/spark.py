"""A PySpark-style `spark` for ucnb's Python cells, made with SQLFrame.

DataFrame code is turned into DuckDB SQL and run through ucnb.sql(), so
ucnb stays the only way to data and everything is read-only. There is no
Spark here: what SQLFrame cannot express as SQL does not work.
"""
from sqlframe.base.session import _BaseSession
from sqlframe.duckdb.dataframe import DuckDBDataFrame
from sqlframe.duckdb.session import DuckDBSession
from sqlglot import exp, parse_one
from sqlglot.dialects import DuckDB

try:  # DuckDB 2's lambda syntax, where this SQLFrame has it
    from sqlframe.duckdb.session import _DuckDBV2 as _Dialect
except ImportError:
    _Dialect = DuckDB


class _Result:
    def __init__(self, table):
        self._table = table
        self.description = [(f.name, str(f.type), None, None, None, None, None) for f in table.schema]

    def fetchall(self):
        columns = [c.to_pylist() for c in self._table.columns]
        return list(zip(*columns)) if columns else []

    def fetch_arrow_table(self):
        return self._table


class _Connection:
    """The few database calls SQLFrame makes, each answered by ucnb.sql()."""

    def __init__(self, run):
        self._run, self._last = run, None

    def cursor(self):
        return self

    def close(self):
        pass

    def execute(self, sql, *args):
        self._last = _Result(self._run(sql))
        return self._last

    sql = execute

    def fetchall(self):
        return self._last.fetchall() if self._last else []

    def fetch_arrow_table(self):
        return self._last.fetch_arrow_table()

    @property
    def description(self):
        return self._last.description if self._last else None


class _Session(DuckDBSession):
    def __init__(self, run=None, **kwargs):
        if not hasattr(self, "_conn"):
            self.eager_validation = False
            self._run = run
            self._dialect = None
            _BaseSession.__init__(self, _Connection(run))
            self._last_result = None

    def _to_sql(self, sql, **kwargs):
        if self._dialect is None:
            # Ask ucnb which DuckDB it runs, so the SQL is written for that version.
            version = self._run("SELECT version() AS v").column("v")[0].as_py().lstrip("v")
            self._dialect = _Dialect(version=version)
        kwargs.setdefault("dialect", self._dialect)
        text = _BaseSession._to_sql(self, sql, **kwargs)
        if " -> " in text:
            parsed = parse_one(text, dialect="duckdb")
            if parsed.find(exp.Lambda):
                return parsed.sql(dialect=self._dialect)
        return text


# Through Arrow, not pandas' own database reader, which does not know this connection.
DuckDBDataFrame.toPandas = lambda self: self.toArrow().to_pandas()


def session(run):
    """A `spark` whose every query goes through `run(sql) -> pyarrow.Table`."""
    return _Session(run)
