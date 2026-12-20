use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use policy_kernel::constants::PLANS_DIR;
use serde::{Deserialize, Serialize};

use crate::{
    cli::{PlanArgs, PlanCommand},
    config::{Config, INDEX_DIR, require_workspace},
    dependency::{
        DependencyOutput, dependency_output, parse_declarations, parse_target, resolve_target,
    },
    util::{content_hash, epoch_seconds, print_output},
};

/// Snapshot of a plan's declared dependencies, kept outside the knowledge tree.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct PlanState {
    #[serde(default)]
    scenario: String,
    #[serde(default)]
    last_verified: Option<u64>,
    #[serde(default)]
    dependencies: Vec<StateDependency>,
    #[serde(default)]
    rebinds: Vec<RebindRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StateDependency {
    target: String,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RebindRecord {
    target: String,
    old_sha256: Option<String>,
    new_sha256: String,
    reason: String,
    at: u64,
}

impl PlanState {
    fn path(root: &Path, workspace: &str, scenario: &str) -> PathBuf {
        root.join(INDEX_DIR)
            .join("plan-state")
            .join(workspace)
            .join(format!("{scenario}.json"))
    }

    pub(crate) fn expected_sha256(&self, target: &str) -> Option<String> {
        self.dependencies
            .iter()
            .find(|dependency| dependency.target == target)
            .map(|dependency| dependency.sha256.clone())
    }
}

pub(crate) fn load_plan_state(root: &Path, workspace: &str, scenario: &str) -> Option<PlanState> {
    let path = PlanState::path(root, workspace, scenario);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(crate) fn save_plan_state(
    root: &Path,
    workspace: &str,
    scenario: &str,
    state: &PlanState,
) -> Result<()> {
    let path = PlanState::path(root, workspace, scenario);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&path, serde_json::to_string_pretty(state)?)
        .with_context(|| format!("write plan state {}", path.display()))
}

/// Remove the plan-state snapshot and its rebind history for a deleted plan.
/// A missing snapshot is not an error; an empty workspace directory is
/// removed as well.
pub(crate) fn delete_plan_state(root: &Path, workspace: &str, scenario: &str) -> Result<bool> {
    let path = PlanState::path(root, workspace, scenario);
    let history = path.with_extension("rebinds.json");
    let mut removed = false;
    for candidate in [&path, &history] {
        if candidate.is_file() {
            fs::remove_file(candidate)
                .with_context(|| format!("remove plan state {}", candidate.display()))?;
            removed = true;
        }
    }
    if let Some(parent) = path.parent()
        && parent.is_dir()
        && fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
    {
        let _ = fs::remove_dir(parent);
    }
    Ok(removed)
}

/// Evaluate a plan's declared dependencies (in-memory content or the file on
/// disk) without printing or recording events. Used by `update plan` after a
/// dependency change and by `plan check`.
#[derive(Debug, Serialize)]
pub(crate) struct PlanCheckSummary {
    pub(crate) status: String,
    pub(crate) dependencies: Vec<DependencyOutput>,
}

pub(crate) fn check_plan_dependencies(
    root: &Path,
    config: &Config,
    workspace: &str,
    scenario: &str,
    content: &str,
) -> Result<PlanCheckSummary> {
    let workspace_config = require_workspace(config, workspace)?;
    let workspace_root = root.join(&workspace_config.path);
    let declarations = parse_declarations(content);
    let state = load_plan_state(root, workspace, scenario).unwrap_or_default();
    let mut dependencies = Vec::new();
    for (index, declaration) in declarations.iter().enumerate() {
        let expected = state.expected_sha256(&declaration.target);
        let mut dependency = dependency_output(
            declaration,
            &workspace_root,
            &format!("{PLANS_DIR}/{scenario}/plan.md"),
            expected.as_deref(),
        );
        dependency.rank = index + 1;
        dependencies.push(dependency);
    }
    let invalid = dependencies
        .iter()
        .filter(|dependency| {
            !matches!(
                dependency.status.as_str(),
                "VALID" | "UNDECLARED" | "UNVERIFIED"
            )
        })
        .count();
    Ok(PlanCheckSummary {
        status: if invalid == 0 { "VALID" } else { "INVALID" }.to_owned(),
        dependencies,
    })
}

#[derive(Debug, Serialize)]
pub(crate) struct PlanCheckOutput {
    scenario: String,
    workspace: String,
    status: String,
    dependencies: Vec<DependencyOutput>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PlanRebindOutput {
    scenario: String,
    workspace: String,
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_sha256: Option<String>,
    reason: String,
    status: String,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn plan_command(root: &Path, config: &Config, args: PlanArgs) -> Result<()> {
    match args.command {
        PlanCommand::Check {
            scenario,
            workspace,
        } => {
            let workspace_config = require_workspace(config, &workspace)?;
            let workspace_root = root.join(&workspace_config.path);
            let plan_path = workspace_root
                .join(PLANS_DIR)
                .join(&scenario)
                .join("plan.md");
            let content = fs::read_to_string(&plan_path)
                .with_context(|| format!("read plan {}", plan_path.display()))?;
            let summary = check_plan_dependencies(root, config, &workspace, &scenario, &content)?;
            let dependencies = summary.dependencies;
            let invalid = dependencies
                .iter()
                .filter(|dependency| {
                    !matches!(
                        dependency.status.as_str(),
                        "VALID" | "UNDECLARED" | "UNVERIFIED"
                    )
                })
                .count();
            let output = PlanCheckOutput {
                scenario,
                workspace: workspace.clone(),
                status: if invalid == 0 { "VALID" } else { "INVALID" }.to_owned(),
                dependencies,
            };
            print_output(&output)?;
            if invalid > 0 {
                Write::flush(&mut std::io::stdout())?;
                std::process::exit(2);
            }
            Ok(())
        }
        PlanCommand::Rebind {
            scenario,
            workspace,
            dep,
            to,
            reason,
        } => {
            let workspace_config = require_workspace(config, &workspace)?;
            let workspace_root = root.join(&workspace_config.path);
            let plan_path = workspace_root
                .join(PLANS_DIR)
                .join(&scenario)
                .join("plan.md");
            let content = fs::read_to_string(&plan_path)
                .with_context(|| format!("read plan {}", plan_path.display()))?;
            let declarations = parse_declarations(&content);
            let target = match dep.parse::<usize>().ok().filter(|index| *index >= 1) {
                Some(index) if index <= declarations.len() => {
                    declarations[index - 1].target.clone()
                }
                _ => parse_target(&dep).1,
            };
            let new_target = to.map_or_else(|| target.clone(), |value| parse_target(&value).1);
            let old_sha256 = resolve_target(&workspace_root, &target)
                .body
                .as_ref()
                .map(|body| content_hash(body));
            let new_resolved = resolve_target(&workspace_root, &new_target);
            let new_sha256 = new_resolved.body.as_ref().map(|body| content_hash(body));
            let mut state = load_plan_state(root, &workspace, &scenario).unwrap_or_default();
            state.scenario.clone_from(&scenario);
            state.last_verified = Some(epoch_seconds());
            state
                .dependencies
                .retain(|dependency| dependency.target != target);
            if let Some(hash) = new_sha256.clone() {
                state.dependencies.push(StateDependency {
                    target: new_target.clone(),
                    sha256: hash,
                });
            }
            let reason = reason.unwrap_or_else(|| "rebind".to_owned());
            state.rebinds.push(RebindRecord {
                target: new_target.clone(),
                old_sha256: old_sha256.clone(),
                new_sha256: new_sha256.clone().unwrap_or_default(),
                reason: reason.clone(),
                at: epoch_seconds(),
            });
            save_plan_state(root, &workspace, &scenario, &state)?;
            let output = PlanRebindOutput {
                scenario,
                workspace,
                target: new_target,
                old_sha256,
                new_sha256,
                reason,
                status: "REBOUND".to_owned(),
            };
            print_output(&output)
        }
    }
}
