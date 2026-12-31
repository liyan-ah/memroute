use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use policy_kernel::{
    constants::{
        AGENTS_FILE, DEPENDENCY_SECTION, KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_ROUTE,
        KIND_RUNBOOK, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE, MEMORY_PREFIX, PLANS_PREFIX,
        REFERENCE_PREFIX, TASKS_PREFIX,
    },
    heading::{heading_path, markdown_headings},
    path::{is_markdown, normalize_reference_path, path_matches_ignore, relative_path},
};
use regex::Regex;
use walkdir::WalkDir;

use crate::{
    config::{Config, enabled_domains},
    manifest::SourceEntry,
    util::content_hash,
};

/// Compiled allow/deny pattern set for one domain.
#[derive(Debug)]
pub(crate) struct IndexPatterns {
    allow: Vec<PatternMatcher>,
    deny: Vec<PatternMatcher>,
}

impl IndexPatterns {
    /// A path is indexable when it matches at least one allow pattern and no
    /// deny pattern; deny entries are subtracted from the allow list.
    fn is_indexed(&self, path: &str) -> bool {
        self.allow.iter().any(|matcher| matcher.is_match(path))
            && !self.deny.iter().any(|matcher| matcher.is_match(path))
    }

    /// Whether an allow pattern can match anything inside a directory.
    ///
    /// A directory that no allow pattern can reach is skipped during the
    /// walk: the allow list then decides both what is indexed and what is
    /// traversed, instead of only what is indexed.
    fn could_contain(&self, directory: &str) -> bool {
        if directory.is_empty() {
            return true;
        }
        self.allow
            .iter()
            .any(|matcher| matcher.could_contain(directory))
    }
}

/// Allow-list matcher for a single index path pattern.
#[derive(Debug)]
pub(crate) struct PatternMatcher {
    regex: Option<Regex>,
    prefix: Option<String>,
}

impl PatternMatcher {
    fn new(pattern: &str) -> Result<Self> {
        let normalized = normalize_reference_path(pattern);
        if normalized.starts_with('/') || normalized.split('/').any(|part| part == "..") {
            bail!("invalid index pattern `{pattern}`: patterns must stay inside the domain");
        }
        let trimmed = normalized.trim_end_matches('/');
        if trimmed.contains(['*', '?']) {
            let source = glob_to_regex(trimmed);
            let regex = Regex::new(&source)
                .with_context(|| format!("invalid index pattern `{pattern}`"))?;
            Ok(Self {
                regex: Some(regex),
                prefix: None,
            })
        } else {
            Ok(Self {
                regex: None,
                prefix: Some(trimmed.to_owned()),
            })
        }
    }

    fn is_match(&self, path: &str) -> bool {
        self.regex.as_ref().map_or_else(
            || {
                self.prefix
                    .as_ref()
                    .is_some_and(|prefix| path == prefix || path.starts_with(&format!("{prefix}/")))
            },
            |regex| regex.is_match(path),
        )
    }

    /// Whether this pattern can match something inside a directory.
    ///
    /// A plain pattern matches the path itself or a descendant, so a
    /// directory is worth walking when the pattern names it, sits below it, or
    /// the directory is a prefix of it. A glob pattern is matched per file, so
    /// every directory below it is kept.
    fn could_contain(&self, directory: &str) -> bool {
        if self.regex.is_some() {
            return true;
        }
        let Some(prefix) = self.prefix.as_ref() else {
            return true;
        };
        let trimmed = prefix.trim_end_matches('/');
        directory == trimmed
            || directory.starts_with(&format!("{trimmed}/"))
            || trimmed.starts_with(&format!("{directory}/"))
    }
}

pub(crate) fn compile_index_patterns(patterns: &[String]) -> Result<IndexPatterns> {
    let mut allow = Vec::new();
    let mut deny = Vec::new();
    for pattern in patterns {
        let (raw, denied) = pattern
            .strip_prefix('!')
            .map_or((pattern.as_str(), false), |rest| (rest, true));
        if raw.trim().is_empty() {
            bail!("invalid index pattern `{pattern}`: empty pattern");
        }
        let matcher = PatternMatcher::new(raw)?;
        if denied {
            deny.push(matcher);
        } else {
            allow.push(matcher);
        }
    }
    Ok(IndexPatterns { allow, deny })
}

