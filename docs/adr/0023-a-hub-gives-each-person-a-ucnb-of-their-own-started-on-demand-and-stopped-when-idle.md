---
Title: A hub gives each person a ucnb of their own, started on demand and stopped when idle
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0023"
status: Draft
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.5"
last-modified: 2026-12-28
confluence-url:
---

# ADR-0023: A hub gives each person a ucnb of their own, started on demand and stopped when idle

| | |
|---|---|
| **State** | Draft |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.5 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

The owner wants ucnb as a service for a team, with the aim of cheaper exploration and job runs than Databricks compute. ucnb is built for one person: one engine, one set of sign-ins, one Python. Rather than rebuild it to hold many people, a small hub in front starts one ucnb per person and passes their requests to it. Phase 24 (the hub itself, sessions as processes on its machine) is built in v0.10; containers on ECS, verified sign-in from the load balancer, Databricks browser sign-in through the hub and notebooks in a bucket are the phases after.

## Context

ucnb listens on this computer only and is opened with a secret in the link. Everything in it is single-user by design: DuckDB runs inside the process, so one person's runaway query would take down everyone sharing it; Python cells are not sandboxed (ADR-0011), so sharing a process would let anyone run code as everyone; and data access must stay each person's own, under their own Unity Catalog permissions. Exploratory users are idle most of the time, so what costs money is a session left running.

```mermaid
%% name: hub-on-aws
flowchart LR
  P[People, from the address ranges allowed] -- "HTTPS 443" --> LB[Load balancer: signs everyone in with OIDC]
  LB -- "8640, signed token" --> H
  subgraph service cluster
    H[Hub: one task]
  end
  subgraph session cluster
    S1[Session: one person]
    S2[Session: one person]
  end
  H -- "8642, a secret per session" --> S1
  H -- "8642" --> S2
  H -- "start, find, stop" --> S1
  H -- "read and write" --> N[(Notebooks bucket)]
  S1 -. "only what access names" .-> D[(Named secrets and buckets)]
  IdP[Sign-in provider] <-- "HTTPS" --> LB
```

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Chosen by the owner (28 December 2026): one ucnb per person behind a hub, started on demand, with an optional hot spare. `ucnb hub` is the same binary. It is told who is asking by the proxy in front (a load balancer or sign-in proxy that has already signed the person in) in a configured header, and must be reachable from that proxy only. It keeps a session per person, starts one on their first request (or hands them a waiting spare and starts another behind it), stops a session nobody has used for `idle_seconds`, and never runs more than `max_sessions`. Each session is given a secret only the hub knows, and the hub puts it on every request it passes on, so a session answers nobody else. Because the browser now carries the person's sign-in on every request, the hub refuses API calls that another site caused. A session starts signed out of Databricks: it gets a home folder of its own and none of the hub's `DATABRICKS_` variables, and the hub refuses to start if the config names a shared profile. Where sessions run is the one part that changes by platform: processes on the hub's machine first (enough for one trusted team on one machine, and for tests), then a container per person on ECS, Fargate first for its stronger isolation and no machines to keep, with an EC2 scaling group as a later setting for cheaper idle users and faster starts.

## Options considered + consequences

### Option 1: A hub in front of one ucnb per person

**Description:** Recommended option

**Consequences:**
- Pros: ucnb itself barely changes; each person keeps their own engine, memory limit, Python and sign-ins, so one person cannot break or read another's session; idle people cost nothing once stopped; the hot spare hides the start time.
- Cons: a stopped session loses its tables and local files, so notebooks must live elsewhere (the Databricks workspace today, a bucket later); one container per active person costs more than a shared process would; the hub is one more thing to run.

### Option 2: One ucnb process shared by everyone

**Description:** Not chosen

**Consequences:**
- Pros: cheapest per idle person; one thing to run.
- Cons: a rebuild: sign-in and sessions inside ucnb, an engine and sign-ins per person, limits per person inside one process, local file reads confined, and Python cells switched off or put in containers anyway.

### Option 3: An existing hub (JupyterHub, a Kubernetes operator)

**Description:** Not chosen

**Consequences:**
- Pros: mature spawners and sign-in.
- Cons: a second product to deploy and learn for what is a few hundred lines here; ucnb would stop being one binary.

### Option 4: Host ucnb as a Databricks App

**Description:** Not chosen

**Consequences:**
- Pros: sign-in and the person's token are provided.
- Cons: one shared container, so every problem of the shared process; small sizes; and the point is to spend less on Databricks compute. Not checked in detail.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-28 | Initial draft of a proposal; nothing is built yet. |
| 0.2 | 2026-12-28 | Phase 25 is built (v0.11). Sessions can be ECS tasks: Fargate, or a named capacity provider. The hub keeps no database: its tasks carry `startedBy` and a tag naming their person, and each task's secret is in its own run settings, so a restarted hub reads everything back from ECS; the cost is that whoever may describe tasks in the cluster can read those secrets. Stopping a hub leaves its tasks running for the next one. A request that would wait too long for a start is shown a page that retries. Behind an AWS load balancer the person is taken from its signed token, checked with aws-lc-rs (already in the build) against the load balancer's published key, its ARN and the expiry; a trusted header remains for other proxies. |
| 0.3 | 2026-12-28 | Phase 26 is built (v0.12). A browser sign-in to Databricks returns to the hub's `public_url` and is passed to the person's session, which finishes only the sign-in whose `state` it issued; that one path is exempt from the hub's refusal of calls caused by another site. It needs a custom OAuth app that allows the hub's address, because Databricks' own client allows only the person's own computer. |
| 0.4 | 2026-12-28 | Phase 27 is built (v0.13). Notebooks are kept by the hub, not by sessions: with a bucket set, the hub answers the page's three notebook calls (list, open, save) itself from a folder per person. Chosen over giving sessions the bucket because Python cells are not sandboxed: a session's role would be every user's role, and anyone could read anyone's notebooks. The S3 API is called directly, with an `endpoint` setting for other stores that speak it; object keys use only letters, digits, `.` and `-`, so that every signer and store writes them the same way. |
| 0.5 | 2027-01-01 | Phase 28 is built (v0.21), checked with cfn-lint and never deployed. `ucnb jobs infra` also makes a hub from a `hub` section in the platform file: an internal load balancer whose HTTPS listener signs everyone in with OIDC before anything reaches the hub, the hub as a service of one task, and the session's task definition. By the owner's choices: OIDC (the client secret is read from Secrets Manager when the stack is made, never written down), internal unless said otherwise with the address ranges let in always named, and settings in the platform file. What only the stack knows (the load balancer, subnets, security group) reaches the hub through `UCNB_CONFIG_EXTRA`, a new way to lay settings over the config file, so nothing is copied back by hand. |
