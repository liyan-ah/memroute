use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use policy_kernel::constants::{AGENTS_FILE, MEMORY_DIR, PLANS_DIR, REFERENCE_DIR, TASKS_DIR};
use serde::Deserialize;

pub(crate) const CONFIG_FILE: &str = "memroute.toml";

pub(crate) const INDEX_DIR: &str = ".memroute/index";

pub(crate) const MANIFEST_PATH: &str = ".memroute/manifest.json";

pub(crate) const EVENT_LOG_PATH: &str = ".memroute/events.jsonl";

/// Dictionaries live outside the index directory: index rebuilds replace the
/// whole index tree, so entries stored inside it would be destroyed.
pub(crate) const VOCAB_DIR: &str = ".memroute/vocab";

/// Agent task sessions (`.memroute/sessions/<id>.json`).
pub(crate) const SESSIONS_DIR: &str = ".memroute/sessions";

pub(crate) const PREFERD_MEMORY_COUNT: usize = 30;

#[derive(Debug, Deserialize)]
pub(crate) struct Config {
    #[serde(default = "default_index_dir")]
    pub(crate) index_dir: String,
    #[serde(default = "default_manifest_path")]
    pub(crate) manifest_path: String,
    #[serde(default)]
    pub(crate) ignore_paths: Vec<String>,
    #[serde(default)]
    pub(crate) workspace: Vec<WorkspaceConfig>,
}

pub(crate) fn default_index_dir() -> String {
    INDEX_DIR.to_owned()
}

pub(crate) fn default_manifest_path() -> String {
    MANIFEST_PATH.to_owned()
}

#[derive(Debug, Deserialize, Clone)]
pub(crate) struct WorkspaceConfig {
    pub(crate) name: String,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) enabled: bool,
    #[serde(default = "default_preferd_memory_count")]
    pub(crate) preferd_memory_count: usize,
    /// Index path patterns relative to the workspace root, evaluated as an
    /// allow list followed by a deny list: a file must match at least one plain
    /// pattern and no `!`-prefixed pattern. Patterns containing glob characters
    /// are matched per file; plain entries match the path itself or any
    /// descendant. `ignore_paths` then removes sub-paths. Defaults cover
    /// AGENTS.md + memory/ + tasks/ + plans/ + reference/.
    #[serde(default = "default_index_patterns")]
    pub(crate) index_patterns: Vec<String>,
}

pub(crate) const fn default_preferd_memory_count() -> usize {
    PREFERD_MEMORY_COUNT
}

pub(crate) fn default_index_patterns() -> Vec<String> {
    vec![
        AGENTS_FILE.to_owned(),
        MEMORY_DIR.to_owned(),
        TASKS_DIR.to_owned(),
        PLANS_DIR.to_owned(),
        REFERENCE_DIR.to_owned(),
    ]
}

pub(crate) fn canonical_or_original(path: PathBuf) -> Result<PathBuf> {
    if !path.exists() {
        bail!("workspace root does not exist: {}", path.display());
    }
    Ok(fs::canonicalize(&path).unwrap_or(path))
}

/// Locate the collection root by walking up from `start` and returning the
/// nearest ancestor directory that contains a `memroute.toml`. This mirrors
/// git's discovery of `.git` from any subdirectory; a `--root` flag overrides it.
pub(crate) fn discover_root(start: &Path) -> Option<PathBuf> {
    let mut dir = fs::canonicalize(start).ok()?;
    loop {
        if dir.join(CONFIG_FILE).is_file() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

pub(crate) fn load_config(root: &Path) -> Result<Config> {
    let config_path = root.join(CONFIG_FILE);
    let raw = fs::read_to_string(&config_path)
        .with_context(|| format!("read configuration {}", config_path.display()))?;
    let config: Config = toml::from_str(&raw).context("parse memroute.toml")?;
    if config.workspace.is_empty() {
        bail!("memroute.toml must declare at least one [[workspace]] entry");
    }
    let mut names = HashSet::new();
    for workspace in &config.workspace {
        if workspace.name.trim().is_empty() || workspace.path.trim().is_empty() {
            bail!("workspace name and path must not be empty");
        }
        if !names.insert(workspace.name.clone()) {
            bail!("duplicate workspace name `{}`", workspace.name);
        }
        let workspace_root = root.join(&workspace.path);
        if !workspace_root.is_dir() {
            bail!(
                "workspace `{}` path is not a directory: {}",
                workspace.name,
                workspace_root.display()
            );
        }
    }
    Ok(config)
}

pub(crate) fn enabled_workspaces(config: &Config) -> impl Iterator<Item = &WorkspaceConfig> {
    config
        .workspace
        .iter()
        .filter(|workspace| workspace.enabled)
}

pub(crate) fn workspace_for_path<'a>(
    root: &Path,
    config: &'a Config,
    path: &Path,
) -> Result<&'a WorkspaceConfig> {
    enabled_workspaces(config)
        .find(|workspace| path.starts_with(root.join(&workspace.path)))
        .context("source is not under an enabled workspace")
}

pub(crate) fn require_workspace<'a>(config: &'a Config, name: &str) -> Result<&'a WorkspaceConfig> {
    enabled_workspaces(config)
        .find(|workspace| workspace.name == name)
        .with_context(|| format!("unknown or disabled workspace `{name}`"))
}

pub(crate) fn split_workspace_path(config: &Config, requested: &str) -> (Option<String>, String) {
    for workspace in enabled_workspaces(config) {
        let prefix = format!("{}/", workspace.name);
        if let Some(path) = requested.strip_prefix(&prefix) {
            return (Some(workspace.name.clone()), path.to_owned());
        }
    }
    (None, requested.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Discovery walks up from a nested directory to the nearest `memroute.toml`.
    #[test]
    fn discover_root_finds_nearest_ancestor() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::write(root.join(CONFIG_FILE), "").unwrap();
        let nested = root.join("mke-1.32/tasks/hl-online-ingester");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(discover_root(&nested), Some(root));
    }

    /// A nested collection wins over an outer one, like a nested git repository.
    #[test]
    fn discover_root_nearest_match_wins() {
        let tmp = TempDir::new().unwrap();
        let outer = fs::canonicalize(tmp.path()).unwrap();
        fs::write(outer.join(CONFIG_FILE), "").unwrap();
        let inner = outer.join("team/collection");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join(CONFIG_FILE), "").unwrap();
        assert_eq!(discover_root(&inner), Some(inner));
    }

    #[test]
    fn discover_root_reports_none_without_any_config() {
        let tmp = TempDir::new().unwrap();
        let nested = tmp.path().join("a/b");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(discover_root(&nested), None);
    }
}
