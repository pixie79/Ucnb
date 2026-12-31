# Data outside Unity Catalog

A source is a `[sources.<name>]` block in the config: what kind it is,
the address its credential is valid for (`scope`), and where the
credential is kept (`secret`). The credential itself never goes in the
config.

| Kind | What it reaches | Read in SQL as | Tried against the real thing |
|---|---|---|---|
| `s3`, `http` | Files in a bucket; an HTTPS API | The address: `FROM 's3://bucket/x.parquet'` | Stand-ins only |
| `sftp` | Files over SFTP | The address | No: its extension is not built in |
| `postgres` | PostgreSQL, and Lakebase | `FROM <source>.public.orders` | PostgreSQL yes (CI); Lakebase no |
| `glue` | AWS Glue, Iceberg tables only | `FROM <source>.sales.orders` | No |
| `athena` | An Athena workgroup | `FROM <source>.sales.orders` | No |
| `redshift` | Amazon Redshift, sent its own SQL | `FROM redshift_query('<source>', '...')` | No |
| `iceberg` | Any Iceberg REST catalog | `FROM <source>.sales.orders` | Stand-in; CI runs a real Iceberg catalog |
| `delta_sharing` | A Delta Sharing share | `FROM <source>.sales.orders` | Stand-in only |

Everything is read-only unless a source says `write = true` and the
config has `read_only = false`, or a job is run with `--write`. Redshift
is the exception: see its section.

