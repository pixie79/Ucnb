"""A PySpark-style `spark` for ucnb's Python cells, made with SQLFrame.

DataFrame code is turned into DuckDB SQL and run through ucnb.sql(), so
ucnb stays the only way to data and everything is read-only. There is no
Spark here: what SQLFrame cannot express as SQL does not work.
"""
from sqlframe.base.session import _BaseSession
from sqlframe.base.util import normalize_string
from sqlframe.duckdb.catalog import DuckDBCatalog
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

    def fetch_record_batch(self, batch_size):
        import pyarrow

        return pyarrow.RecordBatchReader.from_batches(self._table.schema, self._table.to_batches(max_chunksize=batch_size))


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


class _Catalog(DuckDBCatalog):
    def get_columns(self, table):
        # One row whatever the table's width, so a wide table is not cut by max_rows.
        table = self.ensure_table(table)
        described = self.session._run(
            "SELECT list(column_name) AS names, list(column_type) AS types FROM (DESCRIBE %s)" % table.sql(dialect="duckdb")
        )
        names, types = (described.column(c)[0].as_py() or [] for c in ("names", "types"))
        return {n: exp.DataType.build(t, dialect="duckdb") for n, t in zip(names, types)}

    def add_table(self, table, column_mapping=None, **kwargs):
        table = self.ensure_table(table)
        if column_mapping is not None or not self._schema.find(table):
            return super().add_table(table, column_mapping, **kwargs)
        # Known already, but it may have been replaced since (ucnb.table(), a SQL cell):
        # describe it again and overwrite what was remembered.
        fresh = {
            normalize_string(name, from_dialect="output", to_dialect="input", is_column=True): normalize_string(
                kind.sql(dialect=self.session.output_dialect), from_dialect="output", to_dialect="input", is_datatype=True
            )
            for name, kind in self.get_columns(table).items()
        }
        self._quoted_columns[table] = [
            column.this.name
            for column in (exp.to_column(name, dialect=self.session.input_dialect) for name in fresh)
            if column.this.quoted
        ]
        # The schema holds every table at one depth of naming (`t` or `catalog.schema.t`),
        # set by the first one looked up; write this one at that depth.
        depth = self._schema.depth()
        if len(table.parts) < depth:
            # shortcut: known under a fuller name than given here, so left as remembered;
            # look it up by its full name to refresh it.
            return
        dialect = self.session.input_dialect
        known_as = exp.to_table(".".join(p.sql(dialect=dialect) for p in table.parts[-depth:]), dialect=dialect)
        self._schema.add_table(known_as, fresh, dialect=dialect)


class _Session(DuckDBSession):
    _catalog = _Catalog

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
