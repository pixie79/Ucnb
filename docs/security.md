# Security

What ucnb protects, and how to limit what SQL can reach.

## Security model

ucnb is a local web server that can run SQL with your credentials, so:

- it listens on `127.0.0.1` only and rejects other `Host` headers;
- every API call needs the random session token from the printed link;
- Databricks tokens stay in memory and are scrubbed from errors;
- each workspace has its own DuckDB secret and only ever sees its own
  token;
- notebook content is treated as untrusted (no HTML is ever rendered
  from it, chart and Genie settings are re-validated);
- Ask sends table and column names to the model, never rows;
- Genie result files are fetched from cloud storage without the
  Databricks token;
- a source's credential is read from its secret store at run time, kept
  in memory, limited to that source's address, and never sent to the
  browser, written to a notebook or shown in an error.

## Limiting what SQL can reach

Off by default. With

```toml
[network]
mode = "enforce"
allow = ["s3://my-uc-table-bucket/", "/home/me/data/"]
```

SQL can read only from the workspaces and sources in the config plus the
`allow` entries, and from then on:

- any other host or bucket is refused before a request is made, including
  an address built from data;
- local files cannot be read or written, except folders in `allow`;
- `COPY ... TO` works only for the file given to `--out` (or the folder
  given to `--out-dir`);
- extensions cannot be installed, and none of this can be switched back
  from SQL.

Things to know:

- Rules are per host or per bucket. DuckDB compares addresses as text, so
  a rule for one folder of a host could be stepped around; ucnb therefore
  only accepts whole hosts and buckets.
- **The storage buckets behind your Unity Catalog tables must be listed in
  `allow`.** Whether Delta table reads obey the list at all is **not yet
  verified**: test on a real workspace before relying on it.
- Ask, Genie, notebook import/export and secret lookups are made by ucnb
  itself, not by SQL, and only ever go to the configured workspaces, AWS
  and, for Ask, the model server named in `[ai]`.
- If the list cannot be switched on, ucnb stops rather than run without it.