Also on this page: [files inside zip and tar archives](#files-inside-archives).

## Where secrets are kept

| `secret =` | Looked up with |
|---|---|
| `aws-sm:<name or ARN>` or `aws-sm:<name>#<field>` | AWS Secrets Manager, using your normal AWS sign-in (profile, SSO or environment) |
| `databricks:<workspace>/<scope>/<key>` | Databricks secrets, as the user signed in to that workspace |
| `env:NAME` | An environment variable |
| `lakebase:<workspace>/<endpoint path>` | A Lakebase database token, which ucnb asks the workspace for and renews |

ucnb looks each credential up at start-up and gives it to DuckDB for that
source's address only.

- In a job, a source that cannot be set up stops the run.
- In the notebook it shows as not ready, with **Look up its credential
  again** in the connection dialog. Use that after a credential is
  rotated.

Several AWS kinds use "the AWS keys JSON": `access_key_id` and
`secret_access_key`, plus `session_token` if the keys are temporary.

## Files and APIs: `s3`, `http`, `sftp`

```toml
[sources.ref_prices]
kind = "s3"
scope = "s3://ref-bucket/prices/"
region = "eu-west-2"
secret = "aws-sm:ref/prices-reader"

[sources.partner_api]
kind = "http"
scope = "https://api.partner.example/"
secret = "databricks:prod/etl/partner-token"
```

```sql
SELECT * FROM 's3://ref-bucket/prices/latest.parquet';
SELECT * FROM read_json('https://api.partner.example/v1/fixtures');
```

| Kind | Secret | Notes |
|---|---|---|
| `s3` | The AWS keys JSON | `endpoint` points at an S3-compatible store. |
| `http` | A bearer token | `scope` must be `https://`. |
| `sftp` | `username` plus a `key_path`, or a secret holding the password | Needs DuckDB's community `sshfs` extension, which is **not built in and not tested**. FTP is not supported. |

## PostgreSQL and Lakebase: `postgres`

The database is attached as a catalog named after the source.

```toml
[sources.orders_db]
kind = "postgres"
scope = "postgres://db.example.com:5432/orders"
username = "reader"
secret = "env:ORDERS_DB_PASSWORD"
```

```sql
SELECT sport, sum(stake) FROM orders_db.public.orders GROUP BY sport
```

**Lakebase** is the same kind with a different secret. ucnb asks the
workspace for a database token with your sign-in and renews it while it
runs. The host, database and endpoint name are on the Lakebase
**Connect** dialog.

```toml
[sources.lake]
kind = "postgres"
scope = "postgres://ep-example.database.eu-west-1.databricks.com/databricks_postgres"
username = "you@example.com"
secret = "lakebase:prod/projects/my-project/branches/production/endpoints/my-compute"
```

| | |
|---|---|
| Writing | Read-only by default. In the notebook each database is switched separately: `write = true` on the source and `read_only = false` in the config. For a job, `--write` makes every database writable. |
| While read-only | The connection tells PostgreSQL to refuse writes. |
| While writable | INSERT, UPDATE, DELETE and CREATE TABLE, as far as the database role allows. A role that can only read stays read-only regardless. |
| The password | Given to DuckDB only for the moment of attaching. It is not in the attach text and not left in a DuckDB secret. |
| Speed | Filters are pushed to PostgreSQL where DuckDB can. Big joins and aggregates run in ucnb on the rows it fetches. |
| Tried | PostgreSQL: in CI, against a real server. Lakebase: not yet. |

- ucnb refuses the SQL that would go round the catalog, in every mode:
  `postgres_query`, `postgres_execute` and an `ATTACH` of your own to
  PostgreSQL.
- Read-only requests (Build and Ask cells, `ucnb.sql()`) also cannot
  call `query()` or `query_table()`, which run SQL from text.
- A database source cannot be combined with `network.mode = "enforce"`
  yet.
- Redshift does not work this way; it has its own kind below.

## AWS Glue: `glue`

A Glue catalog becomes a catalog named after the source, through
DuckDB's `iceberg` extension. **Only Iceberg tables can be read.**

```toml
[sources.lake]
kind = "glue"
scope = "glue://123456789012"
region = "eu-west-1"
secret = "aws-sm:prod/ucnb/glue-reader"
```

```sql
SELECT count(*) FROM lake.sales.orders
```

| | |
|---|---|
| `scope` | The AWS account id, optionally with a catalog: `glue://123456789012:s3tablescatalog/my-bucket`. |
| Secret | The AWS keys JSON. The same keys sign the Glue calls and read the tables' files, so they are not tied to one bucket: SQL can read any S3 address those keys can. |
| Writing | Read-only by default, switched like a database. |
| Tried | Not against a real Glue catalog. DuckDB itself calls its Glue support experimental. |

China regions are not supported (their address differs).

## Amazon Athena: `athena`

An Athena workgroup becomes a catalog named after the source, through
AWS's own `athena` extension.

```toml
[sources.ath]
kind = "athena"
scope = "athena://eu-west-1/my-duckdb-workgroup"
secret = "aws-sm:prod/ucnb/athena-reader"
```

```sql
SELECT count(*) FROM ath.sales.orders
```

| | |
|---|---|
| Workgroup | Must be one that runs Athena's DuckDB engine; the extension refuses others. Queries are billed by Athena. |
| Secret | The AWS keys JSON, not tied to one bucket. |
| Writing | Read-only by default, switched like a database. |
| Tried | Not against a real workgroup. |

- `athena_query` and `athena_execute`, which send Athena SQL as written,
  are refused in every mode. Read and write through the catalog, where
  ucnb's read-only setting applies; a plain query on an attached table
  already runs in Athena.
- Joining an Athena table with a local one pulls the Athena table's rows
  first. Filter or aggregate in Athena where you can.

## Amazon Redshift: `redshift`

> **Warning: ucnb's read-only mode does not apply to Redshift.** The SQL
> inside `redshift_query` goes to Redshift as written, from any cell,
> including Build and Ask cells and `ucnb.sql()`. Redshift's extension
> has no read-only option, so the only limit is what the keys in the
> secret may do in Redshift. **Give them SELECT only.** ucnb says so in
> the log when the source connects and beside the source in the
> notebook.

Redshift does not list tables. It is sent Redshift SQL through
`redshift_query`, with AWS's own `redshift` extension, for a provisioned
cluster or a serverless workgroup:

```toml
[sources.rs]
kind = "redshift"
scope = "redshift://my-wg.123456789012.eu-west-1.redshift-serverless.amazonaws.com/dev"
secret = "aws-sm:prod/ucnb/redshift-reader"
```

```sql
SELECT * FROM redshift_query('rs', 'SELECT sport, sum(stake) FROM public.orders GROUP BY 1')
```

| | |
|---|---|
| Sign-in | IAM only (the AWS keys JSON). There is no database user or password. |
| `write = true` | Refused on a Redshift source, since it would change nothing. |
| On first use | The extension unpacks an ODBC driver to disk. |
| Tried | Not against a real Redshift. |

## Iceberg REST catalogs: `iceberg`

Any catalog that speaks the Iceberg REST API becomes a catalog named
after the source: a Databricks share read as Iceberg, Polaris,
Lakekeeper, Cloudflare R2 Data Catalog and others.

```toml
[sources.shared]
kind = "iceberg"
scope = "https://dbc-1234.cloud.databricks.com/api/2.0/delta-sharing/metastores/<id>/iceberg"
warehouse = "my_share"
secret = "env:SHARE_TOKEN"
```

```sql
SELECT count(*) FROM shared.sales.orders
```

| | |
|---|---|
| `scope`, `warehouse` | The catalog's address, and what to attach there: a name, or a location such as `s3://bucket/path`. For a Databricks share it is the share's name (`share = "..."` is accepted as another spelling). |
| Secret | A bearer token, or JSON with `client_id` and `client_secret` (and optionally `oauth2_server_uri` and `oauth2_scope`) for catalogs that hand out tokens themselves. |
| The tables' files | The catalog gives DuckDB short-lived access to them. For a catalog that does not, add an `s3` source for the store with its keys. |
| Writing | Read-only by default, switched like a database. |
| Tried | In CI, against a real Iceberg REST catalog and an S3-compatible store. Not against a Databricks share. |

## Delta Sharing: `delta_sharing`

A share from any Delta Sharing server, Databricks or not. Take the
`endpoint` and `bearerToken` from the provider's `.share` file: the
endpoint is the `scope`, and the token goes in a secret store.

```toml
[sources.partner]
kind = "delta_sharing"
scope = "https://sharing.partner.example/delta-sharing/"
share = "my_share"
secret = "env:PARTNER_SHARE_TOKEN"
```

```sql
SELECT count(*) FROM partner.sales.orders
```

| | |
|---|---|
| How | ucnb itself speaks the protocol (no extension). At connection it asks the server for the share's tables and each table's files, and shows them as views. |
| Refresh | The file addresses last about an hour, so ucnb asks again every 40 minutes while it runs. A table the provider stops sharing loses its view at the next refresh. |
| Writing | Never: a share can only be read. |
| Speed | Every query reads whole files: nothing is filtered on the server yet. |
| Tried | Against a stand-in sharing server only. |

- Left out, with a line in the log saying why: tables that need newer
  Delta features (deletion vectors, column mapping) and tables of more
  than 2,000 files. Read those as Iceberg if the provider offers it.
- A sharing server may only name `https` files.

## AWS's extensions and how they are built in

`athena` and `redshift` are published by AWS in its own repository
(`aws.amazon.com`) and signed with AWS's keys, not DuckDB's.

- A release build fetches them and AWS's key file at build time and
  carries both. At start-up ucnb sets up a private local repository from
  them, so DuckDB still verifies AWS's signature and nothing is
  downloaded.
- A build without them (a plain `cargo build`) registers
  `aws.amazon.com` and downloads on first use.
- Because of how DuckDB trusts that private repository, a user in write
  mode can still register an extension repository of their own;
  read-only requests cannot.
- Both are open source under the Apache License 2.0 (AWS's
  `duckdb-athena` and `duckdb-redshift` repositories), which allows them
  to be carried inside the ucnb binary.

## Files inside archives

Put `zip://` or `tar://` in front of an archive's address and the file
you want after it:

```sql
SELECT * FROM read_csv('zip://s3://inbound/feeds/day.zip/prices/latest.csv');
SELECT * FROM read_json('tar://https://api.partner.example/dump.tar.gz/events/*.json');
SELECT * FROM 'zip:///home/me/downloads/day.zip';
```

- The last form, with no file named, lists what is inside (`name`, `size`).
- `*` and `?` match within a folder; `**` crosses folders.
- **Zip and plain tar are read in parts.** ucnb reads the index and then
  only the files you asked for; the rest of the archive is not
  downloaded. In the tests, one small file out of a 6 MB archive cost
  64 KB (zip) and 128 KB (tar). A `.tar.gz` / `.tgz` has no index, so it
  is read from the start, stopping early when one named file is found.
- Archives come from a local path, `https://` or `s3://`. A remote one is
  fetched with the credential of the `[sources]` entry that covers it;
  S3 needs `region` set on that source. Not yet: archives on SFTP or in
  Unity Catalog volumes, and password-protected zips.
- Files are unpacked into a private temporary folder for that query,
  deleted when the query ends. Nothing is cached between queries.
- An archive address that redirects is refused; use the final address.
  **Stop** takes effect before the next download request or file, and
  each request times out after two minutes.
- Guards: a member cannot be written outside that folder, and one query
  may unpack at most 50 GB and 50,000 files. A `.tar.gz` that expands to
  more than 50 GB while being read is refused, even if the file you want
  is small.
- **S3 partial reads are only tested against a stand-in**, which does not
  check the request signature the way AWS does.
