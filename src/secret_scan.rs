//! Sensitive-value scanning for knowledge writes and audits.
//!
//! Workspace rules forbid credentials, tokens, private keys, personal data,
//! private hostnames, and internal URLs in indexed knowledge files. A written
//! rule cannot stop a paste, so `create` and `update` run this scanner over
//! the text they are about to store, and `audit --secrets` runs it over the
//! files that are already stored.
//!
//! A finding carries only the pattern kind and the one-based line number: the
//! matched value is never kept, so a rejection message can point at the line
//! without echoing the secret into the event log or the terminal.

use std::sync::OnceLock;

use regex::Regex;

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Severity {
    /// A credential-shaped value: the write is refused unless the policy says
    /// otherwise.
    Credential,
    /// Personal data: reported, but the write still goes through.
    PersonalData,
}

/// One detected value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    /// Stable machine-readable pattern name, e.g. `github_token`.
    pub(crate) kind: &'static str,
    /// One-based line of the first match.
    pub(crate) line: usize,
    /// Whether the value blocks the write.
    pub(crate) severity: Severity,
}

impl Finding {
    /// One-line description used in reports and rejection messages.
    pub(crate) fn describe(&self) -> String {
        format!("{} at line {}", self.kind, self.line)
    }
}

/// A detected value together with the byte range it occupies.
///
/// The range lets a caller tell whether the value sits inside the region it is
/// allowed to change, so an edit to a legacy file is not blocked by a value
/// that predates the edit. The matched text itself is never stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RangeFinding {
    /// Stable machine-readable pattern name.
    pub(crate) kind: &'static str,
    /// One-based line of the first match.
    pub(crate) line: usize,
    /// Whether the value blocks the write.
    pub(crate) severity: Severity,
    /// Byte offset of the match start.
    pub(crate) start: usize,
    /// Byte offset of the match end (exclusive).
    pub(crate) end: usize,
}

/// What to do when a finding is present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    /// Refuse credential-shaped writes, report personal data, keep the file.
    Block,
    /// Replace credential-shaped values with `[REDACTED:<kind>]` and write.
    Redact,
    /// Report every finding and write the text unchanged.
    Warn,
    /// Do not scan.
    Off,
}

impl Policy {
    /// Parse the `secret_scan` configuration value.
    ///
    /// # Errors
    ///
    /// Returns the accepted values when `value` is not one of them.
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "block" => Ok(Self::Block),
            "redact" => Ok(Self::Redact),
            "warn" => Ok(Self::Warn),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "unknown secret_scan policy `{other}`; use `block`, `redact`, `warn`, or `off`"
            )),
        }
    }
}

/// One detection rule.
struct Rule {
    kind: &'static str,
    severity: Severity,
    regex: Regex,
    /// When set, the matched value must look like a secret rather than like a
    /// plain identifier (`config.api_key` is a reference, `a1b2c3d4e5f6` is a
    /// value).
    require_secret_shape: bool,
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let build = |kind: &'static str, severity: Severity, pattern: &str, shape: bool| Rule {
            kind,
            severity,
            regex: Regex::new(pattern).expect("valid secret pattern"),
            require_secret_shape: shape,
        };
        vec![
            build(
                "private_key",
                Severity::Credential,
                r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY(?: BLOCK)?-----",
                false,
            ),
            build(
                "aws_access_key_id",
                Severity::Credential,
                r"\bAKIA[0-9A-Z]{16}\b",
                false,
            ),
            build(
                "aws_secret_access_key",
                Severity::Credential,
                r#"(?i)aws_secret_access_key\s*[=:]\s*["']?[A-Za-z0-9/+=]{24,}"#,
                false,
            ),
            build(
                "github_token",
                Severity::Credential,
                r"\bgh[pousr]_[A-Za-z0-9]{36,}\b",
                false,
            ),
            build(
                "slack_token",
                Severity::Credential,
                r"\bxox[baprs]-[A-Za-z0-9-]{12,}\b",
                false,
            ),
            build(
                "jwt",
                Severity::Credential,
                r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
                false,
            ),
            build(
                "bearer_token",
                Severity::Credential,
                r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{20,}",
                false,
            ),
            build(
                "url_credentials",
                Severity::Credential,
                // Placeholder credentials (`<user>:<password>@`) are not values.
                r"\b[a-z][a-z0-9+.-]*://[^\s/:@<>\[\]]+:[^\s/@<>\[\]]+@",
                false,
            ),
            build(
                "assigned_secret",
                Severity::Credential,
                r#"(?i)\b(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)s?\b\s*[=:]\s*["']?[A-Za-z0-9_\-+/=.]{12,}"#,
                true,
            ),
            build(
                "phone_number",
                Severity::PersonalData,
                r"\b1[3-9]\d{9}\b",
                false,
            ),
            build(
                "id_card",
                Severity::PersonalData,
                r"\b\d{17}[\dXx]\b",
                false,
            ),
        ]
    })
}

