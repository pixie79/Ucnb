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

## Files, APIs and where secrets are kept

Reference data outside Unity Catalog: an S3 bucket, an HTTPS API, an SFTP
drop. Name it in the config and say where its credential is kept; ucnb
looks the credential up at start-up and gives it to DuckDB for that
address only. SQL then just reads the address:

```sql
SELECT * FROM 's3://ref-bucket/prices/latest.parquet';
SELECT * FROM read_json('https://api.partner.example/v1/fixtures');
```

| `secret =` | Looked up with |
|---|---|
| `aws-sm:<name or ARN>` or `aws-sm:<name>#<field>` | AWS Secrets Manager, using your normal AWS sign-in (profile, SSO or environment) |
| `databricks:<workspace>/<scope>/<key>` | Databricks secrets, as the user signed in to that workspace |
| `env:NAME` | an environment variable |

- `s3`: the secret is JSON with `access_key_id` and `secret_access_key`
  (and `session_token` if temporary). `endpoint` points at an
  S3-compatible store.
- `http`: the secret is a bearer token. `scope` must be `https://`.
- `sftp`: `username` plus a `key_path`, or a secret holding the password.
  It needs DuckDB's community `sshfs` extension, which is **not built in
  and not tested**. FTP is not supported.
- In job mode a source that cannot be set up stops the run. In the
  notebook it shows as not ready, with **Look up its credential again**
  in the connection dialog (use that after a credential is rotated).

### Databases: PostgreSQL and Lakebase

A database source is attached as a catalog named after the source, so
you read it like any other table, in the notebook UI and in `ucnb sql`
and `ucnb run` alike:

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

- It is read-only by default. In the notebook each database is switched
  separately: it is writable only if the source says `write = true` and
  the config has `read_only = false`. For `ucnb sql` and `ucnb run`,
  `--write` is the one switch and makes every database writable.
- While read-only, the connection tells PostgreSQL to refuse writes.
  Writable, the catalog takes INSERT, UPDATE, DELETE and CREATE TABLE as
  far as the database role allows; a role that can only read keeps it
  read-only regardless.
- In every mode ucnb refuses the SQL that would go round the catalog:
  `postgres_query`, `postgres_execute` and an `ATTACH` of your own to
  PostgreSQL. Read-only requests (Build and Ask cells, `ucnb.sql()`)
  also cannot call `query()` or `query_table()`, which run SQL from text.
- The password comes from the same places as other secrets. It is given
  to DuckDB only for the moment of attaching and is not in the attach
  text or left in a DuckDB secret afterwards.
- Queries with filters are pushed to PostgreSQL where DuckDB can; big
  joins and aggregates run in ucnb on rows it fetches.
- **Lakebase** is the same kind with a different secret. ucnb asks the
  workspace for a database token with your sign-in and renews it while
  it runs:

  ```toml
  [sources.lake]
  kind = "postgres"
  scope = "postgres://ep-example.database.eu-west-1.databricks.com/databricks_postgres"
  username = "you@example.com"
  secret = "lakebase:prod/projects/my-project/branches/production/endpoints/my-compute"
  ```

  The host, database and endpoint name are on the Lakebase **Connect**
  dialog. Not yet tried against a real Lakebase.
- A database source cannot be combined with `network.mode = "enforce"`
  yet.
- Redshift does not work this way (it is not PostgreSQL underneath as
  far as DuckDB is concerned); it has its own kind below.

### AWS Glue (Iceberg tables)

A Glue catalog becomes a catalog named after the source, through
DuckDB's `iceberg` extension (built in, with `avro`). Only Iceberg
tables can be read; Glue tables in other formats are not.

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

- `scope` is the AWS account id, optionally with a catalog:
  `glue://123456789012:s3tablescatalog/my-bucket`.
- The secret is the same JSON as for an S3 source (`access_key_id`,
  `secret_access_key`, optionally `session_token`). The same keys sign
  the Glue calls and read the tables' files, so they are not tied to one
  bucket: SQL can read any S3 address those keys can.
- Read-only by default, switched like a database: `write = true` on the
  source for the notebook, `--write` for a job.
- Not yet run against a real Glue catalog: there is none to test with in
  CI. DuckDB itself calls its Glue support experimental. China regions
  are not supported (their address differs).

### Amazon Athena

An Athena workgroup becomes a catalog named after the source, through
AWS's own `athena` extension (built in; see below).

