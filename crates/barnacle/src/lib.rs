pub mod github;
pub mod markdown;
pub mod report;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use barnacle_core::coverage;
use barnacle_core::detect::{parse_coverage, parse_tests};
use barnacle_core::github_jobs::JobLookup;
use barnacle_core::junit;
use barnacle_core::model::{JobSummary, TestSummary};
use clap::{Args, Parser, Subcommand};

use crate::github::{GitHubClient, UpsertOutcome, detect_pr_number};
use crate::report::{extract_summaries, merge_summaries, render_markdown};

#[derive(Debug, Parser)]
#[command(
    name = "barnacle",
    version,
    about = "CI test, coverage, and workflow timing auditor for GitHub Actions"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Parse test reports, coverage files, and job timings into a JSON summary.
    Analyze(AnalyzeArgs),
    /// Render one or more JSON job summaries as Markdown.
    Render(RenderArgs),
    /// Post or update the sticky PR summary comment from JSON job summaries.
    Comment(CommentArgs),
    /// Analyze the current job, write step summary, and update the PR comment.
    Run(RunArgs),
}

#[derive(Debug, Clone, Args)]
struct AnalyzeArgs {
    /// Logical component tag (e.g. `rust`, `ui`, `python`). Defaults to `$GITHUB_JOB`.
    #[arg(long)]
    flag: Option<String>,

    /// Display name for this job. Defaults to the GitHub API job name or `$GITHUB_JOB`.
    #[arg(long)]
    job_name: Option<String>,

    /// Test output paths or globs (JUnit XML or `cargo test` text/JSON).
    #[arg(long)]
    tests: Vec<String>,

    /// JUnit XML paths or globs.
    #[arg(long)]
    junit: Vec<String>,

    /// Coverage report paths or globs (LCOV, `cargo llvm-cov --json`, Cobertura XML).
    #[arg(long)]
    coverage: Vec<String>,

    /// Explicit cache hit outcome (`true` or `false`), e.g. from `actions/cache`.
    #[arg(long)]
    cache_hit: Option<bool>,

    /// Query the GitHub Actions API for job duration, step timings, and cache steps.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    job_timing: bool,

    /// Warn instead of failing when a file glob matches zero files.
    #[arg(long, default_value_t = false)]
    allow_missing: bool,

    /// Override the commit SHA recorded in the summary.
    #[arg(long)]
    head_sha: Option<String>,

    /// Repository in `owner/repo` form.
    #[arg(long, env = "GITHUB_REPOSITORY")]
    repo: Option<String>,

    /// GitHub Actions workflow run ID.
    #[arg(long, env = "GITHUB_RUN_ID")]
    run_id: Option<u64>,

    /// GitHub Actions workflow run attempt.
    #[arg(long, env = "GITHUB_RUN_ATTEMPT")]
    run_attempt: Option<u32>,

    /// GitHub token used for reading job timings.
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    github_token: Option<String>,

    /// GitHub REST API base URL.
    #[arg(long, env = "GITHUB_API_URL", default_value = "https://api.github.com")]
    api_url: String,

