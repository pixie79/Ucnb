//! Run history: what every job run did, kept where any engine can query it.
//!
//! A run that ends writes one small record (who, when, how it ended and why) under
//! `runs/<date>/`. `ucnb jobs fold`, run hourly, gathers each date's records into one
//! Parquet file, `days/<date>.parquet`, and removes them: a table of every run, however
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
        // What a key may hold: see `Bucket`.
        if !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
        {
            bail!("[history] url: the folder may hold only letters, digits, . _ - and /");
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
                std::fs::create_dir_all(path.parent().context("no folder")?)?;
                // Whole or not at all: a reader never sees half a file.
                let part = path.with_extension("part");
                std::fs::write(&part, bytes)?;
                Ok(std::fs::rename(part, path)?)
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

    /// The run records waiting to be folded, as `runs/<date>/<file>`.
    async fn records(&self) -> Result<Vec<String>> {
        match self {
            Place::Dir(dir) => {
                let mut found = Vec::new();
                let Ok(dates) = std::fs::read_dir(dir.join("runs")) else {
                    return Ok(found);
                };
                for date in dates.flatten() {
                    for file in std::fs::read_dir(date.path())?.flatten() {
                        found.push(format!(
                            "runs/{}/{}",
                            date.file_name().to_string_lossy(),
                            file.file_name().to_string_lossy()
                        ));
                    }
                }
                Ok(found)
            }
            Place::Bucket(bucket, prefix) => Ok(bucket
                .list(&format!("{prefix}runs/"))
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
            "platform": platform(),
            "version": env!("CARGO_PKG_VERSION"),
        }),
    ))
}

/// Write one run's record, from wherever the run ends: the end of the job, or the
/// thread that enforces its time limit while the job itself is stuck. So it takes its
/// own thread and a small runtime of its own, and gives up after a short while: a run's
/// end is never held up for long by its record.
pub fn write(cfg: &History, name: String, record: &Value) -> Result<()> {
    let (cfg, bytes) = (cfg.clone(), serde_json::to_vec(record)?);
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let put = async { Place::open(&cfg).await?.put(&name, bytes).await };
                tokio::time::timeout(Duration::from_secs(15), put)
                    .await
                    .context("it took too long")?
            })
    })
    .join()
    .map_err(|_| anyhow::anyhow!("the writer failed"))?
}

/// The columns of the history, in order. Text unless said otherwise.
const COLUMNS: [(&str, &str); 10] = [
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
];

/// Gather the waiting records into each date's Parquet file. Returns how many records
/// and how many dates. Safe to run again after a failure: a record already in the file
/// is not added twice, and one written while this runs is taken next time.
pub async fn fold(place: &Place) -> Result<(usize, usize)> {
    let mut dates: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in place.records().await? {
        let mut parts = name.split('/');
        if let (Some("runs"), Some(date), Some(file)) = (parts.next(), parts.next(), parts.next())
            && file.ends_with(".json")
            && date.len() == 10
            && date.chars().all(|c| c.is_ascii_digit() || c == '-')
        {
            dates.entry(date.to_owned()).or_default().push(name);
        }
    }
    let scratch = std::env::temp_dir().join(format!("ucnb-fold-{}", std::process::id()));
    std::fs::create_dir_all(&scratch)?;
    let folded = fold_dates(place, &dates, &scratch).await;
    let _ = std::fs::remove_dir_all(&scratch);
    Ok((folded?, dates.len()))
}

async fn fold_dates(
    place: &Place,
    dates: &BTreeMap<String, Vec<String>>,
    scratch: &std::path::Path,
) -> Result<usize> {
    let mut count = 0;
    for (date, names) in dates {
        let day = format!("days/{date}.parquet");
        let (old, new) = (scratch.join("old.parquet"), scratch.join("new.parquet"));
        let mut rows = Vec::new();
        for name in names {
            // Gone since it was listed (another fold took it), or not a record: skipped.
            if let Some(bytes) = place.get(name).await?
                && let Ok(row) = serde_json::from_slice::<Value>(&bytes)
                && row["run"].is_string()
            {
                rows.push(row);
            }
        }
        let had = match place.get(&day).await? {
            Some(bytes) => {
                std::fs::write(&old, bytes)?;
                true
            }
            None => false,
        };
        // A database of its own, in memory, that sees nothing but these two files.
        let db = duckdb::Connection::open_in_memory()?;
        let columns: Vec<String> = COLUMNS.iter().map(|(n, t)| format!("{n} {t}")).collect();
        db.execute_batch(&format!("CREATE TABLE runs ({})", columns.join(", ")))?;
        if had {
            // By name: a file written before a column was added still folds.
            db.execute_batch(&format!(
                "INSERT INTO runs BY NAME SELECT * FROM read_parquet({})",
                crate::sql::quote_lit(&old.to_string_lossy())
            ))?;
        }
        let marks = vec!["?"; COLUMNS.len()].join(", ");
        let mut insert = db.prepare(&format!("INSERT INTO runs VALUES ({marks})"))?;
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
        db.execute_batch(&format!(
            "COPY (SELECT DISTINCT ON (run) * FROM runs ORDER BY run, ended) TO {} (FORMAT PARQUET)",
            crate::sql::quote_lit(&new.to_string_lossy())
        ))?;
        // The day's file first, the records after: a failure between leaves them to be
        // folded again, never lost.
        place.put(&day, std::fs::read(&new)?).await?;
        for name in names {
            place.delete(name).await?;
        }
        count += rows.len();
    }
    Ok(count)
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