```toml
[sources.ath]
kind = "athena"
scope = "athena://eu-west-1/my-duckdb-workgroup"
secret = "aws-sm:prod/ucnb/athena-reader"
```

```sql
SELECT count(*) FROM ath.sales.orders
```

- The workgroup must be one that runs Athena's DuckDB engine; the
  extension refuses others. Queries are billed by Athena.
- The secret is the same JSON as for an S3 source, and is not tied to
  one bucket.
- Read-only by default, switched like a database (`write = true` on the
  source, or `--write` for a job).
- `athena_query` and `athena_execute`, which send Athena SQL as written,
  are refused in every mode, as the PostgreSQL ones are: read and write
  through the catalog, where ucnb's read-only setting applies. A plain
  query on an attached table already runs in Athena.
- Joining an Athena table with a local one pulls the Athena table's rows
  first; filter or aggregate in Athena where you can.
- Not yet run against a real workgroup.

### Amazon Redshift

Redshift does not list tables. It is sent Redshift SQL through
`redshift_query`, with AWS's own `redshift` extension (built in), for a
provisioned cluster or a serverless workgroup:

```toml
[sources.rs]
kind = "redshift"
scope = "redshift://my-wg.123456789012.eu-west-1.redshift-serverless.amazonaws.com/dev"
secret = "aws-sm:prod/ucnb/redshift-reader"
```

```sql
SELECT * FROM redshift_query('rs', 'SELECT sport, sum(stake) FROM public.orders GROUP BY 1')
```

> **Warning: ucnb's read-only mode does not apply to Redshift.** The SQL
> inside `redshift_query` goes to Redshift as written, from any cell,
> including Build and Ask cells and `ucnb.sql()`. Redshift's extension
> has no read-only option, so the only limit is what the keys in the
> secret may do in Redshift. Give them SELECT only. ucnb says so in the
> log when the source connects and beside the source in the notebook.

- Sign-in is by IAM only (the same JSON keys as an S3 source); there is
  no database user or password.
- `write = true` is refused on a Redshift source, since it would change
  nothing.
- The extension unpacks an ODBC driver to disk the first time it
  attaches.
- Not yet run against a real Redshift.

### Iceberg REST catalogs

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

- `scope` is the catalog's address and `warehouse` what to attach there:
  a name, or a location such as `s3://bucket/path`. For a Databricks
  share it is the share's name (`share = "..."` is accepted as another
  spelling).
- The secret is a bearer token, or JSON with `client_id` and
  `client_secret` (and optionally `oauth2_server_uri` and `oauth2_scope`)
  for catalogs that hand out tokens themselves.
- The catalog gives DuckDB short-lived access to the tables' files. For a
  catalog that does not, add an S3 source for the store with its keys.
- Read-only by default, switched like a database.
- Tested in CI against a real Iceberg REST catalog and an S3-compatible
  store. Not yet run against a Databricks share.

### Delta Sharing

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

- ucnb itself speaks the protocol (no extension): at connection it asks
  the server for the share's tables and each table's files, and shows
  them as views. The file addresses last about an hour, so ucnb asks
  again every 40 minutes while it runs.
- A share can only be read.
- Every query reads whole files: nothing is filtered on the server yet.
- Left out, with a line in the log saying why: tables that need newer
  Delta features (deletion vectors, column mapping) and tables of more
  than 2,000 files. Read those as Iceberg if the provider offers it. A
  table the provider stops sharing loses its view at the next refresh.
- A sharing server may only name `https` files.
- Tested against a stand-in sharing server. Not yet run against a real
  one.

### AWS's extensions and how they are built in

`athena` and `redshift` are published by AWS in its own repository
(`aws.amazon.com`) and signed with AWS's keys, not DuckDB's. A release
build fetches them and AWS's key file at build time and carries both; at
start-up ucnb sets up a private local repository from them, so DuckDB
still verifies AWS's signature and nothing is downloaded. A build without
them (a plain `cargo build`) registers `aws.amazon.com` and downloads on
first use. Because of how DuckDB trusts that private
repository, a user in write mode can still register an extension
repository of their own; read-only requests cannot.

Both extensions are open source under the Apache License 2.0 (AWS's
`duckdb-athena` and `duckdb-redshift` repositories), which allows them to
be carried inside the ucnb binary.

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
