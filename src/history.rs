//! Run history: what every job run did, kept where any engine can query it.
//!
//! A run that ends writes one small record (who, when, how it ended and why) under
//! `runs/<date>/`. `ucnb jobs fold`, run hourly, gathers each date's records into one
//! Parquet file under `days/<date>/` and removes them: a table of every run, however
//! many there have been. A run the platform kills outright writes nothing, and its
//! missing record is what says so.
//!
//! Kept in a folder, or in a bucket over the S3 API (AWS, or any store that speaks it).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::History;
use crate::store::Bucket;

/// Where the history is kept.
pub enum Place {
    Dir(PathBuf),
    /// A bucket, and the folder in it (empty, or ending in `/`).
    Bucket(Bucket, String),
}

impl Place {
    pub async fn open(cfg: &History) -> Result<Place> {
        let Some(rest) = cfg.url.strip_prefix("s3://") else {
            if cfg.url.contains("://") {
                bail!("[history] url must be a folder or start with s3://");
            }
            return Ok(Place::Dir(PathBuf::from(&cfg.url)));
        };
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let prefix = prefix.trim_matches('/');
        // What a key may hold: see `Bucket`. And no `.`, `..` or empty step: an address
        // is tidied on its way to the store and a listing's prefix is not, so records
        // would be written in one place and looked for in another.
        let plain = |step: &str| {
            !matches!(step, "" | "." | "..")
                && step
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        };
        if !prefix.is_empty() && !prefix.split('/').all(plain) {
            bail!(
                "[history] url: the folder may hold only letters, digits, . _ - and /, with no . or .. step"
            );
        }
        let region = cfg
            .region
            .as_deref()
            .context("[history] needs region for an s3:// url")?;
        Ok(Place::Bucket(
            Bucket::new(bucket, region, cfg.endpoint.as_deref()).await?,
            match prefix.is_empty() {
                true => String::new(),
                false => format!("{prefix}/"),
            },
        ))
    }

    async fn put(&self, name: &str, bytes: Vec<u8>) -> Result<()> {
        match self {
            Place::Dir(dir) => {
                let path = dir.join(name);
                let folder = path.parent().context("no folder")?;
                std::fs::create_dir_all(folder)?;
                // Whole or not at all: a reader never sees half a file.
                let part = path.with_extension("part");
                // And on the disk before this returns: a fold removes what the file
                // was made from straight after, and a power cut must not lose both.
                let mut file = std::fs::File::create(&part)?;
                std::io::Write::write_all(&mut file, &bytes)?;
                file.sync_all()?;
                std::fs::rename(part, &path)?;
                // The file's name, and its date folder's, live in the folders above.
                // shortcut: Unix only, Windows cannot sync a folder; a folder made
                // higher up for the very first write is not synced either.
                #[cfg(unix)]
                for above in [Some(folder), folder.parent()].into_iter().flatten() {
                    std::fs::File::open(above)?.sync_all()?;
                }
                Ok(())
            }
            Place::Bucket(bucket, prefix) => bucket.put(&format!("{prefix}{name}"), bytes).await,
        }
    }

    async fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        match self {
            Place::Dir(dir) => match std::fs::read(dir.join(name)) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
            Place::Bucket(bucket, prefix) => bucket.get(&format!("{prefix}{name}")).await,
        }
    }

    async fn delete(&self, name: &str) -> Result<()> {
        match self {
            Place::Dir(dir) => match std::fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            Place::Bucket(bucket, prefix) => bucket.delete(&format!("{prefix}{name}")).await,
        }
    }

    /// Everything under `top` ("runs" or "days"), as `<top>/<date>/<file>`.
    async fn names(&self, top: &str) -> Result<Vec<String>> {
        match self {
            Place::Dir(dir) => {
                // Not there yet is empty; anything else that stops the reading is an
                // error, so that a fold never reports success over records it could not see.
                let read = |path: PathBuf| match std::fs::read_dir(&path) {
                    Ok(entries) => entries
                        .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
                        .collect::<Result<Vec<String>>>()
                        .with_context(|| format!("cannot read {}", path.display())),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                    Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
                };
                let mut found = Vec::new();
                for date in read(dir.join(top))? {
                    for file in read(dir.join(top).join(&date))? {
                        found.push(format!("{top}/{date}/{file}"));
                    }
                }
                Ok(found)
            }
            Place::Bucket(bucket, prefix) => Ok(bucket
                .list(&format!("{prefix}{top}/"))
                .await?
                .iter()
                .filter_map(|key| key.strip_prefix(prefix.as_str()).map(str::to_owned))
                .collect()),
        }
    }
}

