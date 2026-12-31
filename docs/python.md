# Python cells

Python and PySpark-style code beside SQL, with ucnb as the only way to the data.

Off by default. Switch them on in the config, and install
[uv](https://docs.astral.sh/uv/):

```toml
[python]
enabled = true
packages = ["pandas", "numpy"]
```

A Python cell keeps its variables from cell to cell, like a notebook.
Data is reached through ucnb:

```python
import ucnb
t = ucnb.sql("SELECT sport, stake FROM prod_main.bets.settled WHERE day = '2026-12-23'")
total = 0
for row in t.to_pylist():
    total += row["stake"]
total
```

- `ucnb.sql()` returns a `pyarrow.Table` and is always read-only. A query
  that returns more than `max_rows` rows is an error, not a cut-off
  table, so a sum in Python is never quietly wrong.
- If the last line of a cell is a table (pyarrow, pandas or polars), it
  is shown in the grid and can be charted. Anything else is printed.
- **SQL and Python cells mix, both ways**, as in Databricks:
  - `_sqldf` is the result of the last SQL cell you ran in this
    notebook, as a `pyarrow.Table`. It is the result you saw, not a
    second run of the query. If that result was cut at `max_rows`,
    using `_sqldf` is an error that says so, rather than a short table.
    In a job with `--out-dir` it is read from the SQL cell's Parquet
    file, so it has that file's types (a sum of integers arrives as a
    float, as Parquet has no 128-bit integer).
  - `ucnb.table("name", data)` makes a pyarrow, pandas or polars table
    readable by later SQL cells as `name`, like
    `createOrReplaceTempView`. It is a local table inside ucnb: it
    replaces one of the same name, is gone when ucnb stops, and nothing
    is written to Unity Catalog.

  ```python
  import pyarrow as pa
  top = _sqldf.slice(0, 10)
  ucnb.table("top_ten", top)
  ```

  ```sql
  SELECT * FROM top_ten
  ```
- **Python is not sandboxed.** It runs on your computer as you: it can
  read your files and use the network. So ucnb asks once per notebook
  before running any Python, and only run notebooks you trust.
- What ucnb does do: Python gets none of ucnb's environment (no
  Databricks or cloud credentials) and its own empty home folder, and it
  can only query through a token made for that one process.
- Python cannot be switched on together with `network.mode = "enforce"`,
  because the allowlist does not cover what Python does.
- **Stop** ends the Python process, so its variables are lost. Opening or
  starting another notebook does the same.
- In job mode, `ucnb run notebook.ipynb --python` runs the Python cells
  too, in order with the SQL cells and with the same `ucnb.sql()`. The
  flag is your yes for that notebook: there is no prompt, so only use it
  on notebooks you trust. A failing Python cell fails the job. What a
  cell prints goes to the terminal; a table result is printed, or with
  `--out-dir` saved as `cell-NN.arrow` (capped by `max_rows`; a longer
  table is an error, so write big results to a file from Python).
- `display(x)` shows a table as the cell's result, as in Databricks;
  anything else is printed. There is no plotting from Python: chart the
  table in the grid.
- There is no operating-system sandbox, by decision: the protections are
  the ones listed above.

### PySpark-style code

```toml
[python]
enabled = true
spark = true
```

With `spark = true`, Python cells get a `spark` object, so code written
for Databricks often runs unchanged:

```python
from sqlframe.duckdb import functions as F
df = spark.table("prod_main.bets.settled")
top = df.filter(F.col("stake") > 100).groupBy("sport").agg(F.sum("stake").alias("total"))
display(top.orderBy(F.col("total").desc()))
```

- There is no Spark. [SQLFrame](https://github.com/eakmanrq/sqlframe)
  turns the DataFrame calls, and Spark SQL given to `spark.sql()`, into
  DuckDB SQL, and ucnb runs it. So it is read-only, it is as fast as the
  SQL, and ucnb is still the only route to the data.
- Import functions from `sqlframe.duckdb`, not `pyspark.sql`.
- What works: `spark.table`, `spark.sql`, select/filter/join/groupBy/
  window calls, temp views, `collect`, `count`, `show`, `toArrow`, and
  `toPandas` (add `pandas` to `packages`).
- What does not: anything that is not SQL underneath (RDDs, Python UDFs,
  streaming, MLlib), writing tables, and `dbutils`.
- A DataFrame shown as a cell's result or with `display()` is cut to
  `max_rows`. `collect()`, `toPandas()` and `ucnb.table()` refuse a
  result larger than `max_rows` instead of cutting it.
- Give a temp view a name of its own. One that shares a table's name
  breaks queries that name that table in full (a SQLFrame limit).
- It adds the `sqlframe` package to the Python environment, from your
  package index, the first time it is used.
- The first run builds a Python environment with uv (it needs your
  package index); later starts reuse it.