/// Whether a credential value is masked or a placeholder rather than a value.
///
/// A DSN written as `mysql://user:***@host` documents a shape, not a secret,
/// and must not be reported as one.
fn looks_masked(value: &str) -> bool {
    if ['*', '{', '}', '<', '>']
        .iter()
        .any(|filler| value.contains(*filler))
    {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if [
        "password", "passwd", "pwd", "secret", "token", "xxx", "xxxx", "none", "null",
    ]
    .contains(&lower.as_str())
    {
        return true;
    }
    // A mask made of one filler character (`___`, `---`).
    value.chars().all(|character| {
        character == 'x' || character == 'X' || character == '_' || character == '-'
    })
}

/// Whether a matched value looks like a secret instead of a plain identifier.
///
/// A plain identifier (`config.api_key`, `my_token`) has no digit in it; a
/// value usually mixes letters and digits or is long enough to be random.
fn looks_like_secret(value: &str) -> bool {
    let trimmed = value.trim_matches(|character: char| {
        character.is_ascii_whitespace() || character == '\'' || character == '"'
    });
    if trimmed.len() < 12 {
        return false;
    }
    let has_digit = trimmed.chars().any(|character| character.is_ascii_digit());
    let has_alpha = trimmed
        .chars()
        .any(|character| character.is_ascii_alphabetic());
    has_digit && has_alpha
}

/// One-based line number of a byte offset.
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

/// Detect every sensitive value in `text`, keeping the byte ranges.
///
/// Findings are sorted by line and deduplicated per kind and line.
#[must_use]
pub(crate) fn scan_ranges(text: &str) -> Vec<RangeFinding> {
    let mut findings = Vec::new();
    for rule in rules() {
        for capture in rule.regex.find_iter(text) {
            if rule.require_secret_shape && !looks_like_secret(capture.as_str()) {
                continue;
            }
            if rule.kind == "url_credentials" {
                let password = capture
                    .as_str()
                    .rsplit_once('@')
                    .and_then(|(credentials, _)| credentials.rsplit_once(':'))
                    .map_or("", |(_before, password)| password);
                if looks_masked(password) {
                    continue;
                }
            }
            findings.push(RangeFinding {
                kind: rule.kind,
                line: line_of(text, capture.start()),
                severity: rule.severity,
                start: capture.start(),
                end: capture.end(),
            });
        }
    }
    findings.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| left.kind.cmp(right.kind))
    });
    findings.dedup_by(|left, right| left.start == right.start && left.kind == right.kind);
    findings
}

/// Detect every sensitive value in `text`.
///
/// Findings are sorted by line and deduplicated per kind and line.
#[must_use]
pub(crate) fn scan(text: &str) -> Vec<Finding> {
    scan_ranges(text)
        .into_iter()
        .map(|finding| Finding {
            kind: finding.kind,
            line: finding.line,
            severity: finding.severity,
        })
        .collect()
}

/// Replace the given credential-shaped ranges with `[REDACTED:<kind>]`.
///
/// Personal data is left untouched: it is reported, not silently rewritten.
///
/// Returns the rewritten text.
#[must_use]
pub(crate) fn redact_ranges(text: &str, findings: &[RangeFinding]) -> String {
    let mut out = text.to_owned();
    let mut ranges = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Credential)
        .map(|finding| (finding.start, finding.end, finding.kind))
        .collect::<Vec<_>>();
    ranges.sort_by_key(|range| std::cmp::Reverse(range.0));
    for (start, end, kind) in ranges {
        if start >= end || end > out.len() {
            continue;
        }
        out.replace_range(start..end, &format!("[REDACTED:{kind}]"));
    }
    out
}

/// Replace every credential-shaped value with `[REDACTED:<kind>]`.
///
/// Personal data is left untouched: it is reported, not silently rewritten.
///
/// Returns the rewritten text and the findings that were applied.
#[must_use]
pub(crate) fn redact(text: &str) -> (String, Vec<Finding>) {
    let ranges = scan_ranges(text);
    let findings = ranges
        .iter()
        .filter(|finding| finding.severity == Severity::Credential)
        .map(|finding| Finding {
            kind: finding.kind,
            line: finding.line,
            severity: finding.severity,
        })
        .collect::<Vec<_>>();
    (redact_ranges(text, &ranges), findings)
}

