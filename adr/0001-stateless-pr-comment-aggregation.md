# 0001. Stateless pull request comment aggregation and core boundary

- Status: Accepted
- Date: 2026-12-15

## Context

In GitHub Actions workflows, separate jobs (`rust`, `ui`, `python`) execute on
independent runners with no shared database. To produce a single unified pull
request summary table across jobs without requiring external storage or manual
artifact wiring, each job must be able to read prior job results from the pull
request itself and merge its own update safely.

At the same time, embedding raw JSON inside GitHub Markdown HTML comments breaks
whenever a test name or failure message contains `--` or `-->`, and mixing
Markdown formatting directly into the parser library couples core parsing to
GitHub comment presentation.

## Decision

We will keep `crates/barnacle_core` limited to pure parsers (`junit`,
`cargo_test`, `coverage`, `detect`, `github_jobs`) and serializable data models
(`JobSummary` and related types), with zero filesystem I/O, network I/O, or
Markdown presentation logic.

Presentation and stateless PR comment merging live in `crates/barnacle_cli`:

- `report::SummaryView` aggregates `[JobSummary]` into a typed view struct, and
  `markdown::Document` renders it through a small GFM block AST (`Heading`,
  `Table`, `BulletList`, `Details`, `HtmlComment`) that enforces cell escaping
  and structural block spacing.
- Terminal output (`barnacle render`) and `$GITHUB_STEP_SUMMARY` emit pure
  human-readable Markdown without hidden state comments.
- GitHub PR comments (`render_sticky_comment`) append a deflate-compressed,
  base64-encoded state footer (`<!-- barnacle:state:z1:<payload> -->`). Jobs
  merge by `(job_name, flag)` when `head_sha` matches, discard prior state when
  a new commit is pushed, compact per-test lists above 32 KB of raw JSON, and
  delete duplicate marker comments if parallel jobs race on initial creation.

## Consequences

- `barnacle_core` stays small, fast to compile on native and WASM targets, and
  decoupled from PR comment formatting.
- Local renders and step summaries stay clean, while multi-job PR comments work
  out of the box with ~75% smaller embedded state than raw base64 JSON.
- Large parallel build matrices that finish at the same second can still use
  per-job JSON artifacts (`summary-out`) plus a single downstream
  `barnacle comment` fan-in job to avoid concurrent `PATCH` edits.
