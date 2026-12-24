"""A PySpark-style `spark` for ucnb's Python cells, made with SQLFrame.

DataFrame code is turned into DuckDB SQL and run through ucnb.sql(), so
ucnb stays the only way to data and everything is read-only. There is no
Spark here: what SQLFrame cannot express as SQL does not work.
"""
import threading

from sqlframe.base.session import _BaseSession
from sqlframe.base.util import normalize_string, safe_parse_identifier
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
        columns = [self._values(c) for c in self._table.columns]
        return list(zip(*columns)) if columns else []

    @staticmethod
    def _values(column):
        """A column as Python values, the way DuckDB's own Python client gives them."""
        import pyarrow

        # Maps as dictionaries, so row["attributes"]["key"] works.
        try:
            values = column.to_pylist(maps_as_pydicts="lossy")
        except TypeError:
            # A map whose keys cannot be dictionary keys (lists, say) stays as pairs.
            values = column.to_pylist()
        if pyarrow.types.is_decimal(column.type) and column.type.scale == 0:
            # A whole number too big for 64 bits (a sum of BIGINTs) arrives as a decimal.
            # As an int it stays exact; left as a Decimal, SQLFrame would make it a float.
            values = [None if v is None else int(v) for v in values]
        return values

    def fetch_arrow_table(self):
        return self._table

    def fetch_record_batch(self, batch_size):
        import pyarrow

        return pyarrow.RecordBatchReader.from_batches(self._table.schema, self._table.to_batches(max_chunksize=batch_size))


class _Connection:
    """The few database calls SQLFrame makes, each answered by ucnb.sql().

    The last result is kept per thread: SQLFrame runs a query and then reads
    "the last result", and a cell's threads must not read each other's.
    """

    def __init__(self, run):
        self._run, self._mine = run, threading.local()

    @property
    def _last(self):
        return getattr(self._mine, "last", None)

    def cursor(self):
        return self

    def forget(self):
        """Let go of this thread's last result, so it is not kept between cells."""
        self._mine.last = None

    def close(self):
        pass

    def execute(self, sql, *args):
        self._mine.last = _Result(self._run(sql))
        return self._mine.last

    sql = execute

    def fetchall(self):
        return self._last.fetchall() if self._last else []

    def fetch_arrow_table(self):
        return self._last.fetch_arrow_table()

    @property
    def description(self):
        return self._last.description if self._last else None


_ASCII_LOWER = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")


def _fold(name):
    return name.translate(_ASCII_LOWER)


class _Catalog(DuckDBCatalog):
    def get_columns(self, table):
        # One row whatever the table's width, so a wide table is not cut by max_rows.
        table = self.ensure_table(table)
        described = self.session._run(
            "SELECT list(column_name) AS names, list(column_type) AS types FROM (DESCRIBE %s)" % table.sql(dialect="duckdb")
        )
        names, types = (described.column(c)[0].as_py() or [] for c in ("names", "types"))

        def column(raw):
            # One identifier, whatever is in the name: `a.b` is a column, not `b` of `a`.
            identifier = safe_parse_identifier(raw, dialect=self.session.execution_dialect)
            identifier._meta = {"case_sensitive": True}
            return normalize_string(identifier, from_dialect="execution", to_dialect="output")

        return {column(n): exp.DataType.build(t, dialect="duckdb") for n, t in zip(names, types)}

    def _full(self, table):
        """`table` under its whole name, `catalog.schema.table`, as DuckDB would resolve it.

        Every table is remembered under that one form, so `t` and
        `catalog.schema.t` can be mixed freely and are the same table.
        """
        table = self.ensure_table(table)
        parts = [part.name for part in table.parts]
        if len(parts) >= 3:
            return table
        here = self.session._run("SELECT current_database() AS c, current_schema() AS s")
        catalog, schema = here.column("c")[0].as_py(), here.column("s")[0].as_py()
        if len(parts) == 2:
            # `a.t` is a table in catalog `a` if there is such a catalog, else in schema `a` here.
            # shortcut: assumes that catalog's schema is `main`; give all three parts otherwise.
            # Names are matched as DuckDB matches them: A-Z and a-z are the same, nothing else is.
            catalogs = self.session._run("SELECT list(database_name) AS names FROM duckdb_databases()")
            found = [n for n in catalogs.column("names")[0].as_py() or [] if _fold(n) == _fold(parts[0])]
            catalog, schema = (found[0], "main") if found else (catalog, parts[0])
        return exp.table_(parts[-1], db=schema, catalog=catalog, quoted=True)

    def get_columns_from_schema(self, table):
        return super().get_columns_from_schema(self._full(table))

    def add_table(self, table, column_mapping=None, **kwargs):
        table = self._full(table)
        if column_mapping is not None:
            return super().add_table(table, column_mapping, **kwargs)
        # Described on every lookup, not remembered from the last one: the table may have
        # been replaced since (ucnb.table(), a SQL cell).
        fresh = {
            normalize_string(name, from_dialect="output", to_dialect="input", is_column=True): normalize_string(
                kind.sql(dialect=self.session.output_dialect), from_dialect="output", to_dialect="input", is_datatype=True
            )
            for name, kind in self.get_columns(table).items()
        }
        dialect = self.session.input_dialect
        self._quoted_columns[table] = [
            column.this.name for column in (exp.to_column(name, dialect=dialect) for name in fresh) if column.this.quoted
        ]
        self._schema.add_table(table, fresh, dialect=dialect)


