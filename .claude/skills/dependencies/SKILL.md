---
name: dependencies
description: Add, update or audit ucnb's Rust dependencies under the 48-hour cool-down and no-yanked-crates rules. Use before or after cargo add / cargo update, when the supply-chain CI job fails, or when asked about a crate version, a yanked crate or a security advisory.
---

# Dependencies

The rules are in `AGENTS.md` under "Dependencies"; the reasons are in
`docs/adr/0014-*.md`.

## Adding or updating a crate

1. Make the change (`cargo add <crate>` or `cargo update -p <crate>`).
2. Check the lockfile:

   ```zsh
   python3 scripts/check-cooldown.py
   ```

3. If a version is too new, pin back and check again. `cargo add` writes
   the newest version into `Cargo.toml` as the minimum; lower it there
   first or the pin cannot go below it. Crates that depend
   on each other can need more than one round:

   ```zsh
   python3 scripts/check-cooldown.py --pin
   ```

4. Check advisories, licences and sources:

   ```zsh
   cargo deny check
   ```

5. Run the `build-and-test` skill. Commit `Cargo.toml` and `Cargo.lock`
   together.

## When the check fails

- **Too new**: pin back (step 3). Do not add an exception to save time.
- **Yanked**: move to a version that is not yanked, older or newer. If
  the only fix is younger than 48 hours, that is what an exception is for.
- **Advisory with a fix younger than 48 hours**: add an `[[exception]]`
  to `cooldown.toml` with the crate, the exact version, the advisory id
  as the reason and an expiry date a week or two out. Say so in the PR.
- **New licence**: read it, then add it to `deny.toml` only if it is
  permissive. Ask the code owner otherwise.

## Do not

- Do not delete `Cargo.lock` to make a check pass.
- Do not add a git or path dependency; crates.io is the only source.
- Do not widen `own` in `cooldown.toml` beyond crates we publish.
