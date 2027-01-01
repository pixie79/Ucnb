# Configuration

One TOML file: `~/.config/ucnb/config.toml`, or `--config <file>`, or
`UCNB_CONFIG`. `ucnb --example-config` prints every setting with
comments, and [examples/config](../examples/config) has smaller ones to
copy.

`~/.config/ucnb/config.toml`, or `--config <file>`, or `UCNB_CONFIG`.

```toml
[server]
port = 8642
notebook_dir = "."
max_rows = 10000
read_only = true

[workspaces.prod]
host = "https://<workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
prefix = "prod_"
profile = "PROD"

[workspaces.uat]
host = "https://<other-workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
prefix = "uat_"
profile = "UAT"

[ai]
endpoint = "<serving-endpoint-name>"
workspace = "prod"

[genie.sales]
space_id = "<genie-space-id>"
workspace = "prod"
```

A single `[workspace]` block still works and is named `default`.

| Key | Meaning |
|---|---|
| `server.read_only` | `true`: only SELECT (plus DESCRIBE, SHOW, SUMMARIZE) runs. Build, Ask and Genie cells are read-only either way. |
| `server.max_rows` | Rows returned to the browser per query. Job-mode file output is not capped. |
| `workspaces.<name>.catalogs` | Unity Catalog catalogs to attach. |
| `workspaces.<name>.prefix` | Put in front of this workspace's catalog names. **Required for a catalog called `main`, `temp`, `system` or `memory`**: DuckDB reserves those names. Also required when two workspaces share a catalog name. |
| `workspaces.<name>.aws_region` | Region of the storage behind the tables. Set it. |
| `workspaces.<name>.profile` | Profile in `~/.databrickscfg` for this workspace's sign-in. |
| `workspaces.<name>.extensions` | Extra DuckDB extensions, e.g. `["azure"]` on Azure. |
| `workspaces.<name>.reattach_on_refresh` | Default `true`. The extension keeps the token a catalog was attached with, so catalogs are re-attached when the token rotates. |
| `ai.endpoint`, `ai.workspace` | Model serving endpoint (chat) used by Ask, and the workspace that serves it. |
| `ai.provider` | Who runs Ask's model: `databricks` (the default), `openai` or `bedrock`. See [Ask and Genie](ask-and-genie.md). |
| `genie.<name>.space_id`, `.workspace` | A Genie space people can ask from a Genie cell. |
| `sources.<name>.kind`, `.scope`, `.secret` | Data outside Unity Catalog: the kind of source, the address its credential is valid for, and where the credential is kept. See [sources](sources.md). |
| `network.mode`, `network.allow` | `"enforce"` limits SQL to the configured workspaces and sources plus the hosts, buckets and folders in `allow`. Default `"off"`. See [security](security.md). |
| `python.enabled`, `python.packages` | Switch Python cells on (default off) and list extra packages. See [Python cells](python.md). |
| `workspaces.<name>.oauth_client_id` | OAuth client for **Sign in with browser**. Default `databricks-cli`. |

Settings with pages of their own:

| Section | Page |
|---|---|
| `[sources.*]` | [Data outside Unity Catalog](sources.md) |
| `[ai]`, `[genie.*]` | [Ask and Genie](ask-and-genie.md) |
| `[python]` | [Python cells](python.md) |
| `[network]` | [Security](security.md) |
| `[history]`, `[jobs]` | [Run history](run-history.md) |

`UCNB_CONFIG_EXTRA` holds more settings as TOML text, laid over the file:
a table is merged into the table of the same name, and anything else
replaces what the file says. It is how [the hub's template](hub.md#what-you-still-set)
tells a hub where it runs.

| `[hub]` | [Hub](hub.md) |