/// Apply the policy to the text a write is about to store.
///
/// Returns the text to store and the findings that were reported. The write is
/// refused when the policy blocks and a credential-shaped value is present.
///
/// # Errors
///
/// Returns a rejection message naming the pattern kinds and lines when the
/// policy blocks a credential-shaped value.
pub(crate) fn apply(
    policy: Policy,
    text: &str,
    what: &str,
) -> Result<(String, Vec<Finding>), String> {
    if policy == Policy::Off {
        return Ok((text.to_owned(), Vec::new()));
    }
    if policy == Policy::Redact {
        let (redacted, findings) = redact(text);
        return Ok((redacted, findings));
    }
    let findings = scan(text);
    let credentials = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Credential)
        .collect::<Vec<_>>();
    if policy == Policy::Block && !credentials.is_empty() {
        let listed = credentials
            .iter()
            .map(|finding| finding.describe())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "refused to write {what}: {listed}. \
             Knowledge files must not contain credentials, tokens, or private keys; \
             reference the authoritative secret store instead. \
             To store the text anyway, set `secret_scan = \"warn\"` (values stay in the file and in the index) \
             or `secret_scan = \"redact\"` (values are replaced with [REDACTED:<kind>]) in memroute.toml."
        ));
    }
    Ok((text.to_owned(), findings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_github_tokens_without_keeping_the_value() {
        let text = "line one\nghp_abcdefghijklmnopqrstuvwxyz0123456789\n";
        let findings = scan(text);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].kind, "github_token");
        assert_eq!(findings[0].line, 2);
        assert_eq!(findings[0].severity, Severity::Credential);
    }

    #[test]
    fn ignores_placeholder_tokens() {
        let text = "token: ghp_<your-token-here>\napi_key = config.api_key\n";
        assert_eq!(scan(text), Vec::new());
    }

    #[test]
    fn detects_assigned_secrets_but_not_plain_identifiers() {
        let secret = "api_key = a1b2c3d4e5f6g7h";
        assert_eq!(scan(secret).len(), 1);
        assert_eq!(scan("api_key = config.api_key"), Vec::new());
        assert_eq!(scan("密码：由平台下发，禁止写入知识库"), Vec::new());
    }

    #[test]
    fn masked_and_placeholder_credentials_are_not_findings() {
        assert_eq!(scan("DSN: mysql://user:***@host/db"), Vec::new());
        assert_eq!(scan("DSN: mysql://user:password@host/db"), Vec::new());
        assert_eq!(scan("DSN: mysql://user:xxxx@host/db"), Vec::new());
        assert_eq!(scan("DSN: mysql://{user}:{password}@host/db"), Vec::new());
        assert_eq!(scan("DSN: mysql://user:___@host/db"), Vec::new());
    }

    #[test]
    fn detects_private_keys_and_url_credentials() {
        assert_eq!(scan("-----BEGIN OPENSSH PRIVATE KEY-----").len(), 1);
        assert_eq!(
            scan("https://user:pass@example.com/path")
                .first()
                .map(|f| f.kind),
            Some("url_credentials")
        );
    }

    #[test]
    fn phone_numbers_are_personal_data_not_credentials() {
        let findings = scan("联系人 13800138000 处理");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::PersonalData);
    }

    #[test]
    fn block_policy_refuses_credentials() {
        let error = apply(
            Policy::Block,
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "memory file",
        )
        .unwrap_err();
        assert!(error.contains("github_token"), "{error}");
        assert!(error.contains("secret_scan"), "{error}");
    }

    #[test]
    fn block_policy_keeps_personal_data_findings_as_reports() {
        let (text, findings) = apply(Policy::Block, "联系人 13800138000", "memory file").unwrap();
        assert_eq!(text, "联系人 13800138000");
        assert_eq!(findings.len(), 1);
    }

    #[test]
    fn redact_policy_replaces_the_value() {
        let (text, findings) = apply(
            Policy::Redact,
            "token ghp_abcdefghijklmnopqrstuvwxyz0123456789 end",
            "memory file",
        )
        .unwrap();
        assert!(text.contains("[REDACTED:github_token]"), "{text}");
        assert!(!text.contains("ghp_"), "{text}");
        assert_eq!(findings.len(), 1);
    }

    #[test]
    fn off_policy_never_scans() {
        let (text, findings) = apply(
            Policy::Off,
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "memory file",
        )
        .unwrap();
        assert!(text.contains("ghp_"));
        assert_eq!(findings, Vec::new());
    }

    #[test]
    fn policy_parses_known_values_only() {
        assert_eq!(Policy::parse("block"), Ok(Policy::Block));
        assert_eq!(Policy::parse("Redact"), Ok(Policy::Redact));
        assert_eq!(Policy::parse("warn"), Ok(Policy::Warn));
        assert_eq!(Policy::parse("off"), Ok(Policy::Off));
        assert!(Policy::parse("nope").is_err());
    }
}
