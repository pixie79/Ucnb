//! Job files: one YAML file per scheduled job, at `jobs/<domain>/<job>.yaml`, so
//! that each domain's folder can have its own approvers. This module reads and
//! checks them; nothing here talks to a scheduler or a cloud (see `schedule`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// Where a job runs. The same image serves both.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    /// Short jobs that should start fast.
    Lambda,
    /// Jobs of any length.
    Fargate,
}

/// How loudly a failure is reported; alert rules are made per level.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Importance {
    Critical,
    High,
    #[default]
    Normal,
    Low,
}

/// One job, as written in its file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    #[serde(default)]
    pub description: Option<String>,
    /// A notebook to run, as a path from the repository's top folder.
    #[serde(default)]
    pub run: Option<PathBuf>,
    /// Or a file of SQL.
    #[serde(default)]
    pub sql: Option<PathBuf>,
    /// Where results go: a folder for a notebook, a file for SQL.
    #[serde(default)]
    pub out: Option<String>,
    /// When, as five cron fields: minute, hour, day of month, month, day of week.
    pub schedule: String,
    /// The time zone the schedule is read in.
    #[serde(default = "utc")]
    pub timezone: String,
    pub platform: Platform,
    /// Seconds the job may take.
    pub timeout: u64,
    /// Memory the job's container gets, in MB.
    pub memory_mb: u32,
    #[serde(default)]
    pub importance: Importance,
    /// Jobs (`domain/name`) that must have succeeded for the same run date first.
    #[serde(default)]
    pub needs: Vec<String>,
    /// Read in SQL as `getvariable('name')`.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// Allow statements that change data.
    #[serde(default)]
    pub write: bool,
    /// Also run the notebook's Python cells.
    #[serde(default)]
    pub python: bool,
    /// Limit the run to these workspaces from the config.
    #[serde(default)]
    pub workspace: Vec<String>,
}

/// The names in the time zone database (2026f): UTC and every area/place.
/// Made by scripts/timezones.py; a new zone is rare, and until this list has it, it is refused.
const ZONES: &str = include_str!("timezones.txt");

fn utc() -> String {
    "UTC".to_owned()
}

/// Lambda's own ceilings; a job that needs more belongs on Fargate.
const LAMBDA_MAX_SECONDS: u64 = 900;
const LAMBDA_MEMORY_MB: std::ops::RangeInclusive<u32> = 128..=10_240;

/// Fargate sells memory in set sizes, not by the megabyte: 512 MB, every whole GB up to
/// 30, every 4 GB from 32 to 60, every 8 GB from 64 to 120, and 244 GB.
fn fargate_memory(mb: u32) -> bool {
    let gb = mb / 1024;
    mb == 512
        || mb.is_multiple_of(1024)
            && ((1..=30).contains(&gb)
                || (32..=60).contains(&gb) && gb.is_multiple_of(4)
                || (64..=120).contains(&gb) && gb.is_multiple_of(8)
                || gb == 244)
}

fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// What is wrong with a five-field cron schedule, if anything.
pub fn cron_problem(schedule: &str) -> Option<String> {
    const FIELDS: [(&str, u32, u32); 5] = [
        ("minute", 0, 59),
        ("hour", 0, 23),
        ("day of month", 1, 31),
        ("month", 1, 12),
        ("day of week", 0, 7),
    ];
    let parts: Vec<&str> = schedule.split_whitespace().collect();
    if parts.len() != FIELDS.len() {
        return Some(format!(
            "schedule {schedule:?} must have five fields (minute hour day-of-month month day-of-week), e.g. \"15 6 * * *\""
        ));
    }
    for (part, (name, low, high)) in parts.iter().zip(FIELDS) {
        let in_range = |n: &str| n.parse::<u32>().is_ok_and(|n| (low..=high).contains(&n));
        let ok = part.split(',').all(|item| {
            let (range, step) = match item.split_once('/') {
                Some((range, step)) => (range, Some(step)),
                None => (item, None),
            };
            let range_ok = range == "*"
                || match range.split_once('-') {
                    Some((from, to)) => {
                        in_range(from)
                            && in_range(to)
                            && from.parse::<u32>().ok() <= to.parse::<u32>().ok()
                    }
                    None => in_range(range),
                };
            range_ok && step.is_none_or(|s| s.parse::<u32>().is_ok_and(|s| s > 0))
        });
        if !ok {
            return Some(format!(
                "schedule {schedule:?}: {name} {part:?} must be *, a number from {low} to {high}, a range, a list, or one of those with /step"
            ));
        }
    }
    None
}