/// A moment as `2026-12-29T20:31:07Z`.
pub fn utc(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86400, secs % 86400);
    // Days since 1970 to a date: the usual arithmetic on 400-year cycles from 1 March.
    let z = days as i64 + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Where this process is running, as far as it can tell.
fn platform() -> &'static str {
    match () {
        _ if std::env::var_os("AWS_LAMBDA_FUNCTION_NAME").is_some() => "lambda",
        _ if std::env::var_os("ECS_CONTAINER_METADATA_URI_V4").is_some() => "ecs",
        _ => "other",
    }
}

/// One run, as it is recorded.
pub fn record(
    job: &str,
    status: &str,
    message: Option<&str>,
    started: SystemTime,
    peak_memory_mb: Option<u64>,
) -> Result<(String, Value)> {
    let ended = SystemTime::now();
    let mut random = [0u8; 4];
    getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("no random bytes: {e}"))?;
    let random: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let at = utc(started);
    let (reads, writes) = crate::lineage::seen();
    // Only what a key may hold: see `Bucket`. A job's name is `domain/job`.
    let file: String = format!(
        "{}__{}-{random}",
        job.replace('/', "."),
        at[11..19].replace(':', "")
    )
    .chars()
    .map(|c| {
        if c.is_ascii_alphanumeric() || "._-".contains(c) {
            c
        } else {
            '-'
        }
    })
    .collect();
    Ok((
        format!("runs/{}/{file}.json", &at[..10]),
        json!({
            "job": job,
            "run": format!("{job}@{at}-{random}"),
            "status": status,
            "message": message.map(|m| m.chars().take(500).collect::<String>()),
            "started": at,
            "ended": utc(ended),
            "seconds": ended.duration_since(started).map_or(0.0, |d| (d.as_secs_f64() * 10.0).round() / 10.0),
            "peak_memory_mb": peak_memory_mb,
            "reads": reads,
            "writes": writes,
            "platform": platform(),
            "version": env!("CARGO_PKG_VERSION"),
        }),
    ))
}

/// How long a run's end may wait for its record to be written.
pub const WRITE_LIMIT: Duration = Duration::from_secs(5);

/// Write one run's record, from wherever the run ends: the end of the job, or the
/// thread that enforces its time limit while the job itself is stuck. So it takes its
/// own thread and a small runtime of its own, and the caller waits no longer than
/// `WRITE_LIMIT` for it, whatever the disk or the network is doing: a run's end is
/// never held up for long by its record.
pub fn write(cfg: &History, name: String, record: &Value) -> Result<()> {
    let (cfg, bytes) = (cfg.clone(), serde_json::to_vec(record)?);
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let written = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|runtime| {
                runtime.block_on(async { Place::open(&cfg).await?.put(&name, bytes).await })
            });
        // Nobody may be waiting any more.
        let _ = done.send(written);
    });
    wait.recv_timeout(WRITE_LIMIT)
        .map_err(|_| anyhow::anyhow!("it took longer than {} seconds", WRITE_LIMIT.as_secs()))?
}

/// The columns of the history, in order. Text unless said otherwise.
const COLUMNS: [(&str, &str); 12] = [
    ("job", "VARCHAR"),
    ("run", "VARCHAR"),
    ("status", "VARCHAR"),
    ("message", "VARCHAR"),
    ("started", "TIMESTAMP"),
    ("ended", "TIMESTAMP"),
    ("seconds", "DOUBLE"),
    ("peak_memory_mb", "BIGINT"),
    ("platform", "VARCHAR"),
    ("version", "VARCHAR"),
    // Added in 0.15: NULL for a run recorded before.
    ("reads", "VARCHAR[]"),
    ("writes", "VARCHAR[]"),
];

