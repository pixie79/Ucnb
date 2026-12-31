//! In-process DuckDB: runs cells, enforces read-only mode and the row cap,
//! cancels running queries, and browses attached catalogs.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use arrow::datatypes::SchemaRef;
use arrow::ipc::writer::StreamWriter;
use arrow::record_batch::RecordBatch;
use duckdb::{Connection, InterruptHandle};
use serde_json::{Value, json};

use crate::config::Workspace;
use crate::sql;

/// A query result, still in Arrow form so no type is lost on the way out.
pub struct QueryResult {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    pub truncated: bool,
    pub elapsed_ms: u128,
}

impl QueryResult {
    pub fn num_rows(&self) -> usize {
        self.batches.iter().map(RecordBatch::num_rows).sum()
    }

    /// The result as an Arrow IPC stream, which the browser reads directly.
    pub fn to_ipc(&self) -> Result<Vec<u8>> {
        let mut w = StreamWriter::try_new(Vec::new(), &self.schema)?;
        for b in &self.batches {
            w.write(b)?;
        }
        Ok(w.into_inner()?)
    }
}

/// Per running query: DuckDB's interrupt, a flag for work done before DuckDB starts
/// (which the caller may share between runs), and this run's own mark that a cancel
/// is being seen through. Shared with the thread that does so (see `cancel`).
type Running = Arc<Mutex<HashMap<String, (Arc<InterruptHandle>, Stop, Stop)>>>;
type Stop = Arc<std::sync::atomic::AtomicBool>;

/// Set when the job's time limit has passed: nothing more may start.
static HALTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Every open connection's interrupt, for `halt`. One that has closed is dropped.
static OPEN: Mutex<Vec<std::sync::Weak<InterruptHandle>>> = Mutex::new(Vec::new());

/// An error once `halt` has been called.
pub fn halted() -> Result<()> {
    if HALTED.load(std::sync::atomic::Ordering::SeqCst) {
        bail!("stopped: the job is over its time limit");
    }
    Ok(())
}

/// Have `halt` interrupt this connection too.
pub fn watch(conn: &Connection) {
    if let Ok(mut open) = OPEN.lock() {
        open.retain(|handle| handle.strong_count() > 0);
        open.push(Arc::downgrade(&conn.interrupt_handle()));
    }
}

/// Stop every query in this process and let none start, for good. For the moment a
/// job's time limit passes: the process ends soon after, and until then (while the
/// run's record is written) the job must not carry on with the work it was stopped in.
pub fn halt() {
    HALTED.store(true, std::sync::atomic::Ordering::SeqCst);
    // Again and again: an interrupt that lands just before a statement starts is lost.
    std::thread::spawn(|| {
        loop {
            if let Ok(open) = OPEN.lock() {
                open.iter()
                    .filter_map(std::sync::Weak::upgrade)
                    .for_each(|handle| handle.interrupt());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
}

pub struct Engine {
    root: Mutex<Connection>,
    max_rows: usize,
    /// Queries in flight, by the id the browser gave them.
    running: Running,
    /// Job parameters, set as DuckDB variables on every connection.
    vars: Mutex<Vec<(String, String)>>,
    /// Extensions carried in the binary; these are never downloaded.
    embedded: Vec<&'static str>,
    /// Set once the network allowlist is on.
    enforced: std::sync::atomic::AtomicBool,
    /// What ucnb itself may fetch from when the allowlist is on.
    allowed: Mutex<Option<Vec<String>>>,
    /// Private folder that members of archives are unpacked into.
    archives: std::path::PathBuf,
    /// Source credentials for ucnb's own partial downloads, by scope.
    fetchers: Mutex<Vec<(String, crate::archive::Cred)>>,
}

/// Unpacked archive members for one query; deleted when the query ends.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Unpacked data does not outlive the process.
        std::fs::remove_dir_all(&self.archives).ok();
    }
}

/// Forgets a running query when it ends, however it ends.
struct Registered<'a>(&'a Running, Option<&'a str>);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        if let (Some(id), Ok(mut map)) = (self.1, self.0.lock()) {
            map.remove(id);
        }
    }
}

/// What a dry run found wrong with a model's SQL.
pub struct Problem {
    pub text: String,
    /// The text names only tables, columns and types, so it may go back to the model.
    pub names_only: bool,
}

/// Rows a column summary reads from the start of a table.
pub const SUMMARY_ROWS: usize = 100_000;