impl Job {
    /// Everything wrong with this job on its own. `root` is the repository's top folder.
    fn problems(&self, root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        match (&self.run, &self.sql) {
            (Some(_), Some(_)) | (None, None) => {
                out.push("give either run (a notebook) or sql (a file of SQL), not both".into())
            }
            (Some(file), None) | (None, Some(file)) => {
                let wanted = if self.run.is_some() { "ipynb" } else { "sql" };
                if file.is_absolute() || file.components().any(|c| c.as_os_str() == "..") {
                    out.push(format!(
                        "{} must be a path inside the repository, from its top folder",
                        file.display()
                    ));
                } else if file.extension().and_then(|e| e.to_str()) != Some(wanted) {
                    out.push(format!("{} must end in .{wanted}", file.display()));
                } else if !root.join(file).is_file() {
                    out.push(format!("{} does not exist", file.display()));
                } else {
                    // A link may lead anywhere: what counts is where the file really is.
                    let inside = root
                        .canonicalize()
                        .and_then(|root| Ok(root.join(file).canonicalize()?.starts_with(root)))
                        .unwrap_or(false);
                    if !inside {
                        out.push(format!(
                            "{} leads outside the repository (a link): keep the file itself inside",
                            file.display()
                        ));
                    }
                }
            }
        }
        if self.python && self.run.is_none() {
            out.push("python applies to a notebook (run), not to a file of SQL".into());
        }
        out.extend(cron_problem(&self.schedule));
        if !ZONES.lines().any(|zone| zone == self.timezone) {
            out.push(format!(
                "timezone {:?} is not a time zone: use UTC or an area and place from the time zone database, such as Europe/London",
                self.timezone
            ));
        }
        if self.timeout == 0 {
            out.push("timeout must be at least 1 second".into());
        }
        match self.platform {
            Platform::Lambda => {
                if self.timeout > LAMBDA_MAX_SECONDS {
                    out.push(format!(
                        "timeout {} is more than Lambda allows ({LAMBDA_MAX_SECONDS} seconds): use platform: fargate",
                        self.timeout
                    ));
                }
                if !LAMBDA_MEMORY_MB.contains(&self.memory_mb) {
                    out.push(format!(
                        "memory_mb {} is outside what Lambda allows ({} to {})",
                        self.memory_mb,
                        LAMBDA_MEMORY_MB.start(),
                        LAMBDA_MEMORY_MB.end()
                    ));
                }
            }
            Platform::Fargate => {
                if !fargate_memory(self.memory_mb) {
                    out.push(format!(
                        "memory_mb {} is not a size Fargate offers: 512, or whole GB (1024 each) up to 30, every 4 GB from 32 to 60, every 8 GB from 64 to 120, or 244",
                        self.memory_mb
                    ));
                }
            }
        }
        for name in self.params.keys() {
            let ok = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !ok {
                out.push(format!("param name {name:?} must be letters, digits and _"));
            }
        }
        out
    }
}

/// Every job under `root/jobs`, by name (`domain/job`), and everything wrong with them:
/// each problem starts with the file it is in. No problems means the set can be deployed.
pub fn load(root: &Path) -> Result<(BTreeMap<String, Job>, Vec<String>)> {
    let dir = root.join("jobs");
    if !dir.is_dir() {
        bail!("no jobs folder in {}", root.display());
    }
    let mut jobs = BTreeMap::new();
    let mut problems = Vec::new();
    // Jobs with something wrong in their own file: what they run is not opened.
    let mut invalid = BTreeSet::new();
    let entries = |dir: &Path| -> Result<Vec<PathBuf>> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("cannot read {}", dir.display()))?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?;
        found.sort();
        Ok(found)
    };
    let stem = |p: &Path| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned()
    };
    for domain in entries(&dir)? {
        let shown = domain
            .strip_prefix(root)
            .unwrap_or(&domain)
            .display()
            .to_string();
        if !domain.is_dir() {
            // A README beside the domain folders is fine; a job file there has no domain.
            if matches!(
                domain.extension().and_then(|e| e.to_str()),
                Some("yaml" | "yml")
            ) {
                problems.push(format!(
                    "{shown}: job files go in a domain folder, jobs/<domain>/<job>.yaml"
                ));
            }
            continue;
        }
        // The whole folder name, not its stem: "trading.v2" must not pass as "trading".
        let domain_name = domain
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        if !plain_name(&domain_name) {
            problems.push(format!(
                "{shown}: a domain folder's name must be lower-case letters, digits, - and _"
            ));
            continue;
        }
        // A folder that cannot be read is one more problem, not the end of the check.
        let files = match entries(&domain) {
            Ok(files) => files,
            Err(e) => {
                problems.push(format!("{shown}: {e:#}"));
                continue;
            }
        };
        for file in files {
            let shown = file
                .strip_prefix(root)
                .unwrap_or(&file)
                .display()
                .to_string();
            if file.is_dir() {
                // Job files inside it would be skipped without a word.
                problems.push(format!(
                    "{shown}: a domain folder holds job files only, not folders: jobs/<domain>/<job>.yaml"
                ));
                continue;
            }
            match file.extension().and_then(|e| e.to_str()) {
                Some("yaml") => {}
                Some("yml") => {
                    problems.push(format!("{shown}: name job files .yaml"));
                    continue;
                }
                _ => continue,
            }
            if !plain_name(&stem(&file)) {
                problems.push(format!(
                    "{shown}: a job's name must be lower-case letters, digits, - and _"
                ));
                continue;
            }
            let name = format!("{domain_name}/{}", stem(&file));
            let parsed = std::fs::read_to_string(&file)
                .map_err(anyhow::Error::from)
                .and_then(|text| Ok(serde_norway::from_str::<Job>(&text)?));
            match parsed {
                Ok(job) => {
                    let wrong = job.problems(root);
                    if !wrong.is_empty() {
                        invalid.insert(name.clone());
                    }
                    problems.extend(wrong.into_iter().map(|p| format!("{shown}: {p}")));
                    jobs.insert(name, (shown, job));
                }
                Err(e) => problems.push(format!("{shown}: {e}")),
            }
        }
    }
    // Between jobs: what each needs must exist, and nothing may wait on itself.
    for (name, (shown, job)) in &jobs {
        for needed in &job.needs {
            if needed == name {
                problems.push(format!("{shown}: a job cannot need itself"));
            } else if !jobs.contains_key(needed) {
                problems.push(format!(
                    "{shown}: needs {needed:?}, which is not a job (names are domain/job)"
                ));
            }
        }
    }
    let needs: BTreeMap<&str, Vec<&str>> = jobs
        .iter()
        .map(|(name, (_, job))| {
            (
                name.as_str(),
                job.needs.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    // Every job in a circle is told so, against its own file, so one run shows them all.
    for (name, (shown, _)) in &jobs {
        if let Some(circle) = circle_from(name, &needs) {
            problems.push(format!(
                "{shown}: waits on itself in a circle: {}",
                circle.join(" needs ")
            ));
        }
    }
    // What a job reads that another writes, it must wait for: the order then holds
    // whenever each is scheduled. Read from the SQL itself, so nobody has to remember.
    let mut lineage: BTreeMap<&str, _> = BTreeMap::new();
    for (name, (shown, job)) in &jobs {
        // A file already refused (outside the repository, not a file) is not read.
        if invalid.contains(name) {
            lineage.insert(name.as_str(), Default::default());
            continue;
        }
        match tables(root, job) {
            Ok(tables) => lineage.insert(name.as_str(), tables),
            Err(e) => {
                problems.push(format!("{shown}: {e:#}"));
                lineage.insert(name.as_str(), Default::default())
            }
        };
    }
    let lower = |table: &String| table.to_lowercase();
    for (name, (shown, _)) in &jobs {
        let (reads, _) = &lineage[name.as_str()];
        for (other, (_, written)) in &lineage {
            // Not itself, and not one it waits for already.
            if *other == name || reaches(name, other, &needs) {
                continue;
            }
            let written: BTreeSet<String> = written.iter().map(lower).collect();
            for table in reads.iter().filter(|t| written.contains(&lower(t))) {
                problems.push(match reaches(other, name, &needs) {
                    // Adding it would make a circle: the order itself is wrong.
                    true => format!(
                        "{shown}: reads {table}, which {other} writes, but {other} waits for this job: one of the two must change"
                    ),
                    false => format!(
                        "{shown}: reads {table}, which {other} writes: add {other} to needs"
                    ),
                });
            }
        }
    }
    Ok((
        jobs.into_iter()
            .map(|(name, (_, job))| (name, job))
            .collect(),
        problems,
    ))
}

/// The tables a job's SQL reads and writes, from its file and without running it. A
/// notebook's Python cells are not read. A file that is not there is reported
/// elsewhere; one that is there and cannot be read as what it should be is an error.
fn tables(root: &Path, job: &Job) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let text = |file: &PathBuf| match std::fs::read(root.join(file)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("{} cannot be read", file.display())),
    };
    let sql = match (&job.sql, &job.run) {
        (Some(file), _) => text(file)?.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        (_, Some(file)) => match text(file)? {
            Some(bytes) => {
                let notebook = serde_json::from_slice(&bytes)
                    .context("not a notebook file")
                    .and_then(crate::ipynb::from_ipynb)
                    .with_context(|| format!("{} cannot be read", file.display()))?;
                let mut sql = Vec::new();
                for (n, cell) in notebook.cells.iter().enumerate() {
                    let cell = crate::job::cell_sql(cell)
                        .with_context(|| format!("{}, cell {}", file.display(), n + 1))?;
                    sql.extend(cell.map(|(sql, _)| sql));
                }
                // On a line of its own: a cell may end in a `--` comment.
                Some(sql.join("\n;\n"))
            }
            None => None,
        },
        _ => None,
    };
    Ok(crate::lineage::of_script(&sql.unwrap_or_default()))
}

