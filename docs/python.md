# Python cells

Python and PySpark-style code beside SQL. Python runs in its own process
and reaches data only through ucnb, so it never holds a credential.

**Python is not sandboxed.** It runs on your computer as you: it can read
your files and use the network. Only run notebooks you trust.

## Switching it on

Off by default. Install [uv](https://docs.astral.sh/uv/), then:

```toml
[python]
enabled = true
packages = ["pandas", "numpy"]
```

The first run builds a Python environment with uv, which needs your
package index; later starts reuse it. For a pinned `requirements` file, a
private index and container images, see
[scheduling](scheduling.md#python-packages).

## Reading data

```python
import ucnb
t = ucnb.sql("SELECT sport, stake FROM prod_main.bets.settled WHERE day = '2026-12-23'")
total = 0
for row in t.to_pylist():
    total += row["stake"]
total
```

- A cell keeps its variables from cell to cell, like a notebook.
- `ucnb.sql()` returns a `pyarrow.Table` and is always read-only.
- A query that returns more than `max_rows` rows is an error, not a
  cut-off table, so a sum in Python is never quietly wrong.

## Showing results

- If the last line of a cell is a table (pyarrow, pandas or polars), it
  is shown in the grid and can be charted. Anything else is printed.
- `display(x)` shows a table as the cell's result, as in Databricks.
- There is no plotting from Python: chart the table in the grid.

## Mixing SQL and Python

It works both ways, as in Databricks.

| | What it is |
|---|---|
| `_sqldf` | The result of the last SQL cell you ran in this notebook, as a `pyarrow.Table`. It is the result you saw, not a second run of the query. |
| `ucnb.table("name", data)` | Makes a pyarrow, pandas or polars table readable by later SQL cells as `name`, like `createOrReplaceTempView`. |

```python
import pyarrow as pa
top = _sqldf.slice(0, 10)
ucnb.table("top_ten", top)
```

```sql
SELECT * FROM top_ten
```

- If the SQL result was cut at `max_rows`, using `_sqldf` is an error
  that says so, not a short table.
- In a job with `--out-dir`, `_sqldf` is read from the SQL cell's Parquet
  file, so it has that file's types: a sum of integers arrives as a
  float, as Parquet has no 128-bit integer.
- A table made with `ucnb.table()` is local to ucnb. It replaces one of
  the same name, is gone when ucnb stops, and nothing is written to
  Unity Catalog.

A worked example: [examples/notebooks/sql-and-python.ipynb](../examples/notebooks/sql-and-python.ipynb).

## What protects you, and what does not

| ucnb does | ucnb does not |
|---|---|
| Ask once per notebook before running any Python. | Sandbox Python: there is no operating-system sandbox, by decision. |
| Give Python none of its environment: no Databricks or cloud credentials. | Stop Python reading your files or using the network. |
| Give Python its own empty home folder. | |
| Let Python query only through a token made for that one process. | |

- Python cannot be switched on together with `network.mode = "enforce"`,
  because the allowlist does not cover what Python does.
- **Stop** ends the Python process, so its variables are lost. Opening or
  starting another notebook does the same.

## In a job

```zsh
ucnb run notebook.ipynb --python
```

runs the Python cells too, in order with the SQL cells and with the same
`ucnb.sql()`.

- The flag is your yes for that notebook: there is no prompt.
- A failing Python cell fails the job.
- What a cell prints goes to the terminal. A table result is printed, or
  with `--out-dir` saved as `cell-NN.arrow`.
- A saved table is capped by `max_rows`; a longer one is an error, so
  write big results to a file from Python.

## PySpark-style code

```toml
[python]
enabled = true
spark = true
```

Python cells then get a `spark` object, so code written for Databricks
often runs unchanged:

```python
from sqlframe.duckdb import functions as F
df = spark.table("prod_main.bets.settled")
top = df.filter(F.col("stake") > 100).groupBy("sport").agg(F.sum("stake").alias("total"))
display(top.orderBy(F.col("total").desc()))
```

There is no Spark. [SQLFrame](https://github.com/eakmanrq/sqlframe) turns
the DataFrame calls, and Spark SQL given to `spark.sql()`, into DuckDB
SQL, and ucnb runs it. So it is read-only, as fast as the SQL, and ucnb
is still the only route to the data.

| Works | Does not |
|---|---|
| `spark.table`, `spark.sql` | Anything that is not SQL underneath: RDDs, Python UDFs, streaming, MLlib |
| select, filter, join, groupBy and window calls; temp views | Writing tables |
| `collect`, `count`, `show`, `toArrow` | `dbutils` |
| `toPandas` (add `pandas` to `packages`) | Importing functions from `pyspark.sql`: use `sqlframe.duckdb` |

- A DataFrame shown as a cell's result or with `display()` is cut to
  `max_rows`. `collect()`, `toPandas()` and `ucnb.table()` refuse a
  larger result; they never cut it.
- Give a temp view a name of its own. One that shares a table's name
  breaks queries that name that table in full (a SQLFrame limit).
- The `sqlframe` package is added to the Python environment, from your
  package index, the first time it is used.