class _Session(DuckDBSession):
    _catalog = _Catalog

    def __init__(self, run=None, **kwargs):
        if not hasattr(self, "_conn"):
            self.eager_validation = False
            self._run = run
            self._dialect = None
            _BaseSession.__init__(self, _Connection(run))

    # Per thread, like the connection's: see `_Connection`.
    @property
    def _last_result(self):
        return self._conn._last

    @_last_result.setter
    def _last_result(self, value):
        pass

    @classmethod
    def _to_row(cls, columns, values):
        # As PySpark does: a DECIMAL stays a Decimal. SQLFrame's own row builder makes it a
        # float, which is no way to hand back money.
        from sqlframe.base.types import Row

        row = Row(*[cls._to_value(value) for value in values])
        row.__fields__ = columns
        return row

    def sql(self, sqlQuery, *args, **kwargs):
        # SQLFrame expands `*` and checks names against the columns it remembers, so
        # describe the tables this query names again first: one may have been replaced.
        try:
            tree = parse_one(sqlQuery, dialect=self.input_dialect) if isinstance(sqlQuery, str) else sqlQuery
            for table in tree.find_all(exp.Table):
                if not isinstance(table.this, exp.Identifier):
                    continue  # a table function, such as range()
                bare = not table.db and not table.catalog
                if bare and table.name.lower() in {v.lower() for v in self.temp_views}:
                    continue
                # A name that is a CTE here is described too if a table of that name exists:
                # harmless, and it avoids working out which scope each name is seen from.
                try:
                    self.catalog.add_table(exp.table_(table.name, db=table.db or None, catalog=table.catalog or None))
                except Exception:
                    pass  # a missing table is for the query itself to report
        except Exception:
            pass  # SQL this cannot parse is for SQLFrame to report
        return super().sql(sqlQuery, *args, **kwargs)

    def range(self, start, end=None, step=1, numPartitions=None):
        # As a query, so a limit or filter applies before any rows exist
        # (SQLFrame's own builds every row as a Python list first).
        if end is None:
            start, end = 0, start
        return self.sql("SELECT range AS id FROM range(%d, %d, %d)" % (int(start), int(end), int(step)))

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


def session(run, max_rows):
    """A `spark` whose every query goes through `run(sql) -> pyarrow.Table`."""
    show = DuckDBDataFrame.show

    def capped_show(self, n=20, *args, **kwargs):
        # show() is for looking: never ask for more rows than ucnb hands over.
        return show(self, min(n, max_rows), *args, **kwargs)

    DuckDBDataFrame.show = capped_show
    return _Session(run)