/// Whether `from` needs `to`, directly or through other jobs.
fn reaches(from: &str, to: &str, needs: &BTreeMap<&str, Vec<&str>>) -> bool {
    let (mut seen, mut next) = (BTreeSet::new(), vec![from]);
    while let Some(at) = next.pop() {
        for needed in needs.get(at).into_iter().flatten() {
            if *needed == to {
                return true;
            }
            if seen.insert(*needed) {
                next.push(needed);
            }
        }
    }
    false
}

/// The jobs and what each waits for, as a Mermaid flowchart: an arrow runs from a job
/// to the one that waits for it.
pub fn graph(jobs: &BTreeMap<String, Job>) -> String {
    let id = |name: &str| jobs.keys().position(|k| k == name).unwrap_or(0);
    let mut out = String::from("graph LR\n");
    for (name, job) in jobs {
        out.push_str(&format!("  j{}[\"{name}\"]\n", id(name)));
        for needed in job.needs.iter().filter(|n| jobs.contains_key(*n)) {
            out.push_str(&format!("  j{} --> j{}\n", id(needed), id(name)));
        }
    }
    out
}

/// The chain of needs that leads from `start` back to `start`, if there is one.
fn circle_from<'a>(
    start: &'a str,
    needs: &BTreeMap<&'a str, Vec<&'a str>>,
) -> Option<Vec<&'a str>> {
    fn visit<'a>(
        at: &'a str,
        start: &'a str,
        needs: &BTreeMap<&'a str, Vec<&'a str>>,
        seen: &mut BTreeSet<&'a str>,
        path: &mut Vec<&'a str>,
    ) -> bool {
        path.push(at);
        for next in needs.get(at).into_iter().flatten() {
            // A job that names itself is reported on its own, more plainly.
            if *next == at {
                continue;
            }
            if *next == start {
                path.push(start);
                return true;
            }
            if seen.insert(next) && visit(next, start, needs, seen, path) {
                return true;
            }
        }
        path.pop();
        false
    }
    let mut path = Vec::new();
    visit(start, start, needs, &mut BTreeSet::new(), &mut path).then_some(path)
}

/// Whether one cron field takes a value. `low` is the field's first value and `high`
/// the last one an open range (`*`, `3/2`) reaches. The schedule has passed
/// `cron_problem`.
fn takes(field: &str, value: u32, low: u32, high: u32) -> bool {
    field.split(',').any(|item| {
        let (range, step) = item.split_once('/').unwrap_or((item, "1"));
        let step = step.parse::<u32>().unwrap_or(1).max(1);
        let number = |n: &str| n.parse::<u32>().unwrap_or(low);
        let (from, to) = match range.split_once('-') {
            Some((from, to)) => (number(from), number(to)),
            None if range == "*" => (low, high),
            None if item.contains('/') => (number(range), high),
            None => (number(range), number(range)),
        };
        (from..=to).contains(&value) && (value - from).is_multiple_of(step)
    })
}

