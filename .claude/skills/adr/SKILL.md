---
name: adr
description: Add or update an architecture decision record in docs/adr for ucnb. Use when a design choice is made, changed or reversed, or when asked why something is built the way it is.
---

# Architecture decision records

Decisions live in `docs/adr/`, one per file, named
`NNNN-kebab-title.md`. `docs/adr/README.md` is the index.

## When to write one

A choice between real alternatives that someone could later ask "why?"
about: engine, formats, auth, security model, distribution. Not for bug
fixes or refactors.

## Rules

- Copy the structure of an existing ADR exactly, including the front
  matter keys. Field names and order are fixed.
- Number: next free number. Never renumber.
- State is one of `Draft`, `For Review`, `Accepted`, `Rejected`,
  `Superseded`, identical in the front matter and the table under the
  title. Only the maintainer moves an ADR to `Accepted`.
- The title evolves with the state: "We need to decide X", then "We are
  considering A, B for X", then "Use A for X". Keep the front matter
  `Title` and the H1 the same.
- Give every option a fair description with pros and cons, then say
  which is recommended and why.
- Delete a section that does not apply. No placeholders, no "N/A".
- Costs use vendor rack rates and say so.
- A structural point gets a Mermaid diagram with a `%% name: slug` first
  line, not paragraphs of prose.
- On a content change bump the version (`0.1` to `0.2`) and add a row to
  the version history. A state change bumps the major version.
- To reverse a decision, write a new ADR and mark the old one
  `Superseded` with a link; do not rewrite history.
- Add the new ADR to `docs/adr/README.md`.