impl Engine {
    pub fn open(max_rows: usize) -> Result<Self> {
        // Repository definitions (for AWS's extensions) stay in ucnb's own folder, not ~/.duckdb.
        // DuckDB takes this setting only as it opens.
        let definitions = crate::extensions::cache_root().join("repositories");
        std::fs::create_dir_all(&definitions)?;
        let root = Connection::open_with_flags(
            ":memory:",
            duckdb::Config::default().with(
                "extension_repository_directory",
                definitions
                    .to_str()
                    .context("cache folder path is not valid UTF-8")?,
            )?,
        )?;
        // ucnb only ever makes temporary secrets; nothing is read from or
        // written to DuckDB's on-disk secret store.
        root.execute_batch("SET allow_persistent_secrets = false;")?;
        let embedded = crate::extensions::install(&root)?;
        crate::udf::register(&root)?;
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).map_err(|e| anyhow!("no OS randomness: {e}"))?;
        let name: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let archives = std::env::temp_dir().join(format!("ucnb-{name}"));
        std::fs::create_dir_all(&archives)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&archives, std::fs::Permissions::from_mode(0o700))?;
        }
        // A real path, so it matches what DuckDB resolves when the allowlist is on.
        let archives = archives.canonicalize()?;
        Ok(Self {
            root: Mutex::new(root),
            embedded,
            enforced: std::sync::atomic::AtomicBool::new(false),
            allowed: Mutex::default(),
            archives,
            fetchers: Mutex::default(),
            max_rows,
            running: Default::default(),
            vars: Mutex::default(),
        })
    }

    /// Cap DuckDB's memory (`"3GB"`, `"800MB"`), so a query that needs more fails with
    /// DuckDB's own error where the platform would otherwise kill the process unexplained.
    /// What can spill to disk does so, in this engine's private folder.
    pub fn limit_memory(&self, limit: &str) -> Result<()> {
        let conn = self.conn()?;
        // Before the limit: the default spill folder is under the working directory,
        // which a container may not be able to write to.
        conn.execute_batch(&format!(
            "SET temp_directory = {}; SET memory_limit = {};",
            sql::quote_lit(&self.archives.join("spill").display().to_string()),
            sql::quote_lit(limit)
        ))
        .with_context(|| format!("--memory-limit {limit:?} (use a size such as 800MB or 3GB)"))
    }

    /// Make `getvariable('name')` return `value` in every later query.
    pub fn set_var(&self, name: &str, value: &str) -> Result<()> {
        let ok = name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !ok {
            bail!("parameter name {name:?} must be letters, digits and _");
        }
        let mut vars = self
            .vars
            .lock()
            .map_err(|_| anyhow!("engine lock poisoned"))?;
        vars.push((name.to_owned(), value.to_owned()));
        Ok(())
    }

    /// A fresh connection to the same database, so a long query never
    /// blocks token refresh or catalog browsing.
    fn conn(&self) -> Result<Connection> {
        halted()?;
        let conn = self
            .root
            .lock()
            .map_err(|_| anyhow!("engine lock poisoned"))?
            .try_clone()?;
        watch(&conn);
        // Variables belong to a connection, so each new one gets them again.
        for (name, value) in self
            .vars
            .lock()
            .map_err(|_| anyhow!("engine lock poisoned"))?
            .iter()
        {
            conn.execute_batch(&format!("SET VARIABLE {name} = {}", sql::quote_lit(value)))?;
        }
        Ok(conn)
    }

    /// DuckDB's own parse of `stmt`; an error unless it is a single SELECT.
    fn parse_select(&self, conn: &Connection, stmt: &str) -> Result<Value> {
        let parsed: String =
            conn.query_row("SELECT json_serialize_sql(?::VARCHAR)", [stmt], |r| {
                r.get(0)
            })?;
        let parsed: Value = serde_json::from_str(&parsed)?;
        if parsed["error"] == json!(true) {
            let why = parsed["error_message"].as_str().unwrap_or("not a SELECT");
            bail!("read-only mode allows SELECT queries only ({why})");
        }
        Ok(parsed)
    }

    /// Fails unless `stmt` is a single SELECT that a read-only request may run.
    pub fn check_select(&self, conn: &Connection, stmt: &str) -> Result<()> {
        // SQL run from text could do anything, through a source that write mode made writable.
        fn calls(v: &Value) -> Option<&str> {
            match v {
                Value::Object(map) => map
                    .get("function_name")
                    .and_then(Value::as_str)
                    .filter(|f| {
                        crate::sources::SQL_AS_TEXT
                            .iter()
                            .any(|banned| f.eq_ignore_ascii_case(banned))
                    })
                    .or_else(|| map.values().find_map(calls)),
                Value::Array(items) => items.iter().find_map(calls),
                _ => None,
            }
        }
        let parsed = self.parse_select(conn, stmt)?;
        if let Some(function) = calls(&parsed) {
            bail!("{function}() is not available in read-only SQL: write the query out");
        }
        Ok(())
    }

    /// What DuckDB objects to in SQL a model wrote, found by planning each statement and
    /// running none. Table functions are refused first, because planning one opens its
    /// file; a view over files still has their headers read here, on this machine.
    pub fn dry_run(&self, text: &str) -> Option<Problem> {
        fn reads_a_file(v: &Value) -> bool {
            match v {
                Value::Object(map) => {
                    map.get("type") == Some(&json!("TABLE_FUNCTION"))
                        || map.values().any(reads_a_file)
                }
                Value::Array(items) => items.iter().any(reads_a_file),
                _ => false,
            }
        }
        // Our own refusals and DuckDB's parser quote only the SQL they were given.
        let ours = |e: anyhow::Error| Problem {
            text: e.to_string(),
            names_only: true,
        };
        let conn = match self.conn() {
            Ok(conn) => conn,
            Err(e) => return Some(ours(e)),
        };
        let statements = sql::split_statements(text);
        if statements.is_empty() {
            return Some(ours(anyhow!("nothing to run")));
        }
        for s in &statements {
            let checked = crate::sources::check_database_access(s)
                .and_then(|()| self.check_select(&conn, s))
                .and_then(|()| self.parse_select(&conn, s));
            match checked {
                Err(e) => return Some(ours(e)),
                Ok(parsed) if reads_a_file(&parsed) => {
                    return Some(ours(anyhow!(
                        "query the listed tables only: no table functions such as read_csv or read_parquet"
                    )));
                }
                Ok(_) => {}
            }
            if let Err(e) = conn.prepare(s) {
                let text = e.to_string();
                // Binding and catalog errors name tables, columns and types. Anything else
                // (a file that would not open or parse) may quote what a file holds.
                let names_only = ["Binder Error", "Catalog Error", "Parser Error"]
                    .iter()
                    .any(|kind| text.starts_with(kind));
                return Some(Problem { text, names_only });
            }
        }
        None
    }

    /// DuckDB's summary of each column of `t`: type, range, distinct count, nulls.
    pub fn summarize(&self, t: &sql::TableRef, id: Option<&str>) -> Result<QueryResult> {
        // shortcut: only the first SUMMARY_ROWS rows are read, so a huge table stays cheap;
        // sample properly if the head of a table proves unrepresentative.
        // Not a read-only request: SUMMARIZE is not a SELECT, and this text is ours.
        // One row comes back per column, so the cap on a query's rows does not apply.
        self.run_capped(
            &format!("SUMMARIZE SELECT * FROM {} LIMIT {SUMMARY_ROWS}", t.sql()),
            false,
            id,
            Arc::default(),
            usize::MAX,
        )
    }

    /// Extensions this build carries, so they need no download.
    pub fn embedded_extensions(&self) -> &[&'static str] {
        &self.embedded
    }

    /// Stop the query registered as `id`. `false` if it is not running.
    pub fn cancel(&self, id: &str) -> bool {
        let entry = self.running.lock().ok().and_then(|m| m.get(id).cloned());
        let Some((handle, stop, seen_through)) = entry else {
            return false;
        };
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        handle.interrupt();
        // DuckDB only stops a statement that is running: an interrupt that lands in the
        // instant before it starts is lost, and the query would then run to its end.
        // So the first cancel of a run keeps asking until that run is no longer listed
        // (the same id may by then belong to a later run, which is left alone). The
        // run's own mark says whether that is under way: `stop` may have been set
        // already by whoever shares it.
        if !seen_through.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let (running, id) = (Arc::clone(&self.running), id.to_owned());
            std::thread::spawn(move || {
                let listed = || {
                    running.lock().is_ok_and(|map| {
                        map.get(&id)
                            .is_some_and(|(_, _, mark)| Arc::ptr_eq(mark, &seen_through))
                    })
                };
                while listed() {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    handle.interrupt();
                }
            });
        }
        true
    }

    /// Check and run everything but the last statement; return the last.
    fn lead_in(&self, conn: &Connection, text: &str, read_only: bool) -> Result<String> {
        let mut statements = sql::split_statements(text);
        for s in &statements {
            crate::sources::check_database_access(s)?;
        }
        if read_only {
            for s in &statements {
                self.check_select(conn, s)?;
            }
        }
        let last = statements.pop().context("nothing to run")?;
        // Each is noted for the run's record just before it runs: a statement that is
        // never reached is no part of what the run read and wrote.
        for s in &statements {
            halted()?;
            crate::lineage::note(conn, s);
            conn.execute_batch(s)?;
        }
        // The last one is the caller's to run, at once.
        halted()?;
        crate::lineage::note(conn, &last);
        Ok(last)
    }

    /// Run every statement in `text`; return the last one's rows. A query
    /// given an `id` can be stopped with [`Engine::cancel`].
    /// Fetch the members of archives that `text` names and point the SQL
    /// at the local copies.
    fn with_archives(
        &self,
        text: &str,
        stop: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(String, Scratch)> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        // One folder per query and per archive in it: queries never see each other's files.
        let scratch = Scratch(
            self.archives.join(
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    .to_string(),
            ),
        );
        let mut n = 0;
        let mut budget = crate::archive::Budget::default();
        budget.stop = Arc::clone(stop);
        let text = crate::archive::rewrite(text, |spec| {
            n += 1;
            let root = scratch.0.join(n.to_string());
            let poisoned = |_| anyhow!("engine lock poisoned");
            let sources = self.fetchers.lock().map_err(poisoned)?.clone();
            let allowed = self
                .allowed
                .lock()
                .map_err(|_| anyhow!("engine lock poisoned"))?
                .clone();
            crate::archive::fetch(spec, &root, &sources, allowed.as_deref(), &mut budget)
                .with_context(|| format!("archive {}", spec.archive))
        })?;
        Ok((text, scratch))
    }

    /// Make a Parquet file a local table that any later query can read,
    /// replacing one of the same name. Local memory only: never a catalog.
    /// Cancellable like a query, through `id` and `stop`.
    pub fn load_parquet(
        &self,
        name: &str,
        path: &std::path::Path,
        id: &str,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        let file = path.to_str().context("the file's path is not text")?;
        let conn = self.conn()?;
        self.running
            .lock()
            .map_err(|_| anyhow!("engine lock poisoned"))?
            .insert(
                id.to_owned(),
                (conn.interrupt_handle(), Arc::clone(&stop), Stop::default()),
            );
        let _registered = Registered(&self.running, Some(id));
        halted()?;
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            bail!("Query cancelled.");
        }
        conn.execute_batch(&format!(
            "CREATE OR REPLACE TABLE memory.main.{} AS FROM read_parquet({})",
            sql::quote_ident(name),
            sql::quote_lit(file)
        ))?;
        Ok(())
    }

    pub fn run(&self, text: &str, read_only: bool, id: Option<&str>) -> Result<QueryResult> {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.run_stoppable(text, read_only, id, stop)
    }

    /// As `run`, with a stop flag the caller owns: once it is set, even
    /// before this is called, the query does not go on.
    pub fn run_stoppable(
        &self,
        text: &str,
        read_only: bool,
        id: Option<&str>,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<QueryResult> {
        self.run_capped(text, read_only, id, stop, self.max_rows)
    }

    fn run_capped(
        &self,
        text: &str,
        read_only: bool,
        id: Option<&str>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        max_rows: usize,
    ) -> Result<QueryResult> {
        let started = Instant::now();
        let conn = self.conn()?;
        // Registered before any archive is fetched, so Stop works from the first moment.
        if let Some(id) = id {
            let mut map = self
                .running
                .lock()
                .map_err(|_| anyhow!("engine lock poisoned"))?;
            map.insert(
                id.to_owned(),
                (conn.interrupt_handle(), Arc::clone(&stop), Stop::default()),
            );
        }
        let _registered = Registered(&self.running, id);
        let prepared = self.with_archives(text, &stop);
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            bail!("Query cancelled.");
        }
        let (text, _scratch) = prepared?;
        let text = &text;
        self.run_on(&conn, text, read_only, started, max_rows)
            .map_err(|e| match e.to_string() {
                m if m.to_lowercase().contains("interrupt") => anyhow!("Query cancelled."),
                _ => e,
            })
    }

    fn run_on(
        &self,
        conn: &Connection,
        text: &str,
        read_only: bool,
        started: Instant,
        max_rows: usize,
    ) -> Result<QueryResult> {
        let last = self.lead_in(conn, text, read_only)?;
        let mut stmt = conn.prepare(&last)?;
        let stream = stmt.stream_arrow([])?;
        let schema = stream.get_schema();
        let (mut batches, mut rows, mut truncated) = (Vec::new(), 0, false);
        for batch in stream {
            let batch = batch?;
            let room = max_rows - rows;
            truncated = batch.num_rows() > room;
            let batch = batch.slice(0, batch.num_rows().min(room));
            rows += batch.num_rows();
            batches.push(batch);
            if truncated {
                break;
            }
        }
        Ok(QueryResult {
            schema,
            batches,
            truncated,
            elapsed_ms: started.elapsed().as_millis(),
        })
    }

    /// Run every statement in `text` and write the last one's whole result
    /// (no row cap) to `path`. The file extension picks the format.
    /// `Ok(false)`: the last statement returns no rows (say, a CREATE), so
    /// it was run and no file was written.
    pub fn export(&self, text: &str, read_only: bool, path: &Path) -> Result<bool> {
        let format = match path.extension().and_then(|e| e.to_str()) {
            Some("csv") => "CSV, HEADER",
            Some("parquet") => "PARQUET",
            Some("json") => "JSON",
            _ => bail!("output file must end in .csv, .parquet or .json"),
        };
        let (text, _scratch) = self.with_archives(text, &Default::default())?;
        let text = &text;
        let target = path.to_str().context("output path is not valid UTF-8")?;
        let conn = self.conn()?;
        let last = self.lead_in(&conn, text, read_only)?;
        if self.parse_select(&conn, &last).is_err() {
            conn.execute_batch(&last)?;
            return Ok(false);
        }
        // The newline keeps a trailing `-- comment` from swallowing the bracket.
        conn.execute_batch(&format!(
            "COPY ({last}\n) TO {} (FORMAT {format})",
            sql::quote_lit(target)
        ))?;
        Ok(true)
    }

    /// Replace local table `table` with `rows` of text, converting each
    /// column to its DuckDB type. `Ok(false)` means a conversion failed and
    /// the columns were left as text.
    pub fn load_rows(
        &self,
        table: &str,
        columns: &[(String, String)],
        rows: &[Vec<Option<String>>],
    ) -> Result<bool> {
        if columns.is_empty() {
            bail!("the result has no columns");
        }
        if let Some(bad) = rows.iter().position(|r| r.len() != columns.len()) {
            bail!(
                "row {bad} has {} values for {} columns",
                rows[bad].len(),
                columns.len()
            );
        }
        let conn = self.conn()?;
        let stage = format!("__stage_{table}");
        let (stage_q, table_q) = (sql::quote_ident(&stage), sql::quote_ident(table));
        let text_cols: Vec<_> = (0..columns.len())
            .map(|i| format!("c{i} VARCHAR"))
            .collect();
        conn.execute_batch(&format!(
            "CREATE OR REPLACE TABLE {stage_q} ({})",
            text_cols.join(", ")
        ))?;
        let outcome = (|| -> Result<bool> {
            let mut appender = conn.appender(&stage)?;
            for row in rows {
                appender.append_row(duckdb::appender_params_from_iter(row))?;
            }
            drop(appender);
            let select = |typed: bool| {
                let cols: Vec<_> = columns
                    .iter()
                    .enumerate()
                    .map(|(i, (name, ty))| match typed {
                        true => format!("CAST(c{i} AS {ty}) AS {}", sql::quote_ident(name)),
                        false => format!("c{i} AS {}", sql::quote_ident(name)),
                    })
                    .collect();
                format!(
                    "CREATE OR REPLACE TABLE {table_q} AS SELECT {} FROM {stage_q}",
                    cols.join(", ")
                )
            };
            if conn.execute_batch(&select(true)).is_ok() {
                return Ok(true);
            }
            conn.execute_batch(&select(false))?;
            Ok(false)
        })();
        conn.execute_batch(&format!("DROP TABLE IF EXISTS {stage_q}"))?;
        outcome
    }

    /// Point DuckDB at one workspace's Unity Catalog with `token`. `first`
    /// also loads the extensions and attaches the catalogs. Errors never
    /// contain the token.
    /// How to make an extension available: from the binary, or by download
    /// while that is still allowed.
    fn load_sql(&self, ext: &str) -> String {
        let enforced = self.enforced.load(std::sync::atomic::Ordering::Relaxed);
        use crate::extensions::{AWS_EXTENSIONS, AWS_REPOSITORY};
        match (self.embedded.contains(&ext) || enforced, ext) {
            (true, _) if AWS_EXTENSIONS.contains(&ext) => {
                format!("LOAD {ext} FROM {AWS_REPOSITORY};\n")
            }
            // A build without them fetches AWS's extensions from AWS, which signs them.
            (false, _) if AWS_EXTENSIONS.contains(&ext) => format!(
                "CREATE EXTENSION REPOSITORY IF NOT EXISTS aws.amazon.com; INSTALL {ext} FROM aws.amazon.com; LOAD {ext} FROM aws.amazon.com;\n"
            ),
            (true, _) => format!("LOAD {ext};\n"),
            // sshfs is a community extension, so it has its own repository.
            (false, "sshfs") => "INSTALL sshfs FROM community; LOAD sshfs;\n".to_owned(),
            (false, _) => format!("INSTALL {ext}; LOAD {ext};\n"),
        }
    }

    /// From here on SQL can reach only `dirs` (hosts, buckets, folders) and
    /// `files`, and cannot install extensions. DuckDB does not let this be
    /// undone, so everything that will be needed is loaded first.
    pub fn enforce(&self, extensions: &[String], dirs: &[String], files: &[String]) -> Result<()> {
        let list = |items: &[String]| {
            items
                .iter()
                .map(|i| sql::quote_lit(i))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut dirs = dirs.to_vec();
        dirs.push(format!(
            "{}{}",
            self.archives.display(),
            std::path::MAIN_SEPARATOR
        ));
        let dirs = &dirs[..];
        let mut batch: String = extensions.iter().map(|e| self.load_sql(e)).collect();
        batch.push_str(&format!(
            "SET allowed_directories = [{}];\nSET allowed_paths = [{}];\nSET enable_external_access = false;\n",
            list(dirs),
            list(files)
        ));
        self.conn()?
            .execute_batch(&batch)
            .context("could not switch on the network allowlist")?;
        // ucnb's own downloads obey the same list, minus its private folder.
        *self
            .allowed
            .lock()
            .map_err(|_| anyhow!("engine lock poisoned"))? = Some(dirs[..dirs.len() - 1].to_vec());
        self.enforced
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    pub fn apply_token(&self, name: &str, ws: &Workspace, token: &str, first: bool) -> Result<()> {
        let mut batch = String::new();
        if first {
            // httpfs and delta are pulled in by unity_catalog; load them
            // explicitly only when they are embedded, so nothing is fetched.
            let base = ["httpfs", "delta"]
                .into_iter()
                .filter(|e| self.embedded.contains(e));
            for ext in base
                .chain(["unity_catalog"])
                .chain(ws.extensions.iter().map(String::as_str))
            {
                batch.push_str(&self.load_sql(ext));
            }
        }
        batch.push_str(&sql::secret_sql(name, ws, token));
        if first || ws.reattach_on_refresh {
            for c in &ws.catalogs {
                if !first {
                    batch.push_str(&sql::detach_sql(ws, c));
                }
                batch.push_str(&sql::attach_sql(name, ws, c));
            }
        }
        self.conn()?
            .execute_batch(&batch)
            .map_err(|e| anyhow!("{}", sql::scrub(&e.to_string(), token)))
    }

    /// Give DuckDB an external source's credential. Errors never contain it.
    pub fn apply_source(&self, prepared: &crate::sources::Prepared) -> Result<()> {
        let load: String = prepared
            .extensions
            .iter()
            .map(|e| self.load_sql(e))
            .collect();
        // Held across the DuckDB update, so the two copies of a credential
        // change together and a failed update changes neither.
        let mut all = self
            .fetchers
            .lock()
            .map_err(|_| anyhow!("engine lock poisoned"))?;
        let conn = self.conn()?;
        let applied = conn.execute_batch(&format!("{load}{}", prepared.sql));
        // Also after a failure, which would otherwise leave a credential behind.
        let tidied = conn.execute_batch(&prepared.after);
        applied.and(tidied).map_err(|e| {
            let scrubbed = prepared
                .sensitive
                .iter()
                .fold(e.to_string(), |text, secret| sql::scrub(&text, secret));
            anyhow!("{scrubbed}")
        })?;
        all.retain(|(scope, _)| *scope != prepared.scope);
        if let Some(cred) = &prepared.fetch {
            all.push((prepared.scope.clone(), cred.clone()));
        }
        Ok(())
    }

    /// The views in an attached catalog, as (schema, view).
    pub fn views_in(&self, catalog: &str) -> Result<Vec<(String, String)>> {
        let rows = self.list(
            "SELECT schema_name, view_name FROM duckdb_views() WHERE database_name = ? AND NOT internal",
            &[catalog],
            2,
        )?;
        Ok(rows
            .into_iter()
            .map(|mut r| (r.remove(0), r.remove(0)))
            .collect())
    }

    fn list(&self, query: &str, params: &[&str], width: usize) -> Result<Vec<Vec<String>>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(query)?;
        let rows = stmt.query_map(duckdb::params_from_iter(params), |r| {
            (0..width).map(|i| r.get::<_, String>(i)).collect()
        })?;
        Ok(rows.collect::<duckdb::Result<_>>()?)
    }

    pub fn catalogs(&self) -> Result<Vec<Vec<String>>> {
        self.list(
            "SELECT database_name FROM duckdb_databases() WHERE NOT internal ORDER BY 1",
            &[],
            1,
        )
    }

    pub fn schemas(&self, catalog: &str) -> Result<Vec<Vec<String>>> {
        self.list(
            "SELECT schema_name FROM information_schema.schemata \
             WHERE catalog_name = ? AND schema_name NOT IN ('information_schema', 'pg_catalog') ORDER BY 1",
            &[catalog],
            1,
        )
    }

    pub fn tables(&self, catalog: &str, schema: &str) -> Result<Vec<Vec<String>>> {
        self.list(
            "SELECT table_name, table_type FROM information_schema.tables \
             WHERE table_catalog = ? AND table_schema = ? ORDER BY 1",
            &[catalog, schema],
            2,
        )
    }

    /// Names match in any case of A to Z, as they do in DuckDB's own SQL. Not `lower()`:
    /// that also folds letters such as Á, and DuckDB keeps "Á" and "á" as two tables.
    pub fn columns(&self, t: &sql::TableRef) -> Result<Vec<Vec<String>>> {
        const FOLD: &str = "'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz'";
        self.list(
            &format!(
                "SELECT column_name, data_type FROM information_schema.columns \
                 WHERE translate(table_catalog, {FOLD}) = translate(?, {FOLD}) \
                 AND translate(table_schema, {FOLD}) = translate(?, {FOLD}) \
                 AND translate(table_name, {FOLD}) = translate(?, {FOLD}) \
                 ORDER BY ordinal_position"
            ),
            &[&t.catalog, &t.schema, &t.table],
            2,
        )
    }
}