/// The minutes into a UTC date at which a schedule fires, read in its time zone.
fn fires(db: &duckdb::Connection, job: &Job, date: &str) -> Result<Vec<i64>> {
    let field: Vec<&str> = job.schedule.split_whitespace().collect();
    // Only a schedule that can be deployed fires at all.
    if let Err(problem) = crate::schedule::aws_cron(&job.schedule) {
        bail!(problem);
    }
    // DuckDB knows the time zones: each minute of the day, as that zone's clock reads.
    let mut minutes = db.prepare(&format!(
        "SELECT i, minute(l), hour(l), day(l), month(l), isodow(l) FROM (
           SELECT i, ((TIMESTAMP {} + to_minutes(i)) AT TIME ZONE 'UTC') AT TIME ZONE {} AS l
           FROM range(1440) AS minutes(i)) ORDER BY i",
        crate::sql::quote_lit(&format!("{date} 00:00:00")),
        crate::sql::quote_lit(&job.timezone)
    ))?;
    let mut out = Vec::new();
    // When clocks go back an hour comes twice: the scheduler fires at the first only.
    // shortcut: a repeat that straddles UTC midnight is not seen, no zone ucnb's users have named does that
    let mut seen = BTreeSet::new();
    let rows = minutes.query_map([], |r| {
        let part = |n| r.get::<_, i64>(n).map(|v| v as u32);
        Ok((
            r.get::<_, i64>(0)?,
            [part(1)?, part(2)?, part(3)?, part(4)?, part(5)?],
        ))
    })?;
    for row in rows {
        let (at, [minute, hour, day, month, weekday]) = row?;
        // Sunday is 0, and 7 where the schedule writes it so.
        let weekday_fits =
            takes(field[4], weekday % 7, 0, 6) || (weekday == 7 && takes(field[4], 7, 0, 6));
        if takes(field[0], minute, 0, 59)
            && takes(field[1], hour, 0, 23)
            && takes(field[2], day, 1, 31)
            && takes(field[3], month, 1, 12)
            && weekday_fits
            && seen.insert((day, hour, minute))
        {
            out.push(at);
        }
    }
    Ok(out)
}

/// A UTC date's runs; and, when `root` holds job files, what their schedules add (see
/// `expected`) and what is wrong with the files.
pub async fn day(
    place: &crate::history::Place,
    root: Option<&Path>,
    date: &str,
    memory_limit: Option<&str>,
) -> Result<(Vec<serde_json::Value>, Vec<serde_json::Value>, Vec<String>)> {
    let runs = crate::history::on(place, date, memory_limit).await?;
    // The job files are optional: without them, only what ran is known.
    let Some(root) = root.filter(|root| root.join("jobs").is_dir()) else {
        return Ok((runs, Vec::new(), Vec::new()));
    };
    let (jobs, problems) = load(root)?;
    // A run due just before midnight starts on the next date.
    let after = crate::history::on(place, &day_after(date)?, memory_limit).await?;
    let extra = expected(&runs, &after, &jobs, date, std::time::SystemTime::now())?;
    Ok((runs, extra, problems))
}

/// The date after a date.
pub fn day_after(date: &str) -> Result<String> {
    let db = duckdb::Connection::open_in_memory()?;
    let sql = format!("SELECT (DATE {} + 1)::VARCHAR", crate::sql::quote_lit(date));
    Ok(db.query_row(&sql, [], |r| r.get(0))?)
}

