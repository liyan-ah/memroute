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
    pub(crate) domain: Vec<DomainConfig>,
}

pub(crate) fn default_index_dir() -> String {
    INDEX_DIR.to_owned()
}

pub(crate) fn default_manifest_path() -> String {
    MANIFEST_PATH.to_owned()
}

#[derive(Debug, Deserialize, Clone)]
pub(crate) struct DomainConfig {
    pub(crate) name: String,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) enabled: bool,
    #[serde(default = "default_preferd_memory_count")]
    pub(crate) preferd_memory_count: usize,
    /// Index path patterns relative to the domain root, evaluated as an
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

/// Locate the workspace root by walking up from `start` and returning the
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
    if config.domain.is_empty() {
        bail!("memroute.toml must declare at least one [[domain]] entry");
    }
    let mut names = HashSet::new();
    for domain in &config.domain {
        if domain.name.trim().is_empty() || domain.path.trim().is_empty() {
            bail!("domain name and path must not be empty");
        }
        if !names.insert(domain.name.clone()) {
            bail!("duplicate domain name `{}`", domain.name);
        }
        let domain_root = root.join(&domain.path);
        if !domain_root.is_dir() {
            bail!(
                "domain `{}` path is not a directory: {}",
                domain.name,
                domain_root.display()
            );
        }
    }
    Ok(config)
}

pub(crate) fn enabled_domains(config: &Config) -> impl Iterator<Item = &DomainConfig> {
    config.domain.iter().filter(|domain| domain.enabled)
}

pub(crate) fn domain_for_path<'a>(
    root: &Path,
    config: &'a Config,
    path: &Path,
) -> Result<&'a DomainConfig> {
    enabled_domains(config)
        .find(|domain| path.starts_with(root.join(&domain.path)))
        .context("source is not under an enabled domain")
}

pub(crate) fn require_domain<'a>(config: &'a Config, name: &str) -> Result<&'a DomainConfig> {
    enabled_domains(config)
        .find(|domain| domain.name == name)
        .with_context(|| {
            let available = enabled_domains(config)
                .map(|domain| domain.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("unknown or disabled domain `{name}`; available domains: {available}")
        })
}

/// Resolve the domain for a command. A non-empty `name` is validated as an
/// enabled domain; an empty `name` (the `--domain` default) is inferred from
/// the process working directory by matching the configured domain paths.
///
/// Inference failure is a **caller input error**, reported as the structured
/// `missing_domain` payload (not `internal_error`): MCP callers must pass an
/// explicit `domain` because the server process cwd is not inside any domain.
pub(crate) fn resolve_domain<'a>(
    root: &Path,
    config: &'a Config,
    name: &str,
) -> Result<&'a DomainConfig> {
    if !name.is_empty() {
        return require_domain(config, name);
    }
    let cwd = std::env::current_dir().context("read current working directory")?;
    match domain_for_path(root, config, &cwd) {
        Ok(domain) => Ok(domain),
        Err(inner) => Err(crate::error::fail(
            "missing_domain",
            format!(
                "no --domain given and the current directory is not inside an enabled domain; \
                 pass --domain <name> (see `memroute status`). {inner}"
            ),
        ))?,
    }
}

pub(crate) fn split_domain_path(config: &Config, requested: &str) -> (Option<String>, String) {
    for domain in enabled_domains(config) {
        let prefix = format!("{}/", domain.name);
        if let Some(path) = requested.strip_prefix(&prefix) {
            return (Some(domain.name.clone()), path.to_owned());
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

    /// A nested workspace wins over an outer one, like a nested git repository.
    #[test]
    fn discover_root_nearest_match_wins() {
        let tmp = TempDir::new().unwrap();
        let outer = fs::canonicalize(tmp.path()).unwrap();
        fs::write(outer.join(CONFIG_FILE), "").unwrap();
        let inner = outer.join("team/workspace");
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

    fn config_with_domain() -> (TempDir, PathBuf, Config) {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("demo")).unwrap();
        fs::write(
            root.join(CONFIG_FILE),
            "[[domain]]\nname = \"demo\"\npath = \"demo\"\nenabled = true\n",
        )
        .unwrap();
        let config = load_config(&root).unwrap();
        (tmp, root, config)
    }

    #[test]
    fn resolve_domain_accepts_explicit_name() {
        let (_tmp, root, config) = config_with_domain();
        assert_eq!(resolve_domain(&root, &config, "demo").unwrap().name, "demo");
    }

    #[test]
    fn resolve_domain_rejects_unknown_explicit_name() {
        let (_tmp, root, config) = config_with_domain();
        assert!(resolve_domain(&root, &config, "nope").is_err());
    }

    /// An empty `--domain` infers from the working directory; the test process
    /// runs from the repository, which is outside the temporary workspace.
    #[test]
    fn resolve_domain_empty_without_matching_cwd_errors() {
        let (_tmp, root, config) = config_with_domain();
        let error = resolve_domain(&root, &config, "").unwrap_err().to_string();
        assert!(error.contains("not inside an enabled domain"), "{error}");
        assert!(error.contains("--domain"), "{error}");
    }
}