/// Every cell as DuckDB-style text, `None` for NULL. For tests and debugging.
pub fn text_rows(batches: &[RecordBatch]) -> Result<Vec<Vec<Option<String>>>> {
    use arrow::util::display::{ArrayFormatter, FormatOptions};
    let opts = FormatOptions::default();
    let mut out = Vec::new();
    for batch in batches {
        let cols = batch
            .columns()
            .iter()
            .map(|c| {
                Ok((
                    c.logical_nulls(),
                    ArrayFormatter::try_new(c.as_ref(), &opts)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        for i in 0..batch.num_rows() {
            out.push(
                cols.iter()
                    .map(|(nulls, text)| {
                        // An all-NULL column carries no validity bitmap, so ask logically.
                        let null = nulls.as_ref().is_some_and(|n| n.is_null(i));
                        (!null).then(|| text.value(i).to_string())
                    })
                    .collect(),
            );
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(r: &QueryResult) -> Vec<Vec<Option<String>>> {
        text_rows(&r.batches).unwrap()
    }

    fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
        cells.iter().map(|c| c.map(str::to_owned)).collect()
    }

    #[test]
    fn a_query_whose_owner_already_stopped_never_runs() {
        let e = Engine::open(100).unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = e.run_stoppable("SELECT 1", true, Some("q"), stop).err();
        assert_eq!(
            err.map(|e| e.to_string()).as_deref(),
            Some("Query cancelled.")
        );
        assert!(!e.cancel("q"), "nothing is left registered");
    }

    #[test]
    fn each_archive_query_gets_its_own_folder_and_cleans_up() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        w.start_file("a.csv", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"x\n1\n").unwrap();
        w.finish().unwrap();
        let e = Engine::open(100).unwrap();
        let p = path.display();
        let listing = e
            .run(&format!("SELECT name FROM 'zip://{p}'"), true, None)
            .unwrap();
        assert_eq!(text(&listing), [row(&[Some("a.csv")])]);
        // The listing file of the query before is not there to be matched.
        let all = e
            .run(
                &format!("SELECT count(*) FROM read_csv('zip://{p}/**.csv', filename = true)"),
                true,
                None,
            )
            .unwrap();
        assert_eq!(text(&all), [row(&[Some("1")])]);
        assert_eq!(
            std::fs::read_dir(&e.archives).unwrap().count(),
            0,
            "nothing is left behind"
        );
    }

    #[test]
    fn runs_multi_statement_cells_and_keeps_exact_types() {
        let e = Engine::open(100).unwrap();
        let r = e
            .run(
                "CREATE TABLE t AS SELECT 1 AS i, 'a;b' AS s, DATE '2026-01-02' AS d, \
                 1.50::DECIMAL(9,2) AS m, 9007199254740993::BIGINT AS big, NULL AS n, true AS b; \
                 SELECT * FROM t;",
                false,
                None,
            )
            .unwrap();
        let types: Vec<_> = r
            .schema
            .fields()
            .iter()
            .map(|f| f.data_type().to_string())
            .collect();
        assert_eq!(
            types[..5],
            ["Int32", "Utf8", "Date32", "Decimal128(9, 2)", "Int64"]
        );
        assert_eq!(
            text(&r),
            [row(&[
                Some("1"),
                Some("a;b"),
                Some("2026-01-02"),
                Some("1.50"),
                Some("9007199254740993"),
                None,
                Some("true")
            ])]
        );
        assert!(!r.truncated);
    }

    #[test]
    fn ipc_stream_round_trips() {
        let e = Engine::open(100).unwrap();
        let r = e
            .run(
                "SELECT i, i::DECIMAL(9,2) / 4 AS q FROM range(3) t(i)",
                true,
                None,
            )
            .unwrap();
        let read = arrow::ipc::reader::StreamReader::try_new(
            std::io::Cursor::new(r.to_ipc().unwrap()),
            None,
        )
        .unwrap();
        let batches: Vec<_> = read.collect::<std::result::Result<_, _>>().unwrap();
        assert_eq!(text_rows(&batches).unwrap(), text(&r));
        assert_eq!(text(&r)[1], row(&[Some("1"), Some("0.25")]));
        // An empty result still carries its columns.
        let empty = e.run("SELECT 1 AS a WHERE false", true, None).unwrap();
        let read = arrow::ipc::reader::StreamReader::try_new(
            std::io::Cursor::new(empty.to_ipc().unwrap()),
            None,
        )
        .unwrap();
        assert_eq!(read.schema().field(0).name(), "a");
    }

    #[test]
    fn export_writes_whole_results_in_three_formats() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(3).unwrap();
        e.set_var("top", "20").unwrap();
        assert!(e.set_var("a b", "1").is_err());
        let sql = "SELECT i, i * 2 AS d FROM range(getvariable('top')::BIGINT) t(i) -- trailing";
        for ext in ["csv", "parquet", "json"] {
            let path = dir.path().join(format!("out.{ext}"));
            assert!(e.export(sql, true, &path).unwrap());
            let back = e
                .run(
                    &format!("SELECT count(*), max(d) FROM '{}'", path.display()),
                    true,
                    None,
                )
                .unwrap();
            // Twenty rows, although the row cap for the browser is three.
            assert_eq!(text(&back), [row(&[Some("20"), Some("38")])], "{ext}");
        }
        assert!(e.export(sql, true, &dir.path().join("out.txt")).is_err());
        let err = e
            .export("DROP TABLE x", true, &dir.path().join("x.csv"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("read-only"), "{err}");
        // A statement with no rows still runs; it just writes nothing.
        let none = dir.path().join("none.csv");
        assert!(!e.export("CREATE TABLE made(i INT)", false, &none).unwrap());
        // query() is allowed when writing is, and still exports; a read-only export refuses it.
        let dynamic = dir.path().join("dynamic.csv");
        let sql = "SELECT * FROM query('SELECT 42 AS n')";
        assert!(e.export(sql, false, &dynamic).unwrap());
        assert!(std::fs::read_to_string(&dynamic).unwrap().contains("42"));
        assert!(e.export(sql, true, &dynamic).is_err());
        assert!(!none.exists() && e.run("FROM made", true, None).is_ok());
    }

    #[test]
    fn load_rows_types_columns_and_falls_back_to_text() {
        let e = Engine::open(100).unwrap();
        let cols = |types: [&str; 3]| -> Vec<(String, String)> {
            ["sport", "stake", "day"]
                .iter()
                .zip(types)
                .map(|(n, t)| (n.to_string(), t.to_string()))
                .collect()
        };
        let rows = vec![
            row(&[Some("football"), Some("120.50"), Some("2026-12-01")]),
            row(&[Some("it's"), None, Some("2026-12-02")]),
        ];
        assert!(
            e.load_rows(
                "genie_a",
                &cols(["VARCHAR", "DECIMAL(12,2)", "DATE"]),
                &rows
            )
            .unwrap()
        );
        let r = e
            .run(
                "SELECT sum(stake), max(day), count(*) FROM genie_a",
                true,
                None,
            )
            .unwrap();
        assert_eq!(
            text(&r),
            [row(&[Some("120.50"), Some("2026-12-02"), Some("2")])]
        );
        // Loading again replaces, not appends.
        assert!(
            e.load_rows(
                "genie_a",
                &cols(["VARCHAR", "DECIMAL(12,2)", "DATE"]),
                &rows[..1]
            )
            .unwrap()
        );
        assert_eq!(e.run("FROM genie_a", true, None).unwrap().num_rows(), 1);
        // A value that does not fit its declared type keeps everything as text.
        assert!(
            !e.load_rows("genie_b", &cols(["BIGINT", "VARCHAR", "VARCHAR"]), &rows)
                .unwrap()
        );
        let r = e
            .run("SELECT sport FROM genie_b ORDER BY 1", true, None)
            .unwrap();
        assert_eq!(text(&r), [row(&[Some("football")]), row(&[Some("it's")])]);
        assert!(
            e.load_rows(
                "genie_c",
                &cols(["VARCHAR", "VARCHAR", "VARCHAR"]),
                &[row(&[Some("x")])]
            )
            .is_err()
        );
        let left: Vec<_> = e
            .tables("memory", "main")
            .unwrap()
            .into_iter()
            .map(|t| t[0].clone())
            .collect();
        assert_eq!(
            left,
            ["genie_a", "genie_b"],
            "no staging tables left behind"
        );
    }

    #[test]
    fn rust_functions_work_from_sql_on_every_connection() {
        let e = Engine::open(100).unwrap();
        // Read-only mode, on a cloned connection, over a column with a NULL.
        let r = e
            .run(
                "SELECT price, odds_to_decimal(price) AS d FROM (VALUES ('5/2'), ('-200'), ('rubbish'), (NULL)) v(price)",
                true,
                None,
            )
            .unwrap();
        let got: Vec<_> = text(&r).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(
            got,
            [Some("3.5".to_owned()), Some("1.5".to_owned()), None, None]
        );
        // A whole column at once, across DuckDB's batches.
        let r = e
            .run(
                "SELECT count(*), sum(odds_to_decimal(i || '/1')) FROM range(5000) t(i)",
                true,
                None,
            )
            .unwrap();
        assert_eq!(text(&r), [row(&[Some("5000"), Some("12502500.0")])]);
    }

    #[test]
    fn row_cap_truncates() {
        let e = Engine::open(10).unwrap();
        let r = e.run("SELECT * FROM range(5000)", true, None).unwrap();
        assert_eq!(r.num_rows(), 10);
        assert!(r.truncated);
        let r = e.run("SELECT * FROM range(10)", true, None).unwrap();
        assert_eq!(r.num_rows(), 10);
        assert!(!r.truncated);
    }

    #[test]
    fn a_running_query_can_be_cancelled() {
        let e = Arc::new(Engine::open(10).unwrap());
        assert!(!e.cancel("q1"), "nothing is running yet");
        let worker = {
            let e = Arc::clone(&e);
            std::thread::spawn(move || {
                e.run(
                    "SELECT count(*) FROM range(100000000000) a, range(1000) b",
                    true,
                    Some("q1"),
                )
            })
        };
        let started = Instant::now();
        while !e.cancel("q1") {
            assert!(started.elapsed().as_secs() < 10, "query never registered");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Give the statement a moment to be in flight, then make sure it stops.
        std::thread::sleep(std::time::Duration::from_millis(200));
        e.cancel("q1");
        let err = worker
            .join()
            .unwrap()
            .err()
            .expect("query should not finish")
            .to_string();
        assert_eq!(err, "Query cancelled.");
        assert!(started.elapsed().as_secs() < 30);
        assert!(!e.cancel("q1"), "a finished query is forgotten");
        // The engine is still usable afterwards.
        assert_eq!(e.run("SELECT 1", true, Some("q1")).unwrap().num_rows(), 1);
    }

    #[test]
    fn a_source_that_fails_to_attach_leaves_no_credential_behind() {
        let e = Engine::open(10).unwrap();
        let secrets = || -> i64 {
            e.conn()
                .unwrap()
                .query_row("SELECT count(*) FROM duckdb_secrets()", [], |r| r.get(0))
                .unwrap()
        };
        // Load only: core_functions is part of DuckDB, and INSTALL would go to the network.
        e.enforced.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut source = crate::sources::Prepared {
            extensions: &["core_functions"],
            sql: "CREATE TEMPORARY SECRET left_over (TYPE http, BEARER_TOKEN 'tok'); ATTACH '/no/such/dir/x.duckdb' AS gone (READ_ONLY);".into(),
            after: "DROP SECRET IF EXISTS left_over;".into(),
            sensitive: vec!["tok".into()],
            scope: "x".into(),
            fetch: None,
        };
        assert!(e.apply_source(&source).is_err());
        assert_eq!(secrets(), 0);
        // And after a success just the same.
        source.sql = "CREATE TEMPORARY SECRET left_over (TYPE http, BEARER_TOKEN 'tok');".into();
        e.apply_source(&source).unwrap();
        assert_eq!(secrets(), 0);
    }

    #[test]
    fn read_only_blocks_everything_but_select() {
        let e = Engine::open(10).unwrap();
        e.run("CREATE TABLE t(i INT)", false, None).unwrap();
        for ok in [
            "SELECT 1",
            "WITH a AS (SELECT 1 AS x) SELECT * FROM a",
            "FROM t",
            "DESCRIBE t",
            "SHOW TABLES",
            "SUMMARIZE t",
            "SELECT 1; SELECT 2",
            // A column or schema called query is not a call.
            "SELECT query FROM (SELECT 1 AS query)",
        ] {
            e.run(ok, true, None)
                .unwrap_or_else(|err| panic!("{ok}: {err}"));
        }
        for bad in [
            "INSERT INTO t VALUES (1)",
            // SQL run from text, however the call is spelled.
            "SELECT * FROM query('SELECT 1')",
            "SELECT * FROM \"query\"('SELECT 1')",
            "SELECT * FROM Query/*a /*nested*/ a*/ -- b\n ('SELECT ' || '1')",
            "SELECT * FROM main.query_table('t')",
            "WITH a AS (SELECT * FROM query('SELECT 1')) SELECT (SELECT count(*) FROM a)",
            "DROP TABLE t",
            "COPY t TO '/tmp/ucnb-should-not-exist.csv'",
            "ATTACH ':memory:' AS x",
            "WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a",
            "SELECT 1; DELETE FROM t",
            "SET memory_limit='1GB'",
            "PRAGMA database_list",
            "CALL pragma_version()",
            "EXPORT DATABASE '/tmp/ucnb-should-not-exist'",
            "CREATE SECRET s (TYPE s3, KEY_ID 'a', SECRET 'b')",
            "USE memory",
            "DETACH memory",
            "INSTALL httpfs",
            "LOAD httpfs",
            "UPDATE t SET i = 1",
            "ALTER TABLE t ADD COLUMN j INT",
        ] {
            let err = e.run(bad, true, None).err().expect(bad).to_string();
            assert!(err.contains("read-only"), "{bad}: {err}");
        }
        assert!(!std::path::Path::new("/tmp/ucnb-should-not-exist.csv").exists());
    }

    #[test]
    fn browses_catalog() {
        let e = Engine::open(10).unwrap();
        e.run(
            "CREATE SCHEMA s; CREATE TABLE s.t(a INT, b VARCHAR)",
            false,
            None,
        )
        .unwrap();
        assert!(e.catalogs().unwrap().contains(&vec!["memory".to_owned()]));
        assert!(e.schemas("memory").unwrap().contains(&vec!["s".to_owned()]));
        assert_eq!(e.tables("memory", "s").unwrap(), [["t", "BASE TABLE"]]);
        let t = sql::TableRef {
            catalog: "memory".into(),
            schema: "s".into(),
            table: "t".into(),
        };
        assert_eq!(e.columns(&t).unwrap(), [["a", "INTEGER"], ["b", "VARCHAR"]]);
        // Found in any case of A to Z, but "Á" and "á" are two tables to DuckDB.
        e.run(
            "CREATE TABLE s.\"Á\"(upper INT); CREATE TABLE s.\"á\"(lower INT)",
            false,
            None,
        )
        .unwrap();
        let named = |table: &str| {
            e.columns(&sql::TableRef {
                catalog: "MEMORY".into(),
                schema: "S".into(),
                table: table.into(),
            })
            .unwrap()
        };
        assert_eq!(named("T"), [["a", "INTEGER"], ["b", "VARCHAR"]]);
        assert_eq!(named("Á"), [["upper", "INTEGER"]]);
        assert_eq!(named("á"), [["lower", "INTEGER"]]);

        // A dry run finds what DuckDB would refuse, and runs nothing.
        assert!(e.dry_run("SELECT a FROM s.t").is_none());
        let wrong = e.dry_run("SELECT nope FROM s.t").unwrap();
        assert!(
            wrong.text.contains("nope") && wrong.names_only,
            "{}",
            wrong.text
        );
        assert!(e.dry_run("DELETE FROM s.t").is_some());
        assert!(
            e.dry_run("CREATE TABLE s.made AS SELECT 1; SELECT 1")
                .is_some()
        );
        // A table function would open its file to be planned, so it is refused unopened;
        // a file reached through a view is opened, and what it says stays on this machine.
        let dir = tempfile::tempdir().unwrap();
        let csv = dir.path().join("secret.csv");
        std::fs::write(&csv, "name,amount\nprivate-value,not-a-number\n").unwrap();
        let read = format!(
            "read_csv({}, columns = {{'name': 'VARCHAR', 'amount': 'INT'}})",
            sql::quote_lit(&csv.display().to_string())
        );
        let refused = e.dry_run(&format!("SELECT * FROM {read}")).unwrap();
        assert!(
            refused.names_only && refused.text.contains("listed tables only"),
            "{}",
            refused.text
        );
        assert!(
            e.dry_run(&format!(
                "SELECT * FROM s.t WHERE a IN (SELECT amount FROM {read})"
            ))
            .is_some()
        );
        e.run(
            &format!("CREATE VIEW s.gone AS SELECT * FROM {read}"),
            false,
            None,
        )
        .unwrap();
        std::fs::remove_file(&csv).unwrap();
        let unreadable = e.dry_run("SELECT * FROM s.gone").unwrap();
        assert!(!unreadable.names_only, "{}", unreadable.text);
        e.run("DROP VIEW s.gone", false, None).unwrap();
        assert!(
            e.tables("memory", "s")
                .unwrap()
                .iter()
                .all(|r| r[0] != "made")
        );

        e.run("INSERT INTO s.t VALUES (1, 'x'), (5, NULL)", false, None)
            .unwrap();
        let stats = text(&e.summarize(&t, None).unwrap());
        assert_eq!(stats.len(), 2);
        // One row per column, whatever the cap on a query's rows.
        let tight = Engine::open(1).unwrap();
        tight
            .run(
                "CREATE SCHEMA s; CREATE TABLE s.t(a INT, b VARCHAR)",
                false,
                None,
            )
            .unwrap();
        let all = tight.summarize(&t, None).unwrap();
        assert!(all.num_rows() == 2 && !all.truncated);
        assert_eq!(
            stats[0][..4],
            row(&[Some("a"), Some("INTEGER"), Some("1"), Some("5")])[..]
        );
    }
}