/// What the schedules say about a UTC date beyond the runs there are records of: a
/// row for each job with runs that left no record (`missed`), runs whose record may
/// yet come (`awaited`), runs still to start (`scheduled`), or nothing due (`not due`).
/// `after` is the next date's runs: one that fired just before midnight starts there.
pub fn expected(
    runs: &[serde_json::Value],
    after: &[serde_json::Value],
    jobs: &BTreeMap<String, Job>,
    date: &str,
    now: std::time::SystemTime,
) -> Result<Vec<serde_json::Value>> {
    let db = duckdb::Connection::open_in_memory()?;
    let clock = |at: i64| format!("{:02}:{:02}", at / 60, at % 60);
    // Minutes from the start of that date to now: below zero for a date to come.
    let midnight: i64 = db.query_row(
        &format!(
            "SELECT epoch(TIMESTAMP {})::BIGINT",
            crate::sql::quote_lit(date)
        ),
        [],
        |r| r.get(0),
    )?;
    let seconds = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let passed = (seconds as i64 - midnight).div_euclid(60);
    let next_date = day_after(date)?;
    let started = |runs: &[serde_json::Value], name: &str, add: i64| -> Vec<i64> {
        runs.iter()
            .filter(|run| run["job"] == name)
            .filter_map(|run| {
                let at = run["started"].as_str()?;
                let part = |from: usize| at.get(from..from + 2)?.parse::<i64>().ok();
                Some(part(11)? * 60 + part(14)? + add)
            })
            .collect()
    };
    let mut out = Vec::new();
    for (name, job) in jobs {
        let mut row = |status: &str, at: &[i64], message: String| {
            let started = at.first().map(|&at| format!("{date} {}:00", clock(at)));
            out.push(serde_json::json!({"job": name, "status": status, "started": started, "message": message}));
        };
        // A job file with something wrong (`load` has said what) hides nobody's runs.
        let (fires, later) = match (fires(&db, job, date), fires(&db, job, &next_date)) {
            (Ok(fires), Ok(later)) => (fires, later),
            (Err(problem), _) | (_, Err(problem)) => {
                row(
                    "unknown",
                    &[],
                    format!("its schedule cannot be read: {problem}"),
                );
                continue;
            }
        };
        let today = started(runs, name, 0);
        let mut ran = today.clone();
        ran.extend(started(after, name, 1440));
        // The last run of the day may start after midnight: up to the next day's first.
        let end = 1440 + later.first().copied().unwrap_or(1440);
        let (mut missed, mut awaited, mut coming) = (Vec::new(), Vec::new(), Vec::new());
        for (n, &at) in fires.iter().enumerate() {
            // A run belongs to the latest time the schedule fired before it started.
            let next = fires.get(n + 1).copied().unwrap_or(end);
            if ran.iter().any(|&s| at <= s && s < next) {
                continue;
            }
            // A record is written when a run ends: until the time limit has passed
            // (and five minutes for it to start), one may still come.
            match at {
                at if at > passed => coming.push(at),
                at if at + job.timeout.div_ceil(60) as i64 + 5 > passed => awaited.push(at),
                at => missed.push(at),
            }
        }
        // Each time, or how many and between when: the table cuts a long message.
        let times = |at: &[i64]| match at {
            [first, .., last] if at.len() > 6 => {
                format!("{} times, {} to {}", at.len(), clock(*first), clock(*last))
            }
            _ => at.iter().map(|&at| clock(at)).collect::<Vec<_>>().join(" "),
        };
        if !missed.is_empty() {
            row(
                "missed",
                &missed,
                format!("no record of the run due: {}", times(&missed)),
            );
        }
        if !awaited.is_empty() {
            row(
                "awaited",
                &awaited,
                "no record yet: its time limit has not passed".into(),
            );
        }
        if !coming.is_empty() {
            row("scheduled", &coming, times(&coming[1..]));
        }
        if fires.is_empty() && today.is_empty() {
            row("not due", &[], String::new());
        }
    }
    Ok(out)
}

