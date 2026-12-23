---
Title: Use Vega-Lite for charts
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0004"
status: For Review
architectural-significance: LOW
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0004: Use Vega-Lite for charts

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | LOW |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Charts are Vega-Lite, vendored into the binary. A chart is saved in the notebook as five validated settings (mark, x, y, colour, summary), and the spec is rebuilt from them each time.

## Context

Charts must work offline, be buildable by non-programmers from drop-downs, and be safe to load from a notebook someone else wrote.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1.

## Options considered + consequences

### Option 1: Vega-Lite

**Description:** Declarative JSON grammar rendered in the browser.

**Consequences:**
- Pros: a chart is data, so it can be generated from a small form and stored in `.ipynb`; built-in tooltips and aggregation; canvas renderer.
- Cons: larger bundle; needs `unsafe-eval` in the page's content security policy.

### Option 2: Observable Plot

**Description:** A JavaScript charting API.

**Consequences:**
- Pros: small and terse for hand-written charts.
- Cons: a chart is code, not data, so there is no safe, standard way to store one in a notebook.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