/// Convert a glob pattern to an anchored regex. `**` matches across segments,
/// `*` and `?` stay within a segment; literal regex metacharacters are escaped.
pub(crate) fn glob_to_regex(pattern: &str) -> String {
    let mut out = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    let across_segments = out.ends_with('/') && chars.peek() == Some(&'/');
                    if across_segments {
                        chars.next();
                        out.pop();
                        out.push_str("(?:.*/)?");
                    } else {
                        out.push_str(".*");
                    }
                } else {
                    out.push_str("[^/]*");
                }
            }
            '?' => out.push_str("[^/]"),
            _ => {
                if "\\.+()|{}[]^$#".contains(character) {
                    out.push('\\');
                }
                out.push(character);
            }
        }
    }
    out.push('$');
    out
}

#[derive(Clone, Debug)]
pub(crate) struct Chunk {
    pub(crate) domain: String,
    pub(crate) kind: String,
    pub(crate) path: String,
    pub(crate) heading_path: String,
    pub(crate) line_start: u64,
    pub(crate) line_end: u64,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) entities: Vec<String>,
    /// Entity terms matched from the configured dictionary (protected tokens).
    pub(crate) entity_terms: Vec<String>,
    pub(crate) environment: Vec<String>,
    pub(crate) lifecycle: Vec<String>,
    pub(crate) source_urls: Vec<String>,
    pub(crate) verified_at: Option<String>,
    pub(crate) canonical_ref: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct NavigationRow {
    pub(crate) topic: String,
    pub(crate) l2_knowledge: String,
    pub(crate) l3_boundary: String,
    pub(crate) line_start: u64,
    pub(crate) line_end: u64,
}

pub(crate) fn collect_sources(root: &Path, config: &Config) -> Result<Vec<PathBuf>> {
    let ignored = config
        .ignore_paths
        .iter()
        .map(|path| normalize_reference_path(path))
        .collect::<Vec<_>>();
    let mut sources = Vec::new();
    for domain in enabled_domains(config) {
        let domain_root = root.join(&domain.path);
        let patterns = compile_index_patterns(&domain.index_patterns)?;
        for entry in WalkDir::new(&domain_root)
            .into_iter()
            // Prune ignored directories instead of walking them and dropping
            // their files afterwards: a workspace with large task output
            // directories pays for every entry it visits.
            .filter_entry(|entry| {
                if !entry.file_type().is_dir() {
                    return true;
                }
                let relative = relative_path(&domain_root, entry.path()).unwrap_or_default();
                if ignored
                    .iter()
                    .any(|ignored_path| is_ignored_directory(&relative, ignored_path))
                {
                    return false;
                }
                // The allow list also decides what is traversed: a directory no
                // allow pattern can reach holds nothing indexable.
                patterns.could_contain(&relative)
            })
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() || !is_markdown(entry.path()) {
                continue;
            }
            let absolute = entry.path().to_path_buf();
            let relative_root = relative_path(root, &absolute)?;
            let relative_domain = relative_path(&domain_root, &absolute)?;
            if !patterns.is_indexed(&relative_domain) {
                continue;
            }
            if ignored.iter().any(|ignored_path| {
                path_matches_ignore(&relative_root, ignored_path)
                    || path_matches_ignore(&relative_domain, ignored_path)
            }) {
                continue;
            }
            sources.push(absolute);
        }
    }
    sources.sort();
    sources.dedup();
    Ok(sources)
}

/// Whether a directory subtree can be skipped during the walk.
///
/// The rule mirrors [`policy_kernel::path::path_matches_ignore`]: an ignored
/// name matches a directory of that name at any depth, and an ignored path
/// matches the directory itself.
fn is_ignored_directory(directory: &str, ignored: &str) -> bool {
    directory == ignored
        || directory.starts_with(&format!("{ignored}/"))
        || directory.ends_with(&format!("/{ignored}"))
}

/// Whole-file hash and size of every source, keyed by workspace-relative path.
///
/// The section map is not filled here (it needs the chunks); `SourceEntry`
/// entries built by `source_entries` carry it.
/// Hash one source file.
fn hash_source(root: &Path, path: &Path) -> Result<(String, SourceEntry)> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let entry = SourceEntry {
        sha256: content_hash(&String::from_utf8_lossy(&bytes)),
        bytes: bytes.len() as u64,
        sections: BTreeMap::new(),
    };
    Ok((relative_path(root, path)?, entry))
}

