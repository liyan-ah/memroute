//! The link graph of a workspace.
//!
//! Knowledge files point at each other in two ways, and `MemRoute` reads both:
//!
//! - a **declared dependency** in the `## 依赖` section ("this plan depends
//!   on that memory file"), which is an explicit, governed edge;
//! - a **mentioned path** in the body (`` `memory/topic.md` ``), which is an
//!   informal but dense edge.
//!
//! The graph turns those edges into two things a keyword index cannot provide:
//!
//! - a **citation count** per document, used as a ranking signal (knowledge
//!   many other documents point at is more load-bearing);
//! - the **edges** themselves, used by the recall pipeline to reach the
//!   documents a candidate points at, and the documents that point at it.
//!
//! The graph is derived data: it is rebuilt by `memroute index` and can be
//! deleted at any time.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use policy_kernel::path::{normalize_reference_path, relative_path};
use serde::{Deserialize, Serialize};

use crate::{
    config::{Config, domain_for_path},
    dependency::parse_declarations,
    source::extract_markdown_paths,
};

/// The edges of a workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct LinkGraph {
    /// Number of declared dependencies that point at each document.
    #[serde(default)]
    pub(crate) citations: BTreeMap<String, usize>,
    /// Documents whose `## 依赖` section points at each document.
    #[serde(default)]
    pub(crate) cited_by: BTreeMap<String, Vec<String>>,
    /// Documents each document declares a dependency on.
    #[serde(default)]
    pub(crate) depends_on: BTreeMap<String, Vec<String>>,
    /// Number of documents that mention each document.
    #[serde(default)]
    pub(crate) mentions: BTreeMap<String, usize>,
    /// Documents that mention each document.
    #[serde(default)]
    pub(crate) mentioned_by: BTreeMap<String, Vec<String>>,
    /// Documents each document mentions.
    #[serde(default)]
    pub(crate) mentions_of: BTreeMap<String, Vec<String>>,
}

impl LinkGraph {
    /// Number of declared dependencies that point at a document.
    pub(crate) fn citation_count(&self, document: &str) -> usize {
        self.citations.get(document).copied().unwrap_or_default()
    }

    /// Documents that declare a dependency on a document.
    pub(crate) fn citers_of(&self, document: &str) -> &[String] {
        self.cited_by.get(document).map_or(&[][..], Vec::as_slice)
    }

    /// Documents a document declares a dependency on.
    pub(crate) fn dependencies_of(&self, document: &str) -> &[String] {
        self.depends_on.get(document).map_or(&[][..], Vec::as_slice)
    }

    /// Documents that mention a document.
    pub(crate) fn mentioned_by(&self, document: &str) -> &[String] {
        self.mentioned_by
            .get(document)
            .map_or(&[][..], Vec::as_slice)
    }

    /// Documents a document mentions.
    pub(crate) fn mentions_of(&self, document: &str) -> &[String] {
        self.mentions_of
            .get(document)
            .map_or(&[][..], Vec::as_slice)
    }
}

/// Key of a document in the graph: `<domain>/<domain-relative path>`.
pub(crate) fn document_key(domain: &str, relative_path: &str) -> String {
    format!("{domain}/{relative_path}")
}

/// Build the link graph from the dependency declarations and path mentions of
/// every source.
pub(crate) fn build(root: &Path, config: &Config, sources: &[PathBuf]) -> LinkGraph {
    let mut graph = LinkGraph::default();
    for source in sources {
        let Ok(domain) = domain_for_path(root, config, source) else {
            continue;
        };
        let domain_root = root.join(&domain.path);
        let relative = relative_path(&domain_root, source).unwrap_or_default();
        let content = fs::read_to_string(source).unwrap_or_default();
        let declaring = document_key(&domain.name, &relative);

        for declaration in parse_declarations(&content) {
            let target_path = declaration
                .target
                .split_once('#')
                .map_or(declaration.target.as_str(), |(path, _)| path);
            let target = normalize_reference_path(target_path);
            if target.is_empty() || !domain_root.join(&target).is_file() {
                continue;
            }
            let key = document_key(&domain.name, &target);
            *graph.citations.entry(key.clone()).or_insert(0) += 1;
            graph
                .cited_by
                .entry(key.clone())
                .or_default()
                .push(declaring.clone());
            graph
                .depends_on
                .entry(declaring.clone())
                .or_default()
                .push(key);
        }

        for path in extract_markdown_paths(&content) {
            let target = normalize_reference_path(&path);
            if target.is_empty() || !domain_root.join(&target).is_file() {
                continue;
            }
            let key = document_key(&domain.name, &target);
            *graph.mentions.entry(key.clone()).or_insert(0) += 1;
            graph
                .mentioned_by
                .entry(key.clone())
                .or_default()
                .push(declaring.clone());
            graph
                .mentions_of
                .entry(declaring.clone())
                .or_default()
                .push(key);
        }
    }
    for edges in graph.cited_by.values_mut() {
        edges.sort();
        edges.dedup();
    }
    for edges in graph.depends_on.values_mut() {
        edges.sort();
        edges.dedup();
    }
    for edges in graph.mentioned_by.values_mut() {
        edges.sort();
        edges.dedup();
    }
    for edges in graph.mentions_of.values_mut() {
        edges.sort();
        edges.dedup();
    }
    graph
}