    /// Write JSON output to this path (prints to stdout when omitted).
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct RenderArgs {
    /// One or more `JobSummary` JSON paths or globs.
    #[arg(long, required = true)]
    summary: Vec<String>,

    /// Existing sticky comment Markdown file whose embedded state should be merged.
    #[arg(long)]
    existing: Option<PathBuf>,

    /// Public repository URL (e.g. `https://github.com/owner/repo`) for commit/run links.
    #[arg(long)]
    repo_url: Option<String>,

    /// Also append rendered Markdown to `$GITHUB_STEP_SUMMARY` when set.
    #[arg(long, default_value_t = false)]
    step_summary: bool,

    /// Write rendered Markdown to this path (prints to stdout when omitted).
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct CommentArgs {
    /// One or more `JobSummary` JSON paths or globs.
    #[arg(long, required = true)]
    summary: Vec<String>,

    /// Repository in `owner/repo` form.
    #[arg(long, env = "GITHUB_REPOSITORY")]
    repo: String,

    /// Pull request number (auto-detected from `$GITHUB_EVENT_PATH` or `$GITHUB_REF` when omitted).
    #[arg(long)]
    pr: Option<u64>,

    /// GitHub token with `pull-requests: write` permission.
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    github_token: String,

    /// GitHub REST API base URL.
    #[arg(long, env = "GITHUB_API_URL", default_value = "https://api.github.com")]
    api_url: String,

    /// GitHub web server base URL.
    #[arg(long, env = "GITHUB_SERVER_URL", default_value = "https://github.com")]
    server_url: String,

    /// Append rendered Markdown to `$GITHUB_STEP_SUMMARY` when present.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    step_summary: bool,

    /// Fail instead of warning when `GITHUB_TOKEN` lacks `pull-requests: write` (e.g. fork PRs).
    #[arg(long, default_value_t = false)]
    strict_permissions: bool,
}

#[derive(Debug, Args)]
struct RunArgs {
    #[command(flatten)]
    analyze: AnalyzeArgs,

    /// Pull request number override.
    #[arg(long)]
    pr: Option<u64>,

    /// Post or update the sticky PR comment when running on a pull request.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    comment: bool,

    /// Append rendered Markdown to `$GITHUB_STEP_SUMMARY` when present.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    step_summary: bool,

    /// GitHub web server base URL.
    #[arg(long, env = "GITHUB_SERVER_URL", default_value = "https://github.com")]
    server_url: String,

    /// Fail when any test in the parsed reports failed.
    #[arg(long, default_value_t = false)]
    fail_on_test_failure: bool,

    /// Fail instead of warning when `GITHUB_TOKEN` lacks `pull-requests: write`.
    #[arg(long, default_value_t = false)]
    strict_permissions: bool,
}

pub fn run_from_args<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = Cli::try_parse_from(args)?;
    match cli.command {
        Command::Analyze(args) => cmd_analyze(&args).map(|_| ()),
        Command::Render(args) => cmd_render(&args),
        Command::Comment(args) => cmd_comment(&args),
        Command::Run(args) => cmd_run(&args),
    }
}

fn cmd_analyze(args: &AnalyzeArgs) -> Result<JobSummary> {
    let env_job = non_empty_env("GITHUB_JOB");
    let flag = args
        .flag
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env_job.clone())
        .unwrap_or_else(|| "default".to_owned());
    let initial_job_name = args
        .job_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(env_job)
        .unwrap_or_else(|| flag.clone());

    let mut summary = JobSummary::new(initial_job_name, flag);
    summary.workflow = non_empty_env("GITHUB_WORKFLOW");
    summary.run_id = args.run_id;
    summary.run_attempt = args.run_attempt;
    summary.head_sha = resolve_head_sha(args.head_sha.as_deref());

    let mut all_cases = Vec::new();
    let mut saw_test_input = false;
    for path in expand_patterns(&args.junit, args.allow_missing)? {
        saw_test_input = true;
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read JUnit file {}", path.display()))?;
        let cases = junit::parse(&raw)
            .with_context(|| format!("failed to parse JUnit XML {}", path.display()))?;
        all_cases.extend(cases);
    }
    for path in expand_patterns(&args.tests, args.allow_missing)? {
        saw_test_input = true;
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read test report {}", path.display()))?;
        let cases = parse_tests(&raw)
            .with_context(|| format!("failed to parse test report {}", path.display()))?;
        all_cases.extend(cases);
    }
    if saw_test_input {
        summary.tests = Some(TestSummary::from_cases(&all_cases));
    }

