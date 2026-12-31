use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
    time::Instant,
};

use anyhow::Result;
use policy_kernel::{
    constants::{AGENTS_FILE, MEMORY_DIR, MEMORY_PREFIX, TASKS_PREFIX},
    path::{is_markdown, normalize_reference_path, relative_path},
};
use serde::Serialize;
use walkdir::WalkDir;

use crate::{
    cli::AuditArgs,
    config::{Config, PREFERD_MEMORY_COUNT, domain_for_path, enabled_domains},
    dependency::{parse_declarations, resolve_target},
    events::{EventLog, emit_command_invocation},
    manifest::read_manifest,
    search::{Fields, all_documents, ensure_index, open_index},
    source::{collect_sources, extract_markdown_paths, parse_metadata, parse_navigation_rows},
    util::{content_hash, epoch_seconds, print_output},
};

#[derive(Debug, Serialize)]
pub(crate) struct AuditOutput {
    indexed_chunks: usize,
    indexed_sources: usize,
    navigation_references_checked: usize,
    broken_navigation_references: Vec<AuditIssue>,
    un_routed_memory_files: Vec<String>,
    memory_file_count: BTreeMap<String, usize>,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    references: Option<RefAuditReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fingerprints: Option<FingerprintAuditReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    knowledge_health: Option<crate::knowledge_health::KnowledgeHealthReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duplicates: Option<DuplicateAuditReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secrets: Option<SecretAuditReport>,
}