/// Whole-file hash and size of every source, keyed by workspace-relative path.
///
/// The cost of this pass is per-file open/read latency, not hashing or
/// bandwidth, so the files are hashed on a few threads: the same bytes are read
/// and the same hashes are produced, only the IO waits overlap.
pub(crate) fn source_hashes(
    root: &Path,
    sources: &[PathBuf],
) -> Result<BTreeMap<String, SourceEntry>> {
    let workers = hashing_workers(sources.len());
    if workers == 1 {
        return sources.iter().map(|path| hash_source(root, path)).collect();
    }
    let chunk = sources.len().div_ceil(workers);
    let mut entries: Vec<(String, SourceEntry)> = Vec::with_capacity(sources.len());
    let mut failure = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for slice in sources.chunks(chunk) {
            handles.push(scope.spawn(move || {
                slice
                    .iter()
                    .map(|path| hash_source(root, path))
                    .collect::<Result<Vec<_>>>()
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(Ok(results)) => entries.extend(results),
                Ok(Err(error)) => failure = Some(error),
                Err(_) => failure = Some(anyhow::anyhow!("source hashing worker panicked")),
            }
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(entries.into_iter().collect())
}

/// Number of threads used to hash the sources.
///
/// The pass is IO-latency bound, so a small pool already pays off; the cap
/// keeps a workspace with thousands of files from opening an unbounded number
/// of file handles at once.
fn hashing_workers(sources: usize) -> usize {
    if sources < 64 {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |parallelism| parallelism.get().clamp(1, 8))
}

/// Section body hashes of one parsed file, keyed by chunk heading path.
pub(crate) fn section_hashes(chunks: &[Chunk]) -> BTreeMap<String, String> {
    let mut sections = BTreeMap::new();
    for chunk in chunks {
        sections.insert(chunk.heading_path.clone(), content_hash(&chunk.body));
    }
    sections
}

pub(crate) fn parse_source(domain: &str, relative_path: &str, path: &Path) -> Result<Vec<Chunk>> {
    if relative_path == AGENTS_FILE {
        parse_agents(domain, relative_path, path)
    } else if relative_path.starts_with(MEMORY_PREFIX) {
        let default_kind = classify_memory_kind(path)?;
        parse_markdown_chunks(domain, &default_kind, relative_path, path)
    } else if relative_path.starts_with(TASKS_PREFIX) {
        parse_markdown_chunks(domain, KIND_TASK_EXPERIENCE, relative_path, path)
    } else if relative_path.starts_with(PLANS_PREFIX) {
        parse_markdown_chunks(domain, KIND_PLAN, relative_path, path)
    } else if relative_path.starts_with(REFERENCE_PREFIX) {
        parse_markdown_chunks(domain, KIND_EXTERNAL_AUTHORITY, relative_path, path)
    } else {
        Ok(Vec::new())
    }
}

pub(crate) fn external_authorities_from_chunks(chunks: &[Chunk]) -> Vec<Chunk> {
    chunks
        .iter()
        .filter(|chunk| chunk.kind != KIND_EXTERNAL_AUTHORITY && !chunk.source_urls.is_empty())
        .map(|chunk| Chunk {
            domain: chunk.domain.clone(),
            kind: KIND_EXTERNAL_AUTHORITY.to_owned(),
            path: chunk.path.clone(),
            heading_path: format!("{} > 权威外部来源", chunk.heading_path),
            line_start: chunk.line_start,
            line_end: chunk.line_end,
            title: format!("{}：权威外部来源", chunk.title),
            body: format!(
                "源章节：{}\n权威外部来源：{}",
                chunk.heading_path,
                chunk.source_urls.join("\n")
            ),
            entities: chunk.entities.clone(),
            entity_terms: chunk.entity_terms.clone(),
            environment: chunk.environment.clone(),
            lifecycle: chunk.lifecycle.clone(),
            source_urls: chunk.source_urls.clone(),
            verified_at: chunk.verified_at.clone(),
            canonical_ref: chunk.canonical_ref.clone(),
        })
        .collect()
}

pub(crate) fn parse_agents(domain: &str, relative_path: &str, path: &Path) -> Result<Vec<Chunk>> {
    let mut chunks = parse_markdown_chunks(domain, KIND_STABLE_FACT, relative_path, path)?;
    let rows = parse_navigation_rows(domain, path)?;
    for row in rows {
        let body = format!(
            "任务主题：{}\n优先加载的 L2 知识：{}\nL3 核验/扩展边界：{}",
            row.topic, row.l2_knowledge, row.l3_boundary
        );
        let entities = extract_entities(&format!(
            "{} {} {}",
            row.topic, row.l2_knowledge, row.l3_boundary
        ));
        let environment = extract_environment(&format!("{} {}", row.topic, row.l3_boundary));
        let lifecycle = extract_lifecycle(&format!("{} {}", row.topic, row.l3_boundary));
        let source_urls = extract_urls(&format!("{} {}", row.l2_knowledge, row.l3_boundary));
        let canonical_ref = format!("{domain}:{relative_path}#知识导航:{}", row.line_start);
        chunks.push(Chunk {
            domain: domain.to_owned(),
            kind: KIND_ROUTE.to_owned(),
            path: relative_path.to_owned(),
            heading_path: "知识导航".to_owned(),
            line_start: row.line_start,
            line_end: row.line_end,
            title: row.topic.clone(),
            body,
            entities: entities.clone(),
            entity_terms: Vec::new(),
            environment: environment.clone(),
            lifecycle: lifecycle.clone(),
            source_urls: source_urls.clone(),
            verified_at: None,
            canonical_ref: Some(canonical_ref.clone()),
        });
        chunks.push(Chunk {
            domain: domain.to_owned(),
            kind: KIND_EXTERNAL_AUTHORITY.to_owned(),
            path: relative_path.to_owned(),
            heading_path: "知识导航 > L3 核验/扩展边界".to_owned(),
            line_start: row.line_start,
            line_end: row.line_end,
            title: format!("{}：L3 权威核验", row.topic),
            body: format!("任务主题：{}\n{}", row.topic, row.l3_boundary),
            entities,
            entity_terms: Vec::new(),
            environment,
            lifecycle,
            source_urls,
            verified_at: None,
            canonical_ref: Some(canonical_ref),
        });
    }
    Ok(chunks)
}

pub(crate) fn parse_navigation_rows(_domain: &str, path: &Path) -> Result<Vec<NavigationRow>> {
    let content = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let lines = content.lines().collect::<Vec<_>>();
    let mut in_navigation = false;
    let mut rows = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            in_navigation = trimmed == "## 知识导航";
            continue;
        }
        if !in_navigation
            || !trimmed.starts_with('|')
            || trimmed.contains("---")
            || trimmed.contains("任务主题")
        {
            continue;
        }
        let cells = trimmed
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect::<Vec<_>>();
        if cells.len() < 3 {
            continue;
        }
        rows.push(NavigationRow {
            topic: cells[0].to_owned(),
            l2_knowledge: cells[1].to_owned(),
            l3_boundary: cells[2].to_owned(),
            line_start: (index + 1) as u64,
            line_end: (index + 1) as u64,
        });
    }
    Ok(rows)
}

pub(crate) fn classify_memory_kind(path: &Path) -> Result<String> {
    let content = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let lower = content.to_lowercase();
    let path_lower = path.to_string_lossy().to_lowercase();
    let runbook_terms = [
        "操作步骤",
        "流程",
        "检查清单",
        "排查",
        "执行前检查",
        "运行规范",
        "迁移",
        "验收",
        "创建",
        "初始化",
        KIND_RUNBOOK,
    ];
    if runbook_terms
        .iter()
        .any(|term| lower.contains(term) || path_lower.contains(term))
    {
        Ok(KIND_RUNBOOK.to_owned())
    } else {
        Ok(KIND_STABLE_FACT.to_owned())
    }
}

pub(crate) fn parse_markdown_chunks(
    domain: &str,
    kind: &str,
    relative_path: &str,
    path: &Path,
) -> Result<Vec<Chunk>> {
    let content = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let lines = content.lines().collect::<Vec<_>>();
    let headings = markdown_headings(&lines);
    let metadata = parse_metadata(&content);
    let title = headings.first().map_or_else(
        || {
            path.file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("untitled")
                .to_owned()
        },
        |heading| heading.title.clone(),
    );

    let mut chunks = Vec::new();
    if headings.is_empty() {
        let body = content.trim().to_owned();
        if !body.is_empty() {
            chunks.push(make_chunk(
                domain,
                kind,
                relative_path,
                title.clone(),
                title,
                1,
                lines.len().max(1) as u64,
                body,
                &metadata,
            ));
        }
        return Ok(chunks);
    }

    for (index, heading) in headings.iter().enumerate() {
        // Dependency declarations are machine-readable metadata, not
        // knowledge content; they are resolved via `dependencies` in route
        // output and must not compete with prose in retrieval.
        if heading.level == 2 && heading.title == DEPENDENCY_SECTION {
            continue;
        }
        let next = headings.get(index + 1);
        let line_end = next
            .map_or(lines.len(), |next_heading| {
                next_heading.line.saturating_sub(1)
            })
            .max(heading.line);
        // Trim trailing blank lines so the chunk body (and its `content_hash`)
        // matches `section::section_body` used by dependency fingerprints and
        // `--expected-hash`.
        let body = lines[heading.line - 1..line_end]
            .join("\n")
            .trim_end()
            .to_owned();
        if body.trim().is_empty() {
            continue;
        }
        let heading_path = heading_path(&headings, index);
        chunks.push(make_chunk(
            domain,
            kind,
            relative_path,
            heading_path,
            heading.title.clone(),
            heading.line as u64,
            line_end as u64,
            body,
            &metadata,
        ));
    }
    Ok(chunks)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_chunk(
    domain: &str,
    kind: &str,
    path: &str,
    heading_path: String,
    title: String,
    line_start: u64,
    line_end: u64,
    body: String,
    metadata: &Metadata,
) -> Chunk {
    let combined = format!("{heading_path}\n{body}");
    Chunk {
        domain: domain.to_owned(),
        kind: kind.to_owned(),
        path: path.to_owned(),
        heading_path,
        line_start,
        line_end,
        title,
        entities: extract_entities(&combined),
        entity_terms: Vec::new(),
        environment: metadata
            .environment
            .clone()
            .into_iter()
            .chain(extract_environment(&combined))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        lifecycle: metadata
            .lifecycle
            .clone()
            .into_iter()
            .chain(extract_lifecycle(&combined))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        source_urls: metadata
            .source_urls
            .clone()
            .into_iter()
            .chain(extract_urls(&combined))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        verified_at: metadata.verified_at.clone(),
        canonical_ref: metadata.canonical_ref.clone(),
        body,
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Metadata {
    pub(crate) environment: Vec<String>,
    pub(crate) lifecycle: Vec<String>,
    pub(crate) source_urls: Vec<String>,
    pub(crate) verified_at: Option<String>,
    pub(crate) canonical_ref: Option<String>,
}

pub(crate) fn parse_metadata(content: &str) -> Metadata {
    let mut metadata = Metadata::default();
    for line in content.lines().take(20) {
        let trimmed = line.trim().trim_start_matches('>').trim();
        if let Some(value) = trimmed.strip_prefix("适用范围：") {
            metadata.environment.extend(extract_environment(value));
        }
        if let Some(value) = trimmed.strip_prefix("最近核验时间：") {
            metadata.verified_at = Some(value.trim().to_owned());
        }
        if let Some(value) = trimmed.strip_prefix("权威来源：") {
            metadata.source_urls.extend(extract_urls(value));
        }
        if let Some(value) = trimmed.strip_prefix("canonical：") {
            metadata.canonical_ref = Some(value.trim().to_owned());
        }
    }
    metadata
}

pub(crate) fn extract_entities(content: &str) -> Vec<String> {
    let mut entities = BTreeSet::new();
    let code = Regex::new(r"`([^`\n]{2,160})`").expect("valid code regex");
    for captures in code.captures_iter(content) {
        let candidate = captures[1].trim();
        if is_entity(candidate) {
            entities.insert(candidate.to_owned());
        }
    }
    let identifier =
        Regex::new(r"\b[A-Za-z][A-Za-z0-9_./:-]{2,}\b").expect("valid identifier regex");
    for captures in identifier.captures_iter(content) {
        let candidate = &captures[0];
        if candidate.contains('_')
            || candidate.contains('-')
            || candidate.contains('/')
            || candidate.contains('.')
            || candidate
                .chars()
                .any(|character| character.is_ascii_digit())
        {
            entities.insert(candidate.to_owned());
        }
    }
    entities.into_iter().take(64).collect()
}

pub(crate) fn is_entity(candidate: &str) -> bool {
    !candidate.contains('\n')
        && candidate.len() <= 160
        && candidate
            .chars()
            .any(|character| character.is_ascii_alphanumeric() || character == '_')
}

pub(crate) fn extract_environment(content: &str) -> Vec<String> {
    let mut environments = BTreeSet::new();
    let lower = content.to_lowercase();
    for known in [
        "生产", "线上", "线下", "online", "offline", "prod", "test", "bjep", "hlep", "hl2ep",
    ] {
        if lower.contains(&known.to_lowercase()) || content.contains(known) {
            environments.insert(known.to_owned());
        }
    }
    let clusters =
        Regex::new(r"\b(?:k8s|catalog-v3|influxdb)-[A-Za-z0-9-]+\b").expect("valid cluster regex");
    for captures in clusters.captures_iter(content) {
        environments.insert(captures[0].to_owned());
    }
    environments.into_iter().collect()
}

pub(crate) fn extract_lifecycle(content: &str) -> Vec<String> {
    let lifecycle_terms = [
        "创建",
        "初始化",
        "上线",
        "下线",
        "迁移",
        "切换",
        "验收",
        "排查",
        "恢复",
        "删除",
        "运行",
        "重构",
        "核验",
    ];
    lifecycle_terms
        .into_iter()
        .filter(|term| content.contains(term))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn extract_urls(content: &str) -> Vec<String> {
    // A concrete host is required so examples such as `http://<VIP>:<PORT>` do not
    // become misleading L3 authority entries.
    let url = Regex::new(r"https?://[A-Za-z0-9][A-Za-z0-9.-]*(?::\d+)?(?:/[^\s)>\]`{}]*)?")
        .expect("valid URL regex");
    url.find_iter(content)
        .map(|match_| {
            match_
                .as_str()
                .trim_end_matches(['.', ',', ';', ':'])
                .to_owned()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) fn extract_markdown_paths(content: &str) -> Vec<String> {
    let path = Regex::new(r"`((?:memory|tasks|plans|reference)/[^`\s]+?\.md)`")
        .expect("valid markdown path regex");
    path.captures_iter(content)
        .map(|captures| normalize_reference_path(&captures[1]))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_index_patterns;
    use policy_kernel::constants::TASKS_DIR;
    use tempfile::TempDir;

    #[test]
    fn headings_exclude_fenced_code() {
        let lines = vec!["# One", "```text", "## Not a heading", "```", "## Two"];
        let headings = markdown_headings(&lines);
        assert_eq!(headings.len(), 2);
        assert_eq!(headings[1].title, "Two");
    }

    #[test]
    fn allow_patterns_decide_what_is_traversed() {
        let patterns = compile_index_patterns(&[
            "AGENTS.md".to_owned(),
            "memory/".to_owned(),
            "tasks/".to_owned(),
        ])
        .unwrap();
        // Directories the allow list can reach are walked.
        assert!(patterns.could_contain("memory"));
        assert!(patterns.could_contain("memory/notes"));
        assert!(patterns.could_contain("tasks/2026"));
        // A directory no allow pattern can reach is skipped.
        assert!(!patterns.could_contain("scripts"));
        assert!(!patterns.could_contain("scripts/tools"));
        assert!(!patterns.could_contain("memory-backup"));
        // The domain root itself is always walked.
        assert!(patterns.could_contain(""));
    }

    #[test]
    fn glob_patterns_keep_every_directory_below_them() {
        let patterns = compile_index_patterns(&["tasks/*/notes.md".to_owned()]).unwrap();
        assert!(patterns.could_contain("scripts"));
    }

    #[test]
    fn ignored_directory_names_match_at_any_depth() {
        assert!(is_ignored_directory("tasks/2026/runs", "runs"));
        assert!(is_ignored_directory("runs", "runs"));
        assert!(is_ignored_directory("memory/data", "data"));
        assert!(!is_ignored_directory("memory/runsome", "runs"));
    }

    #[test]
    fn chunking_preserves_heading_path_and_line_range() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("knowledge.md");
        fs::write(&path, "# Root\nintro\n## Child\nbody\n### Leaf\nleaf\n").unwrap();
        let chunks =
            parse_markdown_chunks("demo", KIND_STABLE_FACT, "memory/knowledge.md", &path).unwrap();
        let child = chunks.iter().find(|chunk| chunk.title == "Child").unwrap();
        assert_eq!(child.heading_path, "Root > Child");
        assert_eq!(child.line_start, 3);
        assert_eq!(child.line_end, 4);
    }

    #[test]
    fn dependency_section_is_not_indexed_and_bodies_are_trimmed() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("task.md");
        fs::write(
            &path,
            "# T\n\n## 依赖\n\n- `L1:memory/a.md#事实` — 用途：x\n\n## 目标\n\n- 验证\n\n## 已加载知识\n",
        )
        .unwrap();
        let chunks =
            parse_markdown_chunks("demo", KIND_TASK_EXPERIENCE, "tasks/t/task.md", &path).unwrap();
        assert!(chunks.iter().all(|chunk| chunk.title != DEPENDENCY_SECTION));
        let goal = chunks.iter().find(|chunk| chunk.title == "目标").unwrap();
        assert_eq!(goal.body, "## 目标\n\n- 验证");
        assert_eq!(goal.body, goal.body.trim_end());
    }

    #[test]
    fn index_patterns_apply_allow_then_deny() {
        let patterns = compile_index_patterns(&[
            AGENTS_FILE.to_owned(),
            TASKS_DIR.to_owned(),
            "!tasks/scratch/".to_owned(),
        ])
        .unwrap();
        assert!(patterns.is_indexed(AGENTS_FILE));
        assert!(patterns.is_indexed("tasks/real/task.md"));
        assert!(!patterns.is_indexed("tasks/scratch/draft.md"));
        assert!(!patterns.is_indexed("memory/stable.md"));
    }

    #[test]
    fn index_patterns_reject_empty_entries() {
        let error = compile_index_patterns(&["!".to_owned()]).unwrap_err();
        assert!(error.to_string().contains("empty pattern"), "{error}");
    }

    #[test]
    fn default_index_patterns_cover_all_layers() {
        let patterns = compile_index_patterns(&default_index_patterns()).unwrap();
        assert!(patterns.is_indexed(AGENTS_FILE));
        assert!(patterns.is_indexed("memory/stable.md"));
        assert!(patterns.is_indexed("tasks/job/task.md"));
        assert!(patterns.is_indexed("plans/scenario/plan.md"));
        assert!(patterns.is_indexed("reference/sources.md"));
        assert!(!patterns.is_indexed("scripts/job/run.sh"));
    }

    #[test]
    fn navigation_parser_reads_table_rows_only() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(AGENTS_FILE);
        fs::write(
            &path,
            "# Rules\n## 知识导航\n| 任务主题 | 优先加载的 L2 知识 | L3 核验/扩展边界 |\n|---|---|---|\n| Topic | `memory/topic.md` | https://example.test |\n### Other\n| ignored | no | no |\n",
        )
        .unwrap();
        let rows = parse_navigation_rows("demo", &path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].topic, "Topic");
    }

    #[test]
    fn url_extraction_ignores_placeholder_endpoints() {
        let urls = extract_urls("real: https://example.com/docs/123; example: http://<VIP>:<PORT>");
        assert_eq!(urls, vec!["https://example.com/docs/123"]);
    }

    #[test]
    fn agent_navigation_emits_route_and_l3_entries() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(AGENTS_FILE);
        fs::write(
            &path,
            "# Rules\n## 知识导航\n| 任务主题 | 优先加载的 L2 知识 | L3 核验/扩展边界 |\n|---|---|---|\n| Topic | `memory/topic.md` | Kubernetes API |\n",
        )
        .unwrap();
        let chunks = parse_agents("demo", AGENTS_FILE, &path).unwrap();
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk.kind == KIND_ROUTE)
                .count(),
            1
        );
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk.kind == KIND_EXTERNAL_AUTHORITY)
                .count(),
            1
        );
    }
}