/// A day's runs as a table for a person to read, earliest first; then what the
/// schedules add (see `expected`).
pub fn status(runs: &[serde_json::Value], extra: &[serde_json::Value]) -> String {
    let mut rows =
        vec![["job", "status", "started", "seconds", "peak MB", "message"].map(String::from)];
    let text = |run: &serde_json::Value, field: &str| match &run[field] {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    for run in runs {
        let started = text(run, "started");
        rows.push([
            text(run, "job"),
            text(run, "status"),
            // The time of day: the date is the one asked for.
            started.get(11..19).unwrap_or(&started).to_owned(),
            text(run, "seconds"),
            text(run, "peak_memory_mb"),
            // On one line: an error from DuckDB can be several.
            text(run, "message")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(80)
                .collect(),
        ]);
    }
    for row in extra {
        let started = text(row, "started");
        rows.push([
            text(row, "job"),
            text(row, "status"),
            started.get(11..19).unwrap_or(&started).to_owned(),
            String::new(),
            String::new(),
            text(row, "message").chars().take(80).collect(),
        ]);
    }
    lay_out(&rows)
}

/// The jobs as a table for a person to read.
pub fn table(jobs: &BTreeMap<String, Job>) -> String {
    let mut rows = vec![
        [
            "job",
            "platform",
            "schedule",
            "timezone",
            "timeout",
            "memory",
            "importance",
            "needs",
        ]
        .map(String::from),
    ];
    for (name, job) in jobs {
        rows.push([
            name.clone(),
            format!("{:?}", job.platform).to_lowercase(),
            job.schedule.clone(),
            job.timezone.clone(),
            format!("{}s", job.timeout),
            format!("{} MB", job.memory_mb),
            format!("{:?}", job.importance).to_lowercase(),
            job.needs.join(", "),
        ]);
    }
    lay_out(&rows)
}

/// Rows as text, each column as wide as its widest cell.
fn lay_out<const N: usize>(rows: &[[String; N]]) -> String {
    let widths: Vec<usize> = (0..rows[0].len())
        .map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0))
        .collect();
    rows.iter()
        .map(|r| {
            r.iter()
                .zip(&widths)
                .map(|(cell, w)| format!("{cell:<w$}"))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        dir
    }

    const DAILY: &str = "run: notebooks/daily.ipynb\nschedule: \"15 6 * * *\"\ntimezone: Europe/London\nplatform: fargate\ntimeout: 3600\nmemory_mb: 8192\nimportance: high\n";
    const CHECK: &str = "sql: sql/check.sql\nschedule: \"*/15 * * * 1-5\"\nplatform: lambda\ntimeout: 300\nmemory_mb: 2048\nneeds: [trading/daily]\nparams: {day: today}\n";

    #[test]
    fn a_schedule_says_what_was_missed_and_what_is_to_come() {
        let job = |text: &str| serde_norway::from_str::<Job>(text).unwrap();
        let db = duckdb::Connection::open_in_memory().unwrap();
        // 06:15 in London is 05:15 UTC in summer and 06:15 in winter.
        assert_eq!(fires(&db, &job(DAILY), "2026-07-01").unwrap(), [315]);
        assert_eq!(fires(&db, &job(DAILY), "2026-12-01").unwrap(), [375]);
        // Weekdays only: 96 times on a Wednesday, none on a Sunday.
        assert_eq!(fires(&db, &job(CHECK), "2026-07-01").unwrap().len(), 96);
        assert!(fires(&db, &job(CHECK), "2026-07-05").unwrap().is_empty());
        for (schedule, date, times) in [
            ("0 9 * * 0", "2026-07-05", 1),
            ("0 9 * * 7", "2026-07-05", 1),
            ("0 9 * * 5-7", "2026-07-05", 1),
            ("0 9 * * 1/2", "2026-07-05", 0),
            ("0 9 * * 1/2", "2026-07-03", 1),
            ("10-50/20 12 1 */2 *", "2026-07-01", 3),
            ("0 8 1 * *", "2026-07-02", 0),
        ] {
            let job = job(&DAILY.replace("15 6 * * *", schedule));
            assert_eq!(
                fires(&db, &job, date).unwrap().len(),
                times,
                "{schedule} on {date}"
            );
        }

        // At 05:30 UTC on 1 July: the daily job (an hour's limit) is awaited; the
        // quarter-hourly one (five minutes) ran at 00:00 only.
        let jobs = BTreeMap::from([
            ("a/daily".to_owned(), job(DAILY)),
            ("b/check".to_owned(), job(CHECK)),
        ]);
        let runs = [serde_json::json!({"job": "b/check", "started": "2026-07-01T00:00:04Z"})];
        let at = |day: u64, minutes: u64| {
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(day * 86_400 + minutes * 60)
        };
        let day = 20_635; // 2026-07-01
        assert_eq!(crate::history::date_of(at(day, 0)), "2026-07-01");
        let rows = expected(&runs, &[], &jobs, "2026-07-01", at(day, 330)).unwrap();
        let said: Vec<String> = rows
            .iter()
            .map(|r| {
                format!(
                    "{} {} {}",
                    r["job"].as_str().unwrap(),
                    r["status"].as_str().unwrap(),
                    r["started"].as_str().unwrap_or("-")
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                "a/daily awaited 2026-07-01 05:15:00",
                "b/check missed 2026-07-01 00:15:00",
                "b/check awaited 2026-07-01 05:30:00",
                "b/check scheduled 2026-07-01 05:45:00",
            ]
        );
        assert_eq!(
            rows[1]["message"],
            "no record of the run due: 21 times, 00:15 to 05:15"
        );
        assert_eq!(rows[3]["message"], "72 times, 06:00 to 23:45");
        // The day after, everything without a record was missed; the day before the
        // date, all of it is to come; on a Sunday the weekday job is not due.
        let later = expected(&runs, &[], &jobs, "2026-07-01", at(day + 1, 60)).unwrap();
        assert!(
            later.iter().all(|r| r["status"] == "missed") && later.len() == 2,
            "{later:?}"
        );
        let before = expected(&[], &[], &jobs, "2026-07-01", at(day - 1, 0)).unwrap();
        assert!(
            before.iter().all(|r| r["status"] == "scheduled") && before.len() == 2,
            "{before:?}"
        );
        let sunday = expected(&[], &[], &jobs, "2026-07-05", at(day, 0)).unwrap();
        assert_eq!(sunday[1]["status"], "not due", "{sunday:?}");

        // The night the clocks go back, 01:30 comes twice and the job is due once.
        let night = job(&DAILY.replace("15 6 * * *", "30 1 * * *"));
        assert_eq!(fires(&db, &night, "2026-10-25").unwrap(), [30]);
        // Due at 23:59 with an hour's limit: a minute into the next day it is still
        // awaited, and a run that started then is its run.
        let late = BTreeMap::from([(
            "a/late".to_owned(),
            job(&DAILY
                .replace("15 6", "59 23")
                .replace("Europe/London", "UTC")),
        )]);
        let status = |after: &[serde_json::Value], now| {
            let rows = expected(&[], after, &late, "2026-07-01", now).unwrap();
            rows.iter()
                .map(|r| r["status"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(status(&[], at(day + 1, 1)), ["awaited"]);
        assert_eq!(status(&[], at(day + 1, 120)), ["missed"]);
        let ran = [serde_json::json!({"job": "a/late", "started": "2026-07-02 00:01:10"})];
        assert!(status(&ran, at(day + 1, 120)).is_empty());
        // A zone that does not exist is said on its own row, and stops nothing else.
        let mut odd = jobs.clone();
        odd.insert(
            "c/odd".to_owned(),
            job(&DAILY.replace("Europe/London", "Europe/Londn")),
        );
        let rows = expected(&[], &[], &odd, "2026-07-01", at(day + 2, 0)).unwrap();
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[2]["status"], "unknown", "{rows:?}");
        // So is a schedule that is not one: it is not "not due".
        for schedule in ["15 6 * *", "0 9 1 * 1"] {
            odd.insert(
                "c/odd".to_owned(),
                job(&DAILY.replace("15 6 * * *", schedule)),
            );
            let rows = expected(&[], &[], &odd, "2026-07-01", at(day + 2, 0)).unwrap();
            assert_eq!(rows[2]["status"], "unknown", "{rows:?}");
        }
        // A limit of 59 minutes 59 seconds is waited for as an hour.
        let nearly = job(&DAILY
            .replace("3600", "3599")
            .replace("Europe/London", "UTC"));
        let nearly = BTreeMap::from([("a/nearly".to_owned(), nearly)]);
        let rows = expected(&[], &[], &nearly, "2026-07-01", at(day, 375 + 64)).unwrap();
        assert_eq!(rows[0]["status"], "awaited", "{rows:?}");
    }

    #[test]
    fn a_job_must_need_the_job_whose_table_it_reads() {
        let job = |file: &str, needs: &str| {
            format!(
                "{file}\nschedule: \"15 6 * * *\"\nplatform: lambda\ntimeout: 300\nmemory_mb: 2048\n{needs}"
            )
        };
        let cell = |source: &str| serde_json::json!({"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": source});
        let notebook =
            serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [
                cell("%sql\nCREATE TEMP TABLE positions AS SELECT * FROM PROD.trading.Positions -- today's"),
                cell("print('prod.raw.trades is not SQL here')"),
                cell("%sql\nCREATE OR REPLACE TABLE prod.risk.exposure AS SELECT * FROM positions"),
            ]})
            .to_string();
        let files = |exposure: &str, report: &str| {
            repo(&[
                (
                    "jobs/trading/positions.yaml",
                    &job("sql: sql/positions.sql", "write: true\n"),
                ),
                (
                    "jobs/risk/exposure.yaml",
                    &job("run: notebooks/exposure.ipynb", exposure),
                ),
                ("jobs/risk/report.yaml", &job("sql: sql/report.sql", report)),
                (
                    "sql/positions.sql",
                    "CREATE OR REPLACE TABLE prod.trading.positions AS SELECT * FROM prod.raw.trades",
                ),
                ("notebooks/exposure.ipynb", &notebook),
                (
                    "sql/report.sql",
                    "SELECT * FROM prod.risk.exposure JOIN prod.trading.positions USING (book)",
                ),
            ])
        };
        // Nothing declared: each read of another job's table is named, with the fix.
        // Windows shows a file with `\\`.
        let problems_in = |dir: &Path| -> Vec<String> {
            let (_, problems) = load(dir).unwrap();
            problems.iter().map(|p| p.replace('\\', "/")).collect()
        };
        let problems = problems_in(files("", "").path());
        assert_eq!(
            problems,
            [
                "jobs/risk/exposure.yaml: reads PROD.trading.Positions, which trading/positions writes: add trading/positions to needs",
                "jobs/risk/report.yaml: reads prod.risk.exposure, which risk/exposure writes: add risk/exposure to needs",
                "jobs/risk/report.yaml: reads prod.trading.positions, which trading/positions writes: add trading/positions to needs",
            ]
        );
        // Declared, one of them through another job: nothing to say.
        let dir = files("needs: [trading/positions]\n", "needs: [risk/exposure]\n");
        let (jobs, problems) = load(dir.path()).unwrap();
        assert_eq!(problems, Vec::<String>::new());
        // The wrong way round: the job that writes the table waits for the one that
        // reads it. A notebook that is not one is said so, not read as empty.
        let dir = files("", "needs: [risk/exposure]\n");
        let positions = dir.path().join("jobs/trading/positions.yaml");
        let text = std::fs::read_to_string(&positions).unwrap();
        std::fs::write(&positions, format!("{text}needs: [risk/report]\n")).unwrap();
        let problems = problems_in(dir.path());
        assert_eq!(
            problems,
            [
                "jobs/risk/exposure.yaml: reads PROD.trading.Positions, which trading/positions writes, but trading/positions waits for this job: one of the two must change",
                "jobs/risk/report.yaml: reads prod.trading.positions, which trading/positions writes, but trading/positions waits for this job: one of the two must change",
            ]
        );
        std::fs::write(
            dir.path().join("notebooks/exposure.ipynb"),
            "{\"cells\": 3}",
        )
        .unwrap();
        let problems = problems_in(dir.path());
        assert!(
            problems[0]
                .starts_with("jobs/risk/exposure.yaml: notebooks/exposure.ipynb cannot be read"),
            "{problems:?}"
        );
        assert_eq!(
            graph(&jobs),
            "graph LR\n  j0[\"risk/exposure\"]\n  j2 --> j0\n  j1[\"risk/report\"]\n  j0 --> j1\n  j2[\"trading/positions\"]\n"
        );
    }

    #[test]
    fn a_good_set_of_jobs_loads_by_domain() {
        let dir = repo(&[
            ("jobs/README.md", "what these are"),
            ("jobs/trading/daily.yaml", DAILY),
            ("jobs/risk/check.yaml", CHECK),
            ("notebooks/daily.ipynb", r#"{"nbformat": 4, "cells": []}"#),
            ("sql/check.sql", "SELECT 1"),
        ]);
        let (jobs, problems) = load(dir.path()).unwrap();
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(
            jobs.keys().collect::<Vec<_>>(),
            ["risk/check", "trading/daily"]
        );
        let check = &jobs["risk/check"];
        assert_eq!(
            (check.platform, check.importance, check.timezone.as_str()),
            (Platform::Lambda, Importance::Normal, "UTC")
        );
        assert_eq!(check.needs, ["trading/daily"]);
        let shown = table(&jobs);
        assert!(
            shown.contains(
                "trading/daily  fargate   15 6 * * *      Europe/London  3600s    8192 MB  high"
            ),
            "{shown}"
        );
    }

    #[test]
    fn every_mistake_is_reported_with_its_file() {
        let dir = repo(&[
            ("jobs/stray.yaml", DAILY),
            ("jobs/Bad Name/x.yaml", DAILY),
            ("jobs/trading/daily.yaml", DAILY),
            (
                "jobs/trading/both.yaml",
                &format!("{DAILY}sql: sql/check.sql\n"),
            ),
            (
                "jobs/trading/missing.yaml",
                &DAILY.replace("daily.ipynb", "nope.ipynb"),
            ),
            (
                "jobs/trading/outside.yaml",
                &DAILY.replace("notebooks/daily.ipynb", "../secret.ipynb"),
            ),
            ("jobs/trading/typo.yaml", &format!("{DAILY}timeot: 5\n")),
            (
                "jobs/trading/long.yaml",
                &CHECK
                    .replace("timeout: 300", "timeout: 901")
                    .replace("memory_mb: 2048", "memory_mb: 64")
                    .replace(
                        "needs: [trading/daily]",
                        "needs: [trading/nobody, trading/long]",
                    ),
            ),
            (
                "jobs/trading/cron.yaml",
                &DAILY
                    .replace("15 6 * * *", "61 6 * * *")
                    .replace("Europe/London", "London"),
            ),
            (
                "jobs/trading/a.yaml",
                &format!("{DAILY}needs: [trading/b]\n"),
            ),
            (
                "jobs/trading/b.yaml",
                &format!("{DAILY}needs: [trading/a]\npython: true\nparams: {{\"bad name\": x}}\n"),
            ),
            ("jobs/trading/sqlpy.yaml", &format!("{CHECK}python: true\n")),
            ("jobs/trading/nested/deep.yaml", DAILY),
            ("jobs/risk/c.yaml", &format!("{DAILY}needs: [risk/d]\n")),
            ("jobs/risk/d.yaml", &format!("{DAILY}needs: [risk/c]\n")),
            ("jobs/trading.v2/daily.yaml", DAILY),
            (
                "jobs/trading/zone.yaml",
                &DAILY.replace("Europe/London", "Europe/Londn"),
            ),
            (
                "jobs/trading/size.yaml",
                &DAILY.replace("memory_mb: 8192", "memory_mb: 513"),
            ),
            ("notebooks/daily.ipynb", r#"{"nbformat": 4, "cells": []}"#),
            ("sql/check.sql", "SELECT 1"),
        ]);
        let (_, problems) = load(dir.path()).unwrap();
        let has = |file: &str, what: &str| {
            assert!(
                problems.iter().any(
                    |p| p.replace('\\', "/").starts_with(&format!("jobs/{file}"))
                        && p.contains(what)
                ),
                "no {what:?} for {file} in {problems:#?}"
            );
        };
        has("stray.yaml", "domain folder");
        has("Bad Name", "lower-case");
        has("trading/both.yaml", "either run");
        has("trading/missing.yaml", "does not exist");
        has("trading/outside.yaml", "inside the repository");
        has("trading/typo.yaml", "timeot");
        has("trading/long.yaml", "more than Lambda allows");
        has("trading/long.yaml", "outside what Lambda allows");
        has("trading/long.yaml", "not a job");
        has("trading/long.yaml", "cannot need itself");
        has("trading/cron.yaml", "minute");
        has("trading/cron.yaml", "timezone");
        has("trading/b.yaml", "param name");
        has("trading/sqlpy.yaml", "python applies to a notebook");
        has(
            "trading/a.yaml",
            "in a circle: trading/a needs trading/b needs trading/a",
        );
        has(
            "trading/b.yaml",
            "in a circle: trading/b needs trading/a needs trading/b",
        );
        // A second, separate circle is reported in the same run.
        has("risk/c.yaml", "in a circle");
        has("risk/d.yaml", "in a circle");
        has("trading.v2", "lower-case");
        has("trading/nested", "not folders");
        has("trading/zone.yaml", "timezone");
        has("trading/size.yaml", "not a size Fargate offers");
        // The one good file raised nothing.
        assert!(
            !problems
                .iter()
                .any(|p| p.replace('\\', "/").starts_with("jobs/trading/daily.yaml")),
            "{problems:#?}"
        );
    }

    #[test]
    fn cron_fields_are_checked_one_by_one() {
        for good in [
            "* * * * *",
            "15 6 * * *",
            "*/15 0-6 1,15 1-12/3 0",
            "0 0 31 12 7",
        ] {
            assert_eq!(cron_problem(good), None, "{good}");
        }
        for bad in [
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "MON * * * *",
            "* * * * * *",
        ] {
            assert!(cron_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn fargate_sizes_are_the_ones_on_sale() {
        for good in [
            512,
            1024,
            2048,
            30 * 1024,
            32 * 1024,
            36 * 1024,
            60 * 1024,
            64 * 1024,
            120 * 1024,
            244 * 1024,
        ] {
            assert!(fargate_memory(good), "{good}");
        }
        for bad in [
            0,
            256,
            513,
            1500,
            31 * 1024,
            34 * 1024,
            68 * 1024,
            124 * 1024,
            200 * 1024,
        ] {
            assert!(!fargate_memory(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_repository_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.sql"), "SELECT 1").unwrap();
        let dir = repo(&[
            (
                "jobs/risk/check.yaml",
                &CHECK.replace("needs: [trading/daily]\n", ""),
            ),
            ("sql/keep", ""),
        ]);
        std::os::unix::fs::symlink(
            outside.path().join("secret.sql"),
            dir.path().join("sql/check.sql"),
        )
        .unwrap();
        let (_, problems) = load(dir.path()).unwrap();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("leads outside the repository")),
            "{problems:#?}"
        );
        // A link that stays inside is fine.
        std::fs::remove_file(dir.path().join("sql/check.sql")).unwrap();
        std::fs::write(dir.path().join("sql/real.sql"), "SELECT 1").unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("sql/real.sql"),
            dir.path().join("sql/check.sql"),
        )
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().1, Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_does_not_hide_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        let dir = repo(&[
            ("jobs/locked/x.yaml", DAILY),
            ("jobs/trading/typo.yaml", &format!("{DAILY}timeot: 5\n")),
            ("notebooks/daily.ipynb", r#"{"nbformat": 4, "cells": []}"#),
        ]);
        let locked = dir.path().join("jobs/locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything, so only check when the lock really holds.
        if std::fs::read_dir(&locked).is_err() {
            let (_, problems) = load(dir.path()).unwrap();
            assert!(
                problems
                    .iter()
                    .any(|p| p.starts_with("jobs/locked: cannot read")),
                "{problems:#?}"
            );
            assert!(
                problems.iter().any(|p| p.contains("timeot")),
                "{problems:#?}"
            );
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn no_jobs_folder_is_said_plainly() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            load(dir.path())
                .unwrap_err()
                .to_string()
                .contains("no jobs folder")
        );
    }
}