/// Result of comparing indexed sections for near-duplicate content.
#[derive(Debug, Serialize)]
pub(crate) struct DuplicateAuditReport {
    scanned_sections: usize,
    threshold: f64,
    pairs: Vec<DuplicatePairReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

/// One near-duplicate pair.
#[derive(Debug, Serialize)]
pub(crate) struct DuplicatePairReport {
    left: DuplicateSide,
    right: DuplicateSide,
    similarity: f64,
}

/// One side of a near-duplicate pair.
#[derive(Debug, Serialize)]
pub(crate) struct DuplicateSide {
    domain: String,
    path: String,
    heading_path: String,
    kind: String,
}

/// Result of scanning indexed files for credential-shaped values.
#[derive(Debug, Serialize)]
pub(crate) struct SecretAuditReport {
    scanned_files: usize,
    credentials: Vec<SecretIssue>,
    personal_data: Vec<SecretIssue>,
}

/// One sensitive value found in an indexed file.
#[derive(Debug, Serialize)]
pub(crate) struct SecretIssue {
    domain: String,
    source_path: String,
    line: usize,
    kind: String,
    severity: String,
}

/// Result of validating inline `@sha256:<hex>` fingerprints on `## 依赖`
/// declarations across all domain documents.
#[derive(Debug, Serialize, Default)]
pub(crate) struct FingerprintAuditReport {
    checked: usize,
    valid: Vec<FingerprintCheck>,
    changed: Vec<FingerprintCheck>,
    broken: Vec<FingerprintCheck>,
}

#[derive(Debug, Serialize)]
pub(crate) struct FingerprintCheck {
    domain: String,
    declared_by: String,
    target: String,
    expected_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_sha256: Option<String>,
}

impl FingerprintAuditReport {
    pub(crate) const fn is_clean(&self) -> bool {
        self.changed.is_empty() && self.broken.is_empty()
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct RefAuditReport {
    declaration_count: usize,
    broken: Vec<RefIssue>,
    stale: Vec<RefIssue>,
    unverified_external: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct RefIssue {
    domain: String,
    declared_by: String,
    target: String,
    message: String,
}

pub(crate) const REF_TTL_DAYS: i64 = 90;

/// Compare the indexed sections and report the pairs that state the same
/// content.
///
/// `MemRoute` never merges sections on its own: the report names the pairs so a
/// human can decide whether one of them should be deleted or cross-linked.
pub(crate) fn audit_duplicates(
    index: &tantivy::Index,
    fields: &Fields,
) -> Result<DuplicateAuditReport> {
    let sections = crate::search::all_sections(index, fields)?;
    let fingerprints = sections
        .iter()
        .map(|section| crate::duplicates::SectionFingerprint {
            domain: section.domain.clone(),
            path: section.path.clone(),
            heading_path: section.heading_path.clone(),
            kind: section.kind.clone(),
            body: section.body.clone(),
        })
        .collect::<Vec<_>>();
    let pairs = crate::duplicates::find_near_duplicates(
        &fingerprints,
        crate::duplicates::DEFAULT_THRESHOLD,
        50,
    );
    let report = DuplicateAuditReport {
        scanned_sections: sections.len(),
        threshold: crate::duplicates::DEFAULT_THRESHOLD,
        pairs: pairs
            .into_iter()
            .map(|pair| DuplicatePairReport {
                left: DuplicateSide {
                    domain: pair.left.domain,
                    path: pair.left.path,
                    heading_path: pair.left.heading_path,
                    kind: pair.left.kind,
                },
                right: DuplicateSide {
                    domain: pair.right.domain,
                    path: pair.right.path,
                    heading_path: pair.right.heading_path,
                    kind: pair.right.kind,
                },
                similarity: pair.similarity,
            })
            .collect(),
        note: Some(
            "Near-duplicate sections are reported, never merged: decide whether to delete one, \
             cross-link them, or keep both."
                .to_owned(),
        ),
    };
    Ok(report)
}

/// Scan the indexed files for credential-shaped values and personal data.
pub(crate) fn audit_secrets(root: &Path, config: &Config) -> Result<SecretAuditReport> {
    let sources = collect_sources(root, config)?;
    let mut credentials = Vec::new();
    let mut personal_data = Vec::new();
    for source in &sources {
        let Ok(domain) = domain_for_path(root, config, source) else {
            continue;
        };
        let relative = relative_path(root.join(&domain.path), source).unwrap_or_default();
        let content = fs::read_to_string(source).unwrap_or_default();
        for finding in crate::secret_scan::scan(&content) {
            let issue = SecretIssue {
                domain: domain.name.clone(),
                source_path: relative.clone(),
                line: finding.line,
                kind: finding.kind.to_owned(),
                severity: match finding.severity {
                    crate::secret_scan::Severity::Credential => "credential".to_owned(),
                    crate::secret_scan::Severity::PersonalData => "personal_data".to_owned(),
                },
            };
            match finding.severity {
                crate::secret_scan::Severity::Credential => credentials.push(issue),
                crate::secret_scan::Severity::PersonalData => personal_data.push(issue),
            }
        }
    }
    Ok(SecretAuditReport {
        scanned_files: sources.len(),
        credentials,
        personal_data,
    })
}

pub(crate) fn audit_references(root: &Path, config: &Config, deep: bool) -> Result<RefAuditReport> {
    let sources = collect_sources(root, config)?;
    let mut broken = Vec::new();
    let mut stale: Vec<RefIssue> = Vec::new();
    let mut declaration_count = 0usize;
    let mut unverified_external = 0usize;
    for source in sources {
        let Ok(domain) = domain_for_path(root, config, &source) else {
            continue;
        };
        let domain_root = root.join(&domain.path);
        let relative = relative_path(&domain_root, &source).unwrap_or_default();
        let content = fs::read_to_string(&source).unwrap_or_default();
        let declarations = parse_declarations(&content);
        for declaration in &declarations {
            declaration_count += 1;
            let resolved = resolve_target(&domain_root, &declaration.target);
            if !resolved.exists || (resolved.heading_requested && !resolved.heading_found) {
                broken.push(RefIssue {
                    domain: domain.name.clone(),
                    declared_by: relative.clone(),
                    target: declaration.target.clone(),
                    message: "declared knowledge point does not resolve".to_owned(),
                });
            }
        }
        if deep {
            for declaration in &declarations {
                if declaration.level == "Ref" {
                    unverified_external += 1;
                }
            }
        }
        let metadata = parse_metadata(&content);
        if let Some(verified_at) = metadata.verified_at
            && let Some(days_old) = days_since(&verified_at)
            && days_old > REF_TTL_DAYS
            && !stale
                .iter()
                .any(|issue| issue.domain == domain.name && issue.declared_by == relative)
        {
            stale.push(RefIssue {
                        domain: domain.name.clone(),
                        declared_by: relative,
                        target: "verified_at".to_owned(),
                        message: format!(
                            "knowledge older than {REF_TTL_DAYS} days ({verified_at}); recheck the authority"
                        ),
                    });
        }
    }
    let note = deep.then(|| {
        "Network probing is not implemented in the local build; external Ref targets are reported as UNVERIFIED."
            .to_owned()
    });
    Ok(RefAuditReport {
        declaration_count,
        broken,
        stale,
        unverified_external,
        note,
    })
}

/// Validate inline `@sha256:<hex>` fingerprints on every `## 依赖` declaration
/// found in indexed domain documents.
pub(crate) fn audit_fingerprints(root: &Path, config: &Config) -> Result<FingerprintAuditReport> {
    let sources = collect_sources(root, config)?;
    let mut report = FingerprintAuditReport::default();
    for source in sources {
        let Ok(domain) = domain_for_path(root, config, &source) else {
            continue;
        };
        let domain_root = root.join(&domain.path);
        let relative = relative_path(&domain_root, &source).unwrap_or_default();
        let content = fs::read_to_string(&source).unwrap_or_default();
        for declaration in parse_declarations(&content) {
            let Some(expected) = declaration.expected_sha256.as_ref() else {
                continue;
            };
            report.checked += 1;
            let resolved = resolve_target(&domain_root, &declaration.target);
            if !resolved.exists || (resolved.heading_requested && !resolved.heading_found) {
                report.broken.push(FingerprintCheck {
                    domain: domain.name.clone(),
                    declared_by: relative.clone(),
                    target: declaration.target.clone(),
                    expected_sha256: expected.clone(),
                    current_sha256: None,
                });
                continue;
            }
            let current = resolved.body.as_ref().map(|body| content_hash(body));
            let check = FingerprintCheck {
                domain: domain.name.clone(),
                declared_by: relative.clone(),
                target: declaration.target.clone(),
                expected_sha256: expected.clone(),
                current_sha256: current.clone(),
            };
            if current.as_deref() == Some(expected.as_str()) {
                report.valid.push(check);
            } else {
                report.changed.push(check);
            }
        }
    }
    Ok(report)
}

/// Days between a `YYYY-MM-DD` date and today; `None` for unrecognized input.
pub(crate) fn days_since(date: &str) -> Option<i64> {
    let mut parts = date.trim().split('-');
    let year = parts.next()?.parse::<i64>().ok()?;
    let month = parts.next()?.parse::<i64>().ok()?;
    let day = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let now_days = (epoch_seconds() / 86_400).cast_signed();
    Some(now_days - days_from_civil(year, month, day))
}

/// Howard Hinnant's `civil_from_days` inverse: days since 1970-01-01.
pub(crate) const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[derive(Debug, Serialize)]
pub(crate) struct AuditIssue {
    domain: String,
    source_path: String,
    line: u64,
    reference: String,
    message: String,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn audit_command(
    root: &Path,
    config: &Config,
    args: &AuditArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    ensure_index(root, config)?;
    let index = open_index(root, config)?;
    let fields = Fields::from_schema(&index.schema())?;
    let chunks = all_documents(&index, &fields)?;
    let sources = collect_sources(root, config)?;

    let mut issues = Vec::new();
    let mut referenced_memory = BTreeSet::new();
    for domain in enabled_domains(config) {
        let domain_root = root.join(&domain.path);
        let agents_path = domain_root.join(AGENTS_FILE);
        if !agents_path.is_file() {
            issues.push(AuditIssue {
                domain: domain.name.clone(),
                source_path: AGENTS_FILE.to_owned(),
                line: 0,
                reference: String::new(),
                message: "missing AGENTS.md".to_owned(),
            });
            continue;
        }
        let rows = parse_navigation_rows(&domain.name, &agents_path)?;
        for row in rows {
            for reference in extract_markdown_paths(&row.l2_knowledge) {
                let normalized = normalize_reference_path(&reference);
                if normalized.starts_with(MEMORY_PREFIX) {
                    referenced_memory.insert(format!("{}/{}", domain.name, normalized));
                }
                if normalized.starts_with(TASKS_PREFIX) || normalized.starts_with(MEMORY_PREFIX) {
                    let target = domain_root.join(&normalized);
                    if !target.is_file() {
                        issues.push(AuditIssue {
                            domain: domain.name.clone(),
                            source_path: AGENTS_FILE.to_owned(),
                            line: row.line_start,
                            reference: normalized,
                            message: "knowledge-navigation local reference does not exist"
                                .to_owned(),
                        });
                    }
                }
            }
        }
    }

    let mut memory_file_count = BTreeMap::new();
    let mut memory_preferd_file_count = BTreeMap::new();
    let mut un_routed_memory_files = Vec::new();
    for domain in enabled_domains(config) {
        let domain_root = root.join(&domain.path);
        let memory_root = domain_root.join(MEMORY_DIR);
        let mut count = 0;
        if memory_root.is_dir() {
            for entry in WalkDir::new(&memory_root)
                .into_iter()
                .filter_map(Result::ok)
            {
                if entry.file_type().is_file() && is_markdown(entry.path()) {
                    count += 1;
                    let relative = relative_path(&domain_root, entry.path())?;
                    let key = format!("{}/{}", domain.name, relative);
                    if !referenced_memory.contains(&key) {
                        un_routed_memory_files.push(key);
                    }
                }
            }
        }
        memory_file_count.insert(domain.name.clone(), count);
        memory_preferd_file_count.insert(domain.name.clone(), domain.preferd_memory_count);
    }

    let mut warnings = Vec::new();
    for (domain, count) in &memory_file_count {
        let prefered = memory_preferd_file_count
            .get(domain)
            .unwrap_or(&PREFERD_MEMORY_COUNT);
        if *count > *prefered {
            warnings.push(format!(
                "domain `{domain}` has {count} memory files > {prefered}; reassess whether small-scale retrieval remains sufficient"
            ));
        }
    }
    if !un_routed_memory_files.is_empty() {
        warnings.push(
            "Un-routed memory files are not necessarily invalid; review whether they need an explicit AGENTS.md knowledge-navigation entry."
                .to_owned(),
        );
    }

    let references = if args.refs {
        Some(audit_references(root, config, args.deep)?)
    } else {
        None
    };
    let fingerprints = if args.fingerprints {
        Some(audit_fingerprints(root, config)?)
    } else {
        None
    };
    let knowledge_health = if args.feedback {
        let sections = chunks
            .iter()
            .map(|chunk| crate::knowledge_health::IndexedSection {
                chunk_id: chunk.chunk_id.clone(),
                domain: chunk.domain.clone(),
                path: chunk.path.clone(),
                heading_path: chunk.heading_path.clone(),
                verified_at: chunk.verified_at.clone(),
                kind: chunk.kind.clone(),
            })
            .collect::<Vec<_>>();
        let tally = crate::knowledge_health::tally_from_log(event_log);
        Some(crate::knowledge_health::build_report(&sections, &tally))
    } else {
        None
    };
    let duplicates = if args.duplicates {
        Some(audit_duplicates(&index, &fields)?)
    } else {
        None
    };
    let secrets = if args.secrets {
        Some(audit_secrets(root, config)?)
    } else {
        None
    };
    let fingerprint_failure = fingerprints
        .as_ref()
        .is_some_and(|report| !report.is_clean());
    let output = AuditOutput {
        indexed_chunks: chunks.len(),
        indexed_sources: sources.len(),
        navigation_references_checked: referenced_memory.len(),
        broken_navigation_references: issues,
        un_routed_memory_files,
        memory_file_count,
        warnings,
        references,
        fingerprints,
        knowledge_health,
        duplicates,
        secrets,
    };
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_command_invocation(
        event_log,
        "audit",
        started,
        &manifest,
        None,
        Some(output.indexed_chunks),
    )?;
    print_output(&output)?;
    if fingerprint_failure {
        Write::flush(&mut std::io::stdout())?;
        std::process::exit(2);
    }
    Ok(())
}
