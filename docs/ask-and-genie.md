# Ask and Genie

Plain-English questions: the model behind Ask, and Databricks Genie spaces.

## The model behind Ask

Ask turns a question into SQL with a model you choose. Whichever it is,
it is sent the question and the names and types of the chosen tables'
columns, never rows, and its reply runs read-only.

Before you see the SQL, ucnb has DuckDB plan it against your tables
without running it. If DuckDB objects (a column that is not there, say),
the objection goes back to the model, which gets up to two tries at a
correction. Only objections that name tables, columns and types go back;
SQL that calls a table function such as `read_csv` is refused before
DuckDB opens the file, and any other kind of error (a file behind a view
that will not open, say) is shown to you and not sent. So still no data
reaches the model. SQL that DuckDB still refuses is shown with the
reason, for you to edit; `ucnb ask` stops with it and runs nothing.
Planning cannot catch an error that depends on values, such as text that
will not turn into a date.

A Databricks model serving endpoint, through a signed-in workspace:

```toml
[ai]
endpoint = "<serving-endpoint-name>"
workspace = "prod"
```

Any server that speaks the OpenAI chat API: OpenAI itself, a gateway, or
a model running on your own machine (Ollama, LM Studio, llama.cpp, vLLM).
No workspace is needed, and a local model usually needs no key:

```toml
[ai]
provider = "openai"
url = "http://localhost:11434/v1"
model = "llama3.1"
# secret = "env:OPENAI_API_KEY"
```

Amazon Bedrock:

```toml
[ai]
provider = "bedrock"
region = "eu-west-1"
model = "eu.anthropic.claude-sonnet-4-5-20250929-v1:0"
secret = "aws-sm:prod/ucnb/bedrock"
```

- The secret is looked up in the same stores as a source's. For Bedrock
  it is the same JSON keys as an S3 source; leave it out and AWS's usual
  places are tried (environment, profile, instance role).
- `url` must be `https://`, or `http://` on this machine only, so a key
  never travels in clear text. For Bedrock `url` is optional and replaces
  AWS's own address (a VPC endpoint, say).
- With a model on this machine nothing leaves it. With any other
  provider, your table and column names go to that provider.
- Tested against stand-in servers for all three. Not yet run against a
  real OpenAI-style server, a local model or Bedrock.

## Genie cells

Ask a Genie space a question. Genie answers once on Databricks (one
warehouse query); ucnb then copies the result into a local table, so
charting, filtering and re-running cost nothing more.

- The cell keeps Genie's SQL, the question, and an "as of" time.
- **Ask again** continues the same conversation, so follow-ups work.
- **Run this SQL locally** tries Genie's SQL directly in DuckDB: free and
  always current, but only when DuckDB accepts the Databricks SQL and can
  read the tables.
- **Refresh data** re-runs the same SQL on Databricks without asking
  Genie again, so the numbers are current and the query cannot change
  under you. It costs one warehouse query.
- The local copy lives in memory only and is gone when ucnb exits.