    let cov_paths = expand_patterns(&args.coverage, args.allow_missing)?;
    if !cov_paths.is_empty() {
        let mut reports = Vec::with_capacity(cov_paths.len());
        for path in cov_paths {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("failed to read coverage file {}", path.display()))?;
            let report = parse_coverage(&raw)
                .with_context(|| format!("failed to parse coverage file {}", path.display()))?;
            reports.push(report);
        }
        summary.coverage = Some(coverage::summarize(&reports));
    }

    if args.job_timing
        && let (Some(repo), Some(run_id), Some(token)) = (
            args.repo.as_deref().filter(|s| !s.is_empty()),
            args.run_id,
            args.github_token.as_deref().filter(|s| !s.is_empty()),
        )
    {
        let runner_name = non_empty_env("RUNNER_NAME");
        let client = GitHubClient::new(&args.api_url, token);
        let lookup = JobLookup {
            runner_name: runner_name.as_deref(),
            job_name: Some(&summary.job_name),
            cache_hit: args.cache_hit,
            now: None,
        };
        match client.fetch_job_timing(repo, run_id, &lookup) {
            Ok(Some(timing)) => {
                if args.job_name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    summary.job_name = timing.name.clone();
                    summary.key = JobSummary::key_for(&summary.job_name, &summary.flag);
                }
                summary.job = Some(timing);
            }
            Ok(None) => warn(&format!(
                "no matching job found in run {run_id} for {:?}",
                summary.job_name
            )),
            Err(err) => warn(&format!("skipping job timing lookup: {err:#}")),
        }
    }

    let json = serde_json::to_string_pretty(&summary)?;
    write_output(args.out.as_deref(), &format!("{json}\n"))?;
    Ok(summary)
}

fn cmd_render(args: &RenderArgs) -> Result<()> {
    let incoming = read_summaries(&args.summary)?;
    let existing = match &args.existing {
        Some(path) => {
            let text = fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            extract_summaries(&text)
        }
        None => Vec::new(),
    };
    let merged = merge_summaries(existing, incoming);
    let repo_url = args.repo_url.clone().or_else(env_repo_url);
    let markdown = render_markdown(&merged, repo_url.as_deref());

    if args.step_summary {
        write_step_summary(&markdown)?;
    }
    write_output(args.out.as_deref(), &markdown)
}

fn cmd_comment(args: &CommentArgs) -> Result<()> {
    let incoming = read_summaries(&args.summary)?;
    let repo_url = Some(format!(
        "{}/{}",
        args.server_url.trim_end_matches('/'),
        args.repo
    ));

    if args.step_summary {
        let local_md = render_markdown(&incoming, repo_url.as_deref());
        write_step_summary(&local_md)?;
    }

    let event_path = non_empty_env("GITHUB_EVENT_PATH");
    let github_ref = non_empty_env("GITHUB_REF");
    let Some(pr_number) = detect_pr_number(args.pr, event_path.as_deref(), github_ref.as_deref())
    else {
        eprintln!("barnacle: not running on a pull request; skipping PR comment");
        return Ok(());
    };

    post_sticky(
        &args.api_url,
        &args.github_token,
        &args.repo,
        pr_number,
        incoming,
        repo_url.as_deref(),
        args.strict_permissions,
    )
}

fn cmd_run(args: &RunArgs) -> Result<()> {
    let summary = cmd_analyze(&args.analyze)?;
    let repo_url = args
        .analyze
        .repo
        .as_deref()
        .map(|repo| format!("{}/{repo}", args.server_url.trim_end_matches('/')));

    if args.step_summary {
        let md = render_markdown(std::slice::from_ref(&summary), repo_url.as_deref());
        write_step_summary(&md)?;
    }

    if args.comment {
        let event_path = non_empty_env("GITHUB_EVENT_PATH");
        let github_ref = non_empty_env("GITHUB_REF");
        if let Some(pr_number) =
            detect_pr_number(args.pr, event_path.as_deref(), github_ref.as_deref())
        {
            match (
                args.analyze.repo.as_deref().filter(|s| !s.is_empty()),
                args.analyze
                    .github_token
                    .as_deref()
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(repo), Some(token)) => {
                    post_sticky(
                        &args.analyze.api_url,
                        token,
                        repo,
                        pr_number,
                        vec![summary.clone()],
                        repo_url.as_deref(),
                        args.strict_permissions,
                    )?;
                }
                _ => warn("PR detected, but GITHUB_REPOSITORY or GITHUB_TOKEN is unset"),
            }
        }
    }

    if args.fail_on_test_failure
        && let Some(tests) = &summary.tests
        && tests.failed > 0
    {
        bail!("{} failed test(s) reported", tests.failed);
    }
    Ok(())
}

