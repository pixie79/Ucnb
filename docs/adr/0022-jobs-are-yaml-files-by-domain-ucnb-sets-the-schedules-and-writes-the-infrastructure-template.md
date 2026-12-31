---
Title: Jobs are YAML files by domain; ucnb sets the schedules and writes the infrastructure template
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0022"
status: Draft
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.9"
last-modified: 2026-12-26
confluence-url:
---

# ADR-0022: Jobs are YAML files by domain; ucnb sets the schedules and writes the infrastructure template

| | |
|---|---|
| **State** | Draft |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.9 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

The owner asked for a job scheduling system kept in git and deployed by CI/CD, a status view, alerts by importance, and a way to tell lineage and dependency between jobs, without Step Functions and built so that the cloud services underneath could be swapped. This record holds the decisions made on 26 December 2026. Built so far: the job files and their check.

## Context

Two groups own two different things. Data engineers and end users own jobs: what runs, when, how important it is. A platform team owns where it runs: network, roles, sizes. They should sit in one repository but be approved by different people. A clock-based scheduler cannot express that one job follows another, and nothing yet records which tables a job reads or writes. The more of this that lives in one cloud's own services, the harder it is to move.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Decided by the owner: (1) one YAML file per job, in a folder per domain (`jobs/<domain>/<job>.yaml`), so CODEOWNERS can give each domain its own approvers; (2) a separate infra YAML in the same repository, from which ucnb writes a CloudFormation template; (3) ucnb sets the schedules itself through the scheduler's API (EventBridge Scheduler first), showing a diff before it applies; (4) the status view lives inside ucnb, to be wrapped in a service with sign-in later if wanted; (5) alerts are rules and topics generated from the job files' importance levels; (6) no Step Functions; (7) cloud-neutral where it can be. From (6) and (7), the design: the facts about a run are ucnb's own and travel in plain files. Each run ends with its status line and also writes a small record (job, run date, status, reason, times, peak memory, tables read and written) to object storage, which ucnb can already write on any cloud. One small file per run is needed so that runs never write over each other and a waiting job sees a result at once; but thousands of small files are slow to list and awkward to query, so, as the owner asked, an hourly job folds the small files into one Parquet file per date and removes them (Parquet cannot be added to, so the day's file is rewritten each hour with the new records in it, then swapped in). That is the run history: a table any engine can read and chart, and that can be registered in Unity Catalog. The status view and `ucnb jobs status` read the history plus the last hour's small files with DuckDB; a schedule with no record is a missed run. The cloud's log service keeps the job it is best at: on AWS, a metric filter on the status line drives the alerts within seconds, and platform events catch a job killed before it could write anything. Lineage comes from the SQL each run executed, so nobody declares it. A job file may declare `needs`; `ucnb jobs check` fails CI on a cycle, an unknown job, or a job that reads a table another job writes without declaring it. A job with `needs` keeps an ordinary schedule and, at start, waits for the records of what it needs for the same run date, up to its own time limit: ordering needs no orchestrator and no cloud event rules. Only three things are cloud-specific, each behind one small part of ucnb: setting schedules, the infrastructure template, and catching a job the platform killed before it could write a record.

## Options considered + consequences

### Option 1: Job files by domain; run records in object storage; dependencies by waiting; three cloud-specific edges

**Description:** Recommended option

**Consequences:**
- Pros: each group approves only its own files; status, lineage and dependencies work the same on any cloud and need only a bucket; no orchestrator to deploy; lineage costs job authors nothing.
- Cons: a waiting job occupies its container until what it needs is done; table-level lineage only, and only for SQL (Python cells are opaque); a job the platform kills leaves no record, so one cloud-specific alarm per platform remains; ucnb needs permission to write schedules.

### Option 2: Chain jobs with cloud event rules

**Description:** Not chosen

**Consequences:**
- Pros: no waiting container.
- Cons: ties ordering to one cloud's event service, and a job with several needs still has to check them itself.

### Option 3: Step Functions

**Description:** Not chosen

**Consequences:**
- Pros: a real orchestrator: joins, retries, a visual history.
- Cons: the owner ruled it out: more to deploy, AWS only, and a second place to look for status.

### Option 4: The cloud's log service as the only record

**Description:** Not chosen

**Consequences:**
- Pros: nothing extra to write; on AWS, CloudWatch is the quickest route to an alert, and is kept for that.
- Cons: as the history it falls short: queries are billed by data scanned and answer in seconds, not as a table to join or chart; logs expire; and each cloud has its own query language and API.

### Option 5: Everything, schedules included, in the infrastructure template

**Description:** Not chosen

**Consequences:**
- Pros: one deployment path.
- Cons: every job change becomes a stack update approved by the platform team; the owner chose the API for schedules.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-26 | Initial draft of a proposal; nothing is built yet. |
| 0.2 | 2026-12-26 | No Step Functions and cloud-neutral by the owner's choice: run records in object storage, dependencies by waiting on them. |
| 0.3 | 2026-12-26 | Run records are folded into a Parquet table, one file per date, rewritten hourly, by the owner's choice; the cloud's logs stay as the live alerting path. |
| 0.4 | 2026-12-26 | Job files and `ucnb jobs check` are built (v0.8): schedules are five cron fields plus a time zone, cloud-neutral, to be translated for each scheduler; the rest is still to build. |
| 0.5 | 2026-12-26 | Schedules are built (v0.9): `ucnb jobs plan` and `apply` call EventBridge Scheduler's API, signed by ucnb itself with no AWS SDK crate for it. One schedule per job in a schedule group that holds nothing else, so that a schedule with no job file is removed; the group `default` is refused. The platform's settings are `infra/platform.yaml`, owned apart from the job files. An update replaces a schedule whole; only the settings ucnb sets are compared, so the service's own defaults do not show as changes. Time zones are checked against the time zone database's names, kept in the binary. |
| 0.6 | 2026-12-26 | Run history is built (v0.14). A named run writes its record when it ends, from the same place that prints the status line, so a run ended by its time limit records too; the write has its own thread, the caller waits at most 5 seconds for it, and it can only warn; Lambda's margin is 10 seconds to leave room for it. Records go under `runs/<date>/`. `ucnb jobs fold` makes a date's new Parquet file, under a name of its own in `days/<date>/`, from the waiting records and the files already there, one row per run id, and only then removes what it was made from. Nothing is written over, so there is no read-modify-write to race: two folds at once, or one that fails, can leave a run in two files until the next fold (readers take one row per run) and can never lose one. This was chosen over a lock or conditional writes, which not every store offers. Kept in a folder or over the S3 API (which other stores also speak) and written by ucnb itself, not through DuckDB, because the time-limit thread cannot use an engine that is busy. Lineage is not in the record yet. |
| 0.7 | 2026-12-30 | Lineage is in the record (v0.15): `reads` and `writes`, the tables the run's SQL named, each as it was written. Reads come from DuckDB's own parse of each query; a written table is the name after the statement's leading words (INSERT INTO, CREATE TABLE, MERGE INTO and so on). Taken from the text as each statement runs, so a failed run records what it tried. Every query in a statement (subqueries, and the sources of UPDATE ... FROM, DELETE ... USING and MERGE ... USING) is read the same way, and a WITH name counts only where it is declared. Each statement is noted just before it runs, so one that is never reached is not recorded. Not recorded: files and table functions, temporary tables, and a query inside another statement that does not start with SELECT or WITH. |
| 0.8 | 2026-12-31 | Dependencies are built (v0.16). `ucnb jobs check` reads each job's SQL without running it and fails on a job that reads a table another writes without needing it. A job started with `--needs` (added to its schedule from the job file) waits for an `ok` record of each needed job, in the day's records or its folded file, within its own time limit; a failed needed job is not final, since its schedule may retry it. The same run date is the UTC date the waiting job started on, so a chain must not cross midnight UTC. `ucnb jobs graph` prints the needs as a Mermaid flowchart. |
| 0.9 | 2026-12-31 | The status page and the template are built (v0.19, v0.20). `ucnb jobs status` and the notebook's Jobs page read the run history and work out from the job files' schedules what was missed. `ucnb jobs infra` writes the CloudFormation template from a `stack` section in the platform file, naming everything from the ARNs already there. Alerts, by the owner's choice: one alarm per importance, not per job, on the status line each job ends with (which now carries the job's importance); the alert says a job of that importance failed and `ucnb jobs status --failed` says which. Delivery is an SNS topic per importance with the subscriptions listed in the file; AWS Chatbot was left out as more than is needed (Slack by a channel's email address or through PagerDuty). Runs the platform ends itself leave no status line, so they go to the loudest topic. Added the same day at the owner's request: the template can also make, each optional and locked down, a network for Fargate jobs (private subnets behind one NAT gateway, nothing in, HTTPS out), the image repository (a template of its own, since the image must exist first) and the jobs' access to named secrets and buckets, with bare wildcards refused. |
