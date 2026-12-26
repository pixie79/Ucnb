---
Title: Results stay out of notebook files unless asked, and Ask checks its SQL without reading rows
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0020"
status: For Review
architectural-significance: LOW
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-26
confluence-url:
---

# ADR-0020: Results stay out of notebook files unless asked, and Ask checks its SQL without reading rows

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | LOW |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Four notebook features arrived together: results kept in the file, Markdown shown as text formatting, SQL autocomplete, and an Ask that corrects itself. Two of them touch where data goes, so the choices are written down: a result is saved into a notebook only when the user ticks a box, in a fixed plain shape; and Ask has DuckDB plan the model's SQL, not run it, and sends the model only the planning error.

## Context

A notebook file travels: to a shared folder, to git, to a Databricks workspace. Until now it held SQL and settings, never rows. Jupyter saves every output by default. Separately, a model's first SQL is often wrong in a small way (a column name), which DuckDB can say without touching data; running the query to find out would cost a scan and could put row values into an error that then goes to the model.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Keep results only when asked: a per-notebook tick box, off for a new notebook and on for one that arrived with results. What is kept is the first 200 rows as plain values under ucnb's own type, with a tab-separated copy other tools can show; on reading, it goes through the same closed-shape check as cell settings, and the page builds it with text nodes only. For Ask: each statement the model writes passes the read-only check and is planned (`prepare`), none is run; SQL that calls a table function is refused before DuckDB opens its file; a binding or catalog error (names and types only) goes back to the model, at most twice, and any other error is shown to the user and not sent; SQL that still fails is shown with DuckDB's reason for the user to edit. Job mode (`ucnb run`) never writes results into a notebook, by the owner's decision on 26 December 2026: keeping rows in a file is a choice a person makes in the notebook, and a job's data goes only where `--out` says.

## Options considered + consequences

### Option 1: Opt-in results in a closed shape; Ask plans without running

**Description:** Recommended option

**Consequences:**
- Pros: rows reach a file only by the user's choice; a hostile file's result cannot carry markup; Ask's promise that only names go to the model still holds; a wrong column is fixed before the user sees it.
- Cons: a notebook opened in Jupyter shows a plain-text table, not a rich one; planning does not catch errors that depend on values (a failed cast); each correction is another model call.

### Option 2: Save every result, as Jupyter does

**Description:** Not chosen

**Consequences:**
- Pros: nothing to tick.
- Cons: governed rows would leave with every save, including to Databricks, without anyone deciding so.

### Option 3: Save results as HTML for other tools

**Description:** Not chosen

**Consequences:**
- Pros: rich tables in Jupyter and Databricks.
- Cons: ucnb would have to write, and other tools render, HTML made from data; ucnb's own rule is never to treat a file's content as markup.

### Option 4: Ask runs its SQL to check it

**Description:** Not chosen

**Consequences:**
- Pros: also catches errors that depend on values.
- Cons: a full query per attempt on the user's bill, and run-time errors can quote row values, which would then be sent to the model.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-26 | Initial draft, written from the working implementation. |