fn post_sticky(
    api_url: &str,
    token: &str,
    repo: &str,
    pr_number: u64,
    incoming: Vec<JobSummary>,
    repo_url: Option<&str>,
    strict_permissions: bool,
) -> Result<()> {
    let client = GitHubClient::new(api_url, token);
    match client.upsert_sticky_comment(repo, pr_number, incoming, repo_url)? {
        UpsertOutcome::Created { url } => eprintln!("barnacle: created PR comment {url}"),
        UpsertOutcome::Updated { url } => eprintln!("barnacle: updated PR comment {url}"),
        UpsertOutcome::Forbidden if strict_permissions => {
            bail!(
                "GitHub token lacks permission to comment on PR #{pr_number} (grant `pull-requests: write`)"
            );
        }
        UpsertOutcome::Forbidden => {
            warn(&format!(
                "skipping PR #{pr_number} comment (token lacks `pull-requests: write`, common on fork PRs)"
            ));
        }
    }
    Ok(())
}

fn read_summaries(patterns: &[String]) -> Result<Vec<JobSummary>> {
    let paths = expand_patterns(patterns, false)?;
    if paths.is_empty() {
        bail!("no summary files matched");
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read summary {}", path.display()))?;
        let job: JobSummary = serde_json::from_str(&raw)
            .with_context(|| format!("invalid JobSummary JSON in {}", path.display()))?;
        out.push(job);
    }
    Ok(out)
}

fn expand_patterns(raw_patterns: &[String], allow_missing: bool) -> Result<Vec<PathBuf>> {
    let mut resolved = BTreeSet::new();
    for raw in raw_patterns {
        for pat in raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let literal = PathBuf::from(pat);
            if literal.is_file() {
                resolved.insert(literal);
                continue;
            }
            let mut matched_any = false;
            for entry in glob::glob(pat).with_context(|| format!("invalid glob pattern {pat:?}"))? {
                let path = entry?;
                if path.is_file() {
                    matched_any = true;
                    resolved.insert(path);
                }
            }
            if !matched_any {
                if allow_missing {
                    warn(&format!("pattern {pat:?} matched no files"));
                } else {
                    bail!("pattern {pat:?} matched no files");
                }
            }
        }
    }
    Ok(resolved.into_iter().collect())
}

fn write_output(path: Option<&std::path::Path>, contents: &str) -> Result<()> {
    match path {
        Some(path) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, contents).with_context(|| format!("failed to write {}", path.display()))
        }
        None => {
            print!("{contents}");
            Ok(())
        }
    }
}

fn resolve_head_sha(explicit: Option<&str>) -> Option<String> {
    if let Some(sha) = explicit.filter(|s| !s.trim().is_empty()) {
        return Some(sha.trim().to_owned());
    }
    if let Some(event_path) = non_empty_env("GITHUB_EVENT_PATH")
        && let Ok(contents) = fs::read_to_string(event_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&contents)
        && let Some(sha) = val
            .pointer("/pull_request/head/sha")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return Some(sha.to_owned());
    }
    non_empty_env("GITHUB_SHA")
}

fn env_repo_url() -> Option<String> {
    let server =
        non_empty_env("GITHUB_SERVER_URL").unwrap_or_else(|| "https://github.com".to_owned());
    let repo = non_empty_env("GITHUB_REPOSITORY")?;
    Some(format!("{}/{repo}", server.trim_end_matches('/')))
}

fn write_step_summary(markdown: &str) -> Result<()> {
    let Some(path) = non_empty_env("GITHUB_STEP_SUMMARY") else {
        return Ok(());
    };
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open GITHUB_STEP_SUMMARY at {path}"))?;
    writeln!(file, "{markdown}")?;
    Ok(())
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn warn(msg: &str) {
    if non_empty_env("GITHUB_ACTIONS").is_some() {
        eprintln!("::warning::barnacle: {msg}");
    } else {
        eprintln!("barnacle: warning: {msg}");
    }
}