/// Read the link graph; a missing file is an empty graph.
pub(crate) fn read(path: &Path) -> LinkGraph {
    let Ok(raw) = fs::read_to_string(path) else {
        return LinkGraph::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Write the link graph.
pub(crate) fn write(path: &Path, graph: &LinkGraph) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let raw = serde_json::to_string_pretty(graph)?;
    fs::write(path, format!("{raw}\n")).with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn workspace() -> (TempDir, PathBuf, Config) {
        let temp = TempDir::new().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir_all(root.join("demo/memory")).unwrap();
        fs::create_dir_all(root.join("demo/tasks/t1")).unwrap();
        fs::write(
            root.join("memroute.toml"),
            "[[domain]]\nname = \"demo\"\npath = \"demo\"\nenabled = true\n",
        )
        .unwrap();
        let config = crate::config::load_config(&root).unwrap();
        (temp, root, config)
    }

    #[test]
    fn declarations_become_edges_and_counts() {
        let (_temp, root, config) = workspace();
        fs::write(root.join("demo/memory/a.md"), "# A\n\n## 事实\n\nx\n").unwrap();
        fs::write(
            root.join("demo/tasks/t1/task.md"),
            "# T\n\n## 依赖\n\n- `L1:memory/a.md#事实` — 用途：x\n\n## 目标\n\ny\n",
        )
        .unwrap();
        let sources = vec![
            root.join("demo/memory/a.md"),
            root.join("demo/tasks/t1/task.md"),
        ];
        let graph = build(&root, &config, &sources);
        assert_eq!(graph.citation_count("demo/memory/a.md"), 1);
        assert_eq!(
            graph.citers_of("demo/memory/a.md"),
            ["demo/tasks/t1/task.md"]
        );
        assert_eq!(
            graph.dependencies_of("demo/tasks/t1/task.md"),
            ["demo/memory/a.md"]
        );
    }

    #[test]
    fn mentioned_paths_become_mention_edges() {
        let (_temp, root, config) = workspace();
        fs::write(root.join("demo/memory/a.md"), "# A\n\n## 事实\n\nx\n").unwrap();
        fs::write(
            root.join("demo/memory/b.md"),
            "# B\n\n## 事实\n\n见 `memory/a.md` 的结论。\n",
        )
        .unwrap();
        let sources = vec![root.join("demo/memory/a.md"), root.join("demo/memory/b.md")];
        let graph = build(&root, &config, &sources);
        assert_eq!(graph.mentions.get("demo/memory/a.md"), Some(&1));
        assert_eq!(graph.mentioned_by("demo/memory/a.md"), ["demo/memory/b.md"]);
        assert_eq!(graph.mentions_of("demo/memory/b.md"), ["demo/memory/a.md"]);
    }

    #[test]
    fn missing_targets_are_not_counted() {
        let (_temp, root, config) = workspace();
        fs::write(
            root.join("demo/tasks/t1/task.md"),
            "# T\n\n## 依赖\n\n- `L1:memory/missing.md` — 用途：x\n",
        )
        .unwrap();
        let sources = vec![root.join("demo/tasks/t1/task.md")];
        let graph = build(&root, &config, &sources);
        assert!(graph.citations.is_empty());
    }

    #[test]
    fn round_trips_through_disk() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("links.json");
        let mut graph = LinkGraph::default();
        graph.citations.insert("demo/memory/a.md".to_owned(), 2);
        write(&path, &graph).unwrap();
        let loaded = read(&path);
        assert_eq!(loaded.citation_count("demo/memory/a.md"), 2);
        assert_eq!(read(&temp.path().join("missing.json")).citations.len(), 0);
    }
}