/// A date's folder name, and nothing else.
fn is_date(text: &str) -> bool {
    text.len() == 10 && text.chars().all(|c| c.is_ascii_digit() || c == '-')
}

/// What there is for each date: its files under `top`, by `<date>` then `<file>`, and
/// how many more have a name ucnb never gives a file. Those are not touched: a name
/// with other characters (`#`, say) may not reach the same object when asked for.
async fn by_date(
    place: &Place,
    top: &str,
    ending: &str,
) -> Result<(BTreeMap<String, Vec<String>>, usize)> {
    let (mut dates, mut odd): (BTreeMap<String, Vec<String>>, usize) = Default::default();
    for name in place.names(top).await? {
        let mut parts = name.split('/').skip(1);
        if let (Some(date), Some(file), None) = (parts.next(), parts.next(), parts.next())
            && is_date(date)
            && file.ends_with(ending)
        {
            match file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                true => dates.entry(date.to_owned()).or_default().push(name),
                false => odd += 1,
            }
        }
    }
    Ok((dates, odd))
}

/// Gather the waiting records into each date's Parquet file. Returns how many records
/// and how many dates.
///
/// Nothing is ever written over. A date's new file is made from its waiting records
/// and whatever files it already has, under a name of its own, and only then are those
/// records and files removed. So two folds at once, or one that fails half way, can
/// leave a run in two files for a while (the next fold makes them one again, and a
/// reader takes one row per `run`) but can never lose one.
pub async fn fold(place: &Place, memory_limit: Option<&str>) -> Result<Folded> {
    let (mut waiting, odd) = by_date(place, "runs", ".json").await?;
    let (mut days, _) = by_date(place, "days", ".parquet").await?;
    // A date left with more than one file (two folds at once) is made one again, new
    // records or not.
    for (date, files) in &days {
        if files.len() > 1 {
            waiting.entry(date.clone()).or_default();
        }
    }
    let mut folded = Folded {
        left: odd,
        ..Default::default()
    };
    if waiting.is_empty() {
        return Ok(folded);
    }
    // A folder of this fold's own, that nobody else could have made or can look into.
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("no random bytes: {e}"))?;
    let random: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let scratch = std::env::temp_dir().join(format!("ucnb-fold-{random}"));
    let mut make = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.create(&scratch)
        .with_context(|| format!("cannot make {}", scratch.display()))?;
    let mut outcome = Ok(());
    for (date, records) in &waiting {
        let files = days.remove(date).unwrap_or_default();
        match fold_date(
            place,
            date,
            records,
            &files,
            &scratch,
            &random,
            memory_limit,
        )
        .await
        {
            Ok((runs, left)) => {
                folded.runs += runs;
                folded.left += left;
                folded.days += 1;
            }
            Err(e) => {
                outcome = Err(e.context(format!("folding {date}")));
                break;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    outcome.map(|()| folded)
}

/// What a fold did.
#[derive(Default)]
pub struct Folded {
    /// Run records taken into a day's file.
    pub runs: usize,
    /// Dates whose file was made anew.
    pub days: usize,
    /// Files under `runs/` that are not a run's record, left where they are.
    pub left: usize,
}

async fn fold_date(
    place: &Place,
    date: &str,
    records: &[String],
    files: &[String],
    scratch: &std::path::Path,
    random: &str,
    memory_limit: Option<&str>,
) -> Result<(usize, usize)> {
    let mut rows = Vec::new();
    // Only what goes into the day's file is removed afterwards. A file that is not a
    // run's record is left where it is, to be looked at, and counted.
    let (mut taken, mut left) = (Vec::new(), 0);
    for name in records {
        // Gone since it was listed: another fold took it.
        let Some(bytes) = place.get(name).await? else {
            continue;
        };
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(row) if row["run"].is_string() => {
                rows.push(row);
                taken.push(name);
            }
            _ => left += 1,
        }
    }
    // A database of its own, in memory, that sees nothing but this fold's folder.
    crate::engine::halted()?;
    let db = duckdb::Connection::open_in_memory()?;
    crate::engine::watch(&db);
    // Anything it must spill goes to the fold's own folder: the working folder may
    // not be writable (Lambda's is not).
    db.execute_batch(&format!(
        "SET temp_directory = {}",
        crate::sql::quote_lit(&scratch.join("spill").to_string_lossy())
    ))?;
    if let Some(limit) = memory_limit {
        db.execute_batch(&format!(
            "SET memory_limit = {}",
            crate::sql::quote_lit(limit)
        ))?;
    }
    let columns: Vec<String> = COLUMNS.iter().map(|(n, t)| format!("{n} {t}")).collect();
    db.execute_batch(&format!("CREATE TABLE runs ({})", columns.join(", ")))?;
    for (n, name) in files.iter().enumerate() {
        // Gone since it was listed: another fold has it in a file of its own.
        let Some(bytes) = place.get(name).await? else {
            continue;
        };
        let old = scratch.join(format!("old-{n}.parquet"));
        std::fs::write(&old, bytes)?;
        // By name: a file written before a column was added still folds.
        db.execute_batch(&format!(
            "INSERT INTO runs BY NAME SELECT * FROM read_parquet({})",
            crate::sql::quote_lit(&old.to_string_lossy())
        ))?;
    }
    // Every value arrives as text; a list arrives as JSON text.
    let marks: Vec<&str> = COLUMNS
        .iter()
        .map(|(_, kind)| match kind.ends_with("[]") {
            true => "from_json(?::JSON, '[\"VARCHAR\"]')",
            false => "?",
        })
        .collect();
    let mut insert = db.prepare(&format!("INSERT INTO runs VALUES ({})", marks.join(", ")))?;
    for row in &rows {
        let cells: Vec<Option<String>> = COLUMNS
            .iter()
            .map(|(name, _)| match &row[*name] {
                Value::Null => None,
                Value::String(text) => Some(text.clone()),
                other => Some(other.to_string()),
            })
            .collect();
        insert.execute(duckdb::params_from_iter(cells))?;
    }
    let new = scratch.join("new.parquet");
    db.execute_batch(&format!(
        "COPY (SELECT DISTINCT ON (run) * FROM runs ORDER BY run, ended) TO {} (FORMAT PARQUET)",
        crate::sql::quote_lit(&new.to_string_lossy())
    ))?;
    // The new file first, under a name no other fold will use; what it was made from
    // after. A failure between leaves a run in two places, never in none.
    let stamp: String = utc(SystemTime::now())
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    // A fold past its time limit publishes nothing more and removes nothing more.
    crate::engine::halted()?;
    place
        .put(
            &format!("days/{date}/{stamp}-{random}.parquet"),
            std::fs::read(&new)?,
        )
        .await?;
    for name in files.iter().chain(taken) {
        crate::engine::halted()?;
        place.delete(name).await?;
    }
    Ok((rows.len(), left))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_are_written_as_utc() {
        let at = |secs| utc(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_399), "2000-02-28T23:59:59Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_798_576_267), "2026-12-29T20:31:07Z");
        assert_eq!(at(4_107_542_399), "2100-02-28T23:59:59Z");
        assert_eq!(at(4_107_542_400), "2100-03-01T00:00:00Z");
    }

    #[test]
    fn a_record_is_named_for_its_date_and_job() {
        let started = UNIX_EPOCH + Duration::from_secs(1_798_576_267);
        let (name, row) = record(
            "trading/daily prices",
            "timeout",
            Some("stopped"),
            started,
            Some(512),
        )
        .unwrap();
        assert!(
            name.starts_with("runs/2026-12-29/trading.daily-prices__203107-")
                && name.ends_with(".json"),
            "{name}"
        );
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
        );
        assert_eq!(
            (&row["status"], &row["started"], &row["peak_memory_mb"]),
            (
                &json!("timeout"),
                &json!("2026-12-29T20:31:07Z"),
                &json!(512)
            )
        );
    }
}
