//! `eval`: retrieval regression cases against the current index.
//!
//! A knowledge router is only as good as the cases that pin it down. `eval`
//! reads a case file, runs every query through the same recall pipeline the
//! `route` command uses, and reports whether the expected sections came back.
//!
//! The case file is a JSON array:
//!
//! ```json
//! [
//!   {
//!     "query": "catalog-v3 资源组 切换",
//!     "domain": "influxdb",
//!     "limit": 5,
//!     "expect": ["influxdb/memory/resource-group-operations.md#事实"]
//!   }
//! ]
//! ```
//!
//! An expectation without `#` matches any section of that document; with `#`
//! it matches that section only. The command exits with code 2 when a case
//! misses, so a regression can gate a change.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    cli::{EvalArgs, ExcerptMode, Risk},
    commands::route::{RouteOutput, route_output},
    config::Config,
    util::print_output,
};

/// One retrieval case.
#[derive(Debug, Deserialize)]
struct EvalCase {
    /// Query text, as it would be passed to `route`.
    query: String,
    /// Domain to search; omitted means every enabled domain.
    #[serde(default)]
    domain: Option<String>,
    /// Candidate limit for this case.
    #[serde(default)]
    limit: Option<usize>,
    /// Sections (or documents) that must come back.
    #[serde(default)]
    expect: Vec<String>,
}

/// Result of one case.
#[derive(Debug, Serialize)]
struct EvalCaseResult {
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain: Option<String>,
    passed: bool,
    expected: Vec<String>,
    missing: Vec<String>,
    /// The sections the route returned, best first.
    hits: Vec<String>,
    /// One-based rank of the first returned section that met the expectation.
    #[serde(skip_serializing_if = "Option::is_none")]
    first_hit_rank: Option<usize>,
}

/// Result of the whole run.
#[derive(Debug, Serialize)]
struct EvalOutput {
    cases: usize,
    passed: usize,
    failed: usize,
    hit_rate_percent: f64,
    results: Vec<EvalCaseResult>,
    note: String,
}

/// Read the case file.
fn read_cases(path: &Path) -> Result<Vec<EvalCase>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read evaluation cases {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| {
        format!(
            "parse evaluation cases {}: expected a JSON array of \
             {{\"query\": ..., \"expect\": [...]}} objects",
            path.display()
        )
    })
}

/// The section identifiers a route returned.
fn hits_of(output: &RouteOutput) -> Vec<String> {
    output
        .l1_context
        .iter()
        .chain(output.l2_context.iter())
        .chain(output.refs.iter())
        .map(|candidate| {
            format!(
                "{}/{}#{}",
                candidate.domain, candidate.path, candidate.heading_path
            )
        })
        .collect()
}

/// Whether an expectation is satisfied by one returned section.
///
/// An expectation without `#` matches any section of that document; with `#`
/// it matches that section only.
fn expectation_met(expectation: &str, hit: &str) -> bool {
    let expected_document = expectation
        .split_once('#')
        .map_or(expectation, |(document, _)| document);
    let hit_document = hit.split_once('#').map_or(hit, |(document, _)| document);
    if expected_document != hit_document {
        return false;
    }
    match expectation.split_once('#') {
        None => true,
        Some((_, section)) => hit
            .split_once('#')
            .is_some_and(|(_, hit_section)| hit_section == section),
    }
}

/// Run the evaluation cases and print the report.
///
/// # Errors
///
/// Returns an error when the case file cannot be read or parsed, or when the
/// index is missing.
pub(crate) fn eval_command(root: &Path, config: &Config, args: &EvalArgs) -> Result<()> {
    let cases = read_cases(&args.cases)?;
    let mut results = Vec::new();
    let mut passed = 0usize;
    for case in &cases {
        let limit = case.limit.unwrap_or(5).clamp(1, 64);
        let route_args = crate::cli::RouteArgs {
            query: vec![case.query.clone()],
            domain: case.domain.iter().cloned().collect(),
            intent: None,
            task_id: None,
            entities: Vec::new(),
            environment: None,
            risk: Risk::Normal,
            lookup: limit <= 8 && case.limit.is_none(),
            session: None,
            excerpt: ExcerptMode::None,
            limit,
        };
        let output = route_output(root, config, &route_args, None)?;
        let hits = hits_of(&output);
        let missing = case
            .expect
            .iter()
            .filter(|expectation| !hits.iter().any(|hit| expectation_met(expectation, hit)))
            .cloned()
            .collect::<Vec<_>>();
        let first_hit_rank = case
            .expect
            .iter()
            .enumerate()
            .find_map(|(position, expectation)| {
                hits.iter()
                    .position(|hit| expectation_met(expectation, hit))
                    .map(|rank| (position, rank + 1))
            });
        let first_hit_rank = first_hit_rank.map(|(_, rank)| rank);
        let ok = missing.is_empty();
        if ok {
            passed += 1;
        }
        results.push(EvalCaseResult {
            query: case.query.clone(),
            domain: case.domain.clone(),
            passed: ok,
            expected: case.expect.clone(),
            missing,
            hits,
            first_hit_rank,
        });
    }
    let cases_run = results.len();
    let failed = cases_run - passed;
    let hit_rate = if cases_run == 0 {
        0.0
    } else {
        f64::from(u32::try_from(passed).unwrap_or(u32::MAX)) * 100.0
            / f64::from(u32::try_from(cases_run).unwrap_or(u32::MAX))
    };
    print_output(&EvalOutput {
        cases: cases_run,
        passed,
        failed,
        hit_rate_percent: hit_rate,
        results,
        note: "Retrieval cases are advisory: a miss means the expected section did not come back, \
               not that the knowledge is wrong."
            .to_owned(),
    })?;
    if failed > 0 {
        std::process::exit(2);
    }
    Ok(())
}
