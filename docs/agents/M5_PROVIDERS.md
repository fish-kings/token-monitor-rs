# M5 provider-group brief

Port a group of upstream limits providers. Read first: `docs/agents/BRIEF.md` (conventions + privacy rules — strict),
`crates/tm-limits/README.md` (how to add a provider), and the reference providers
`crates/tm-limits/src/providers/{claude,codex,helpers}.rs`.
Upstream: `../token-monitor-upstream/src/shared/providers/<id>/` (limits*.js, account*.js,
tests) plus `src/electron/providers/<id>/` where it exists. Port faithfully: same endpoints, headers, credential sources
and order, response mapping, error statuses, account slots, credential store paths.

Rules
- Files you own: `crates/tm-limits/src/providers/<id>.rs` for your ids, your registration lines in `providers/mod.rs`,
  and a private helper module `providers/group_<x>_util.rs`. Other agents edit `providers/mod.rs` concurrently: re-read
  it right before each edit, make small insertions, never rewrite or reorder others' lines.
- Do not edit helpers.rs, http.rs, provider.rs or other shared tm-limits modules, nor `src/` or tm-core. If a shared
  change is required, report it.
- No live network calls. Tests use upstream test payloads (parse → rows).
- Login flows (OAuth/browser login, PTY CLIs) are out of scope: treat as not configured; note in report.
- Don't commit. rustfmt only your files. Verify: `cargo clippy -p tm-limits --all-targets` (0 warnings in your files),
  `cargo test -p tm-limits`.
- Work provider by provider, keeping the crate compiling. Report < 250 words: ids done, left out per id, test count.
