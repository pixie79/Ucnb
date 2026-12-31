# Ask and Genie

Two ways to put a question in plain English. **Ask** uses a model you
choose to write SQL, which ucnb runs locally. **Genie** sends the
question to a Databricks Genie space, which answers on Databricks; ucnb
keeps a local copy of the answer.

| | Ask | Genie |
|---|---|---|
| Who writes the SQL | The model in `[ai]` | Your Genie space |
| Where the SQL runs | In ucnb, read-only | On Databricks: one warehouse query per answer |
| What leaves your machine | The question, and table and column names and types. Never rows. | The question, to your own workspace |
| From the command line | `ucnb ask` | `ucnb genie` |

## Ask

### What the model sees

The question and the names and types of the chosen tables' columns.
Never rows. Its reply always runs read-only.

With a model on this machine nothing leaves it. With any other provider,
your table and column names go to that provider.

### Choosing the model

A Databricks model serving endpoint, through a signed-in workspace:

```toml
[ai]
endpoint = "<serving-endpoint-name>"
workspace = "prod"
```

Any server that speaks the OpenAI chat API: OpenAI itself, a gateway, or
a model on your own machine (Ollama, LM Studio, llama.cpp, vLLM). No
workspace is needed, and a local model usually needs no key:

```toml
[ai]
provider = "openai"
url = "http://localhost:11434/v1"
model = "llama3.1"
```

Amazon Bedrock:

```toml
[ai]
provider = "bedrock"
region = "eu-west-1"
model = "eu.anthropic.claude-sonnet-4-5-20250929-v1:0"
secret = "aws-sm:prod/ucnb/bedrock"
```

| Setting | Notes |
|---|---|
| `secret` | Looked up in the same stores as a [source's](sources.md), such as `env:OPENAI_API_KEY`. For Bedrock it is the same JSON keys as an S3 source; leave it out and AWS's usual places are tried (environment, profile, instance role). |
| `url` | Must be `https://`, or `http://` on this machine only, so a key never travels in clear text. For Bedrock it is optional and replaces AWS's own address (a VPC endpoint, say). |

Tested against stand-in servers for all three providers. **Not yet run
against a real OpenAI-style server, a local model or Bedrock.**

### How the SQL is checked

Before you see the SQL, DuckDB plans it against your tables without
running it.

- If DuckDB objects (a column that is not there, say), the objection goes
  back to the model, which gets up to two tries at a correction.
- Only objections that name tables, columns and types go back. Any other
  kind of error is shown to you and not sent, so still no data reaches
  the model.
- SQL that calls a table function such as `read_csv` is refused before
  DuckDB opens the file.
- SQL that DuckDB still refuses is shown with the reason, for you to
  edit. `ucnb ask` stops with it and runs nothing.
- Planning cannot catch an error that depends on values, such as text
  that will not turn into a date.

## Genie

List the spaces people may ask:

```toml
[genie.sales]
space_id = "<genie-space-id>"
workspace = "prod"
```

Genie answers once on Databricks. ucnb then copies the result into a
local table, so charting, filtering and re-running cost nothing more. The
cell keeps Genie's SQL, the question and an "as of" time.

| Button | What it does | Cost |
|---|---|---|
| **Ask again** | Continues the same conversation, so follow-ups work. | One warehouse query |
| **Refresh data** | Re-runs the same SQL on Databricks without asking Genie again: current numbers, and the query cannot change under you. | One warehouse query |
| **Run this SQL locally** | Tries Genie's SQL directly in DuckDB. Works only when DuckDB accepts the Databricks SQL and can read the tables. | Free, always current |

The local copy lives in memory only and is gone when ucnb exits.
