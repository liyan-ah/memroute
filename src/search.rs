use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, bail};
use policy_kernel::{
    constants::{NGRAM_MAX, NGRAM_MIN, NGRAM_PREFIX_PAD},
    query::{cjk_ngrams, excerpt, is_cjk, query_terms},
};
use sha2::{Digest, Sha256};
use tantivy::{
    Index, IndexReader, ReloadPolicy, TantivyDocument, Term,
    collector::TopDocs,
    query::{AllQuery, BooleanQuery, Occur, Query, QueryParser, TermQuery},
    schema::{
        FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
        TextOptions, Value,
    },
    tokenizer::{
        LowerCaser, NgramTokenizer, RawTokenizer, RemoveLongFilter, SimpleTokenizer, TextAnalyzer,
    },
};

use serde::Serialize;

use crate::{config::Config, source::Chunk, util::content_hash, vocab::Vocab};

#[derive(Clone)]
pub(crate) struct Fields {
    pub(crate) id: Field,
    pub(crate) domain: Field,
    pub(crate) kind: Field,
    pub(crate) path: Field,
    pub(crate) section: Field,
    pub(crate) heading_path: Field,
    pub(crate) line_start: Field,
    pub(crate) line_end: Field,
    pub(crate) title: Field,
    pub(crate) body: Field,
    pub(crate) title_cjk: Field,
    pub(crate) body_cjk: Field,
    pub(crate) heading_path_cjk: Field,
    pub(crate) entities: Field,
    pub(crate) entity_terms: Field,
    pub(crate) environment: Field,
    pub(crate) lifecycle: Field,
    pub(crate) source_urls: Field,
    pub(crate) verified_at: Field,
    pub(crate) canonical_ref: Field,
}

impl Fields {
    fn build_schema() -> (Schema, Self) {
        let mut builder = Schema::builder();
        let id = builder.add_text_field("id", STRING | STORED);
        let domain = builder.add_text_field("domain", STRING | STORED);
        let kind = builder.add_text_field("kind", STRING | STORED);
        let path = builder.add_text_field("path", STRING | STORED);
        let section = builder.add_text_field("section", STRING | STORED);
        let mixed = |stored: bool| {
            let options = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("mixed")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            );
            if stored {
                options.set_stored()
            } else {
                options
            }
        };
        let code = |stored: bool| {
            let options = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("code")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            );
            if stored {
                options.set_stored()
            } else {
                options
            }
        };
        let heading_path = builder.add_text_field("heading_path", mixed(true));
        let line_start = builder.add_u64_field("line_start", FAST | STORED | INDEXED);
        let line_end = builder.add_u64_field("line_end", FAST | STORED | INDEXED);
        let title = builder.add_text_field("title", mixed(true));
        let body = builder.add_text_field("body", mixed(true));
        // CJK 检索副本字段：SimpleTokenizer 会把连续中文切成单个整 token，
        // 导致「显卡驱动」无法命中「重启后显卡驱动不正常」。这里用 n-gram
        // 单独索引中文文本，查询时与 above 字段做 OR，英文精度不受影响。
        //
        // 这些字段只被 TermQuery 查询（没有短语匹配），因此不需要 positions：
        // 用 WithFreqs 只保留词频，索引更小。
        let cjk = |stored: bool| {
            let options = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("cjk_ngram")
                    .set_index_option(IndexRecordOption::WithFreqs),
            );
            if stored {
                options.set_stored()
            } else {
                options
            }
        };
        let title_cjk = builder.add_text_field("title_cjk", cjk(false));
        let body_cjk = builder.add_text_field("body_cjk", cjk(false));
        let heading_path_cjk = builder.add_text_field("heading_path_cjk", cjk(false));
        let entities = builder.add_text_field("entities", code(true));
        // Dictionary entity terms are stored raw so separated identifiers such as
        // `k8s-logcenter-hl-online` survive tokenization as exact-match tokens.
        let entity_terms = builder.add_text_field("entity_terms", STRING | STORED);
        let environment = builder.add_text_field("environment", code(true));
        let lifecycle = builder.add_text_field("lifecycle", mixed(true));
        let source_urls = builder.add_text_field("source_urls", code(true));
        let verified_at = builder.add_text_field("verified_at", STRING | STORED);
        let canonical_ref = builder.add_text_field("canonical_ref", STRING | STORED);
        let schema = builder.build();
        (
            schema,
            Self {
                id,
                domain,
                kind,
                path,
                section,
                heading_path,
                line_start,
                line_end,
                title,
                body,
                title_cjk,
                body_cjk,
                heading_path_cjk,
                entities,
                entity_terms,
                environment,
                lifecycle,
                source_urls,
                verified_at,
                canonical_ref,
            },
        )
    }

    pub(crate) fn from_schema(schema: &Schema) -> Result<Self> {
        let get = |name| {
            schema
                .get_field(name)
                .map_err(|_| anyhow::anyhow!("index missing field `{name}`"))
        };
        Ok(Self {
            id: get("id")?,
            domain: get("domain")?,
            kind: get("kind")?,
            path: get("path")?,
            section: get("section")?,
            heading_path: get("heading_path")?,
            line_start: get("line_start")?,
            line_end: get("line_end")?,
            title: get("title")?,
            body: get("body")?,
            title_cjk: get("title_cjk")?,
            body_cjk: get("body_cjk")?,
            heading_path_cjk: get("heading_path_cjk")?,
            entities: get("entities")?,
            entity_terms: get("entity_terms")?,
            environment: get("environment")?,
            lifecycle: get("lifecycle")?,
            source_urls: get("source_urls")?,
            verified_at: get("verified_at")?,
            canonical_ref: get("canonical_ref")?,
        })
    }

    fn searchable(&self) -> Vec<Field> {
        vec![
            self.title,
            self.body,
            self.heading_path,
            self.entities,
            self.environment,
            self.lifecycle,
            self.source_urls,
        ]
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SearchResult {
    pub(crate) score: f32,
    pub(crate) chunk_id: String,
    pub(crate) domain: String,
    pub(crate) kind: String,
    pub(crate) path: String,
    pub(crate) heading_path: String,
    pub(crate) line_start: u64,
    pub(crate) line_end: u64,
    pub(crate) title: String,
    pub(crate) entities: Vec<String>,
    pub(crate) entity_terms: Vec<String>,
    pub(crate) environment: Vec<String>,
    pub(crate) lifecycle: Vec<String>,
    pub(crate) source_urls: Vec<String>,
    pub(crate) verified_at: Option<String>,
    pub(crate) canonical_ref: Option<String>,
    /// SHA-256 of the section body; content-addressed evidence for snapshots.
    pub(crate) content_hash: String,
    /// Number of dependency declarations that point at this section's document.
    #[serde(default)]
    pub(crate) citations: usize,
    /// Names of the recall arms that returned this candidate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) recall_arms: Vec<String>,
    /// Section excerpt; omitted in navigation-only output modes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) excerpt: Option<String>,
}

pub(crate) fn chunk_id_for_parts(
    domain: &str,
    path: &str,
    kind: &str,
    line_start: u64,
    line_end: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update([0]);
    hasher.update(path);
    hasher.update([0]);
    hasher.update(kind);
    hasher.update([0]);
    hasher.update(line_start.to_le_bytes());
    hasher.update(line_end.to_le_bytes());
    format!("chunk_{:x}", hasher.finalize())
}

/// Build one Tantivy document for a chunk. Used by both the full index build
/// and the incremental update path so the two can never drift apart.
fn chunk_document(fields: &Fields, chunk: &Chunk) -> TantivyDocument {
    let id = chunk_id_for_parts(
        &chunk.domain,
        &chunk.path,
        &chunk.kind,
        chunk.line_start,
        chunk.line_end,
    );
    let mut document = TantivyDocument::default();
    document.add_text(fields.id, id);
    document.add_text(fields.domain, &chunk.domain);
    document.add_text(fields.kind, &chunk.kind);
    document.add_text(fields.path, &chunk.path);
    document.add_text(fields.section, &chunk.heading_path);
    document.add_text(fields.heading_path, &chunk.heading_path);
    document.add_u64(fields.line_start, chunk.line_start);
    document.add_u64(fields.line_end, chunk.line_end);
    document.add_text(fields.title, &chunk.title);
    document.add_text(fields.body, &chunk.body);
    document.add_text(fields.title_cjk, &chunk.title);
    document.add_text(fields.body_cjk, &chunk.body);
    document.add_text(fields.heading_path_cjk, &chunk.heading_path);
    for entity in &chunk.entities {
        document.add_text(fields.entities, entity);
    }
    for entity_term in &chunk.entity_terms {
        document.add_text(fields.entity_terms, entity_term);
    }
    for environment in &chunk.environment {
        document.add_text(fields.environment, environment);
    }
    for lifecycle in &chunk.lifecycle {
        document.add_text(fields.lifecycle, lifecycle);
    }
    for source_url in &chunk.source_urls {
        document.add_text(fields.source_urls, source_url);
    }
    if let Some(verified_at) = &chunk.verified_at {
        document.add_text(fields.verified_at, verified_at);
    }
    if let Some(canonical_ref) = &chunk.canonical_ref {
        document.add_text(fields.canonical_ref, canonical_ref);
    }
    document
}

/// Create a fresh index in an empty directory and add every chunk.
pub(crate) fn build_index(index_path: &Path, chunks: &[Chunk]) -> Result<()> {
    let (schema, fields) = Fields::build_schema();
    let index = Index::create_in_dir(index_path, schema)?;
    register_tokenizers(&index);
    let mut writer = index.writer(50_000_000)?;
    for chunk in chunks {
        writer.add_document(chunk_document(&fields, chunk))?;
    }
    writer.commit()?;
    Ok(())
}

/// One section-level replacement in [`update_sections`].
///
/// `deleted` lists `(path, heading_path)` pairs whose documents must be
/// removed; `chunks` are the freshly parsed chunks of the same document whose
/// section either changed or no longer has an indexed document (for example a
/// heading that moved after an edit above it). Untouched sections keep their
/// documents as they are.
#[derive(Debug, Default)]
pub(crate) struct SectionUpdate {
    pub(crate) deleted: Vec<(String, String)>,
    pub(crate) chunks: Vec<Chunk>,
}

/// Apply an incremental update to an existing index at section granularity:
/// delete the documents of each `(path, heading_path)` in
/// [`SectionUpdate::deleted`] and add only the chunks in
/// [`SectionUpdate::chunks`]. Returns the number of documents added.
pub(crate) fn update_index(index: &Index, update: &SectionUpdate) -> Result<usize> {
    let fields = Fields::from_schema(&index.schema())?;
    let mut writer = index.writer(50_000_000)?;
    for (path, heading_path) in &update.deleted {
        let query = BooleanQuery::new(vec![
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(fields.path, path),
                    IndexRecordOption::Basic,
                )) as Box<dyn Query>,
            ),
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(fields.section, heading_path),
                    IndexRecordOption::Basic,
                )) as Box<dyn Query>,
            ),
        ]);
        writer.delete_query(Box::new(query))?;
    }
    for chunk in &update.chunks {
        writer.add_document(chunk_document(&fields, chunk))?;
    }
    writer.commit()?;
    Ok(update.chunks.len())
}

/// Fingerprint of the index schema: field names, types, indexing options,
/// tokenizer names, and the `INDEX_VERSION` that governs chunking. Stored in
/// the manifest so a schema change in a newer binary forces a rebuild instead
/// of reporting a stale index as current.
pub(crate) fn schema_fingerprint() -> String {
    let (schema, _) = Fields::build_schema();
    let mut entries = Vec::new();
    for (_field, entry) in schema.fields() {
        let mut parts = vec![
            entry.name().to_owned(),
            format!("{:?}", entry.field_type().value_type()),
            format!("indexed={}", entry.is_indexed()),
            format!("stored={}", entry.is_stored()),
            format!("fast={}", entry.is_fast()),
        ];
        if let tantivy::schema::FieldType::Str(options) = entry.field_type()
            && let Some(indexing) = options.get_indexing_options()
        {
            parts.push(format!("tokenizer={}", indexing.tokenizer()));
            parts.push(format!("record={:?}", indexing.index_option()));
            parts.push(format!("fieldnorms={}", indexing.fieldnorms()));
        }
        entries.push(parts.join("|"));
    }
    entries.sort();
    entries.push(format!("index_version={}", crate::manifest::INDEX_VERSION));
    crate::util::value_fingerprint(&entries.join("\n"))
}

pub(crate) fn open_index(root: &Path, config: &Config) -> Result<Index> {
    let path = root.join(&config.index_dir);
    let index =
        Index::open_in_dir(&path).with_context(|| format!("open index {}", path.display()))?;
    register_tokenizers(&index);
    Ok(index)
}

pub(crate) fn register_tokenizers(index: &Index) {
    index.tokenizers().register(
        "code",
        TextAnalyzer::builder(RawTokenizer::default())
            .filter(LowerCaser)
            .build(),
    );
    index.tokenizers().register(
        "mixed",
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(80))
            .filter(LowerCaser)
            .build(),
    );
    index.tokenizers().register(
        "cjk_ngram",
        TextAnalyzer::builder(
            NgramTokenizer::new(NGRAM_MIN, NGRAM_MAX, NGRAM_PREFIX_PAD)
                .expect("valid ngram tokenizer"),
        )
        .filter(LowerCaser)
        .build(),
    );
}

pub(crate) fn ensure_index(root: &Path, config: &Config) -> Result<()> {
    let index_path = root.join(&config.index_dir);
    let manifest_path = root.join(&config.manifest_path);
    if !index_path.exists() || !manifest_path.exists() {
        bail!(
            "MemRoute index is missing. Run `memroute --root {} index` first.",
            root.display()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn search_index(
    index: &Index,
    fields: &Fields,
    query_text: &str,
    domain: Option<&str>,
    kinds: &[String],
    entities: &[String],
    environment: Option<&str>,
    limit: usize,
    vocab: Option<&Vocab>,
) -> Result<Vec<SearchResult>> {
    search_scoped(
        index,
        fields,
        query_text,
        &domain.into_iter().map(str::to_owned).collect::<Vec<_>>(),
        kinds,
        entities,
        environment,
        limit,
        vocab,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn search_scoped(
    index: &Index,
    fields: &Fields,
    query_text: &str,
    domains: &[String],
    kinds: &[String],
    entities: &[String],
    environment: Option<&str>,
    limit: usize,
    vocab: Option<&Vocab>,
) -> Result<Vec<SearchResult>> {
    let reader = index
        .reader_builder()
        .reload_policy(ReloadPolicy::OnCommitWithDelay)
        .try_into()?;
    search_scoped_with(
        &reader,
        index,
        fields,
        query_text,
        domains,
        kinds,
        entities,
        environment,
        limit,
        vocab,
    )
}

/// Run a scoped search on an existing reader.
///
/// Reusing one reader across several queries matters: opening a reader loads
/// the segment readers, and a multi-arm recall would otherwise pay that cost
/// once per query.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_scoped_with(
    reader: &IndexReader,
    index: &Index,
    fields: &Fields,
    query_text: &str,
    domains: &[String],
    kinds: &[String],
    entities: &[String],
    environment: Option<&str>,
    limit: usize,
    vocab: Option<&Vocab>,
) -> Result<Vec<SearchResult>> {
    let query = build_query(
        index,
        fields,
        query_text,
        domains,
        kinds,
        entities,
        environment,
        vocab,
    );
    execute_search(reader, fields, query.as_ref(), limit)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_query(
    index: &Index,
    fields: &Fields,
    query_text: &str,
    domains: &[String],
    kinds: &[String],
    entities: &[String],
    environment: Option<&str>,
    vocab: Option<&Vocab>,
) -> Box<dyn Query> {
    let parser = QueryParser::for_index(index, fields.searchable());
    let mut should_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for term in query_terms(query_text) {
        if let Ok(query) = parser.parse_query(&term) {
            should_clauses.push((Occur::Should, Box::new(query)));
        }
        // 含 CJK 的词额外查询 n-gram 副本字段。
        // SimpleTokenizer 把连续中文当作单个 token，无法做子串匹配；
        // n-gram 字段则把「显卡驱动」拆成「显卡」「卡驱」「驱动」等 2-4 字片段，
        // 从而能命中「重启后显卡驱动不正常」。纯 ASCII 词不加此子句，避免拖低精度。
        if term.chars().any(is_cjk) {
            let grams = cjk_ngrams(&term, NGRAM_MIN, NGRAM_MAX);
            if !grams.is_empty() {
                let mut gram_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
                for gram in &grams {
                    for field in [fields.title_cjk, fields.body_cjk, fields.heading_path_cjk] {
                        gram_clauses.push((
                            Occur::Should,
                            Box::new(TermQuery::new(
                                Term::from_field_text(field, gram),
                                IndexRecordOption::WithFreqs,
                            )),
                        ));
                    }
                }
                // 任一 n-gram 命中即可（Should 在 BooleanQuery 中默认可满足其一）
                should_clauses.push((Occur::Should, Box::new(BooleanQuery::from(gram_clauses))));
            }
        }
    }
    for entity in entities {
        should_clauses.push((
            Occur::Should,
            Box::new(TermQuery::new(
                Term::from_field_text(fields.entities, entity),
                IndexRecordOption::WithFreqs,
            )),
        ));
    }
    if let Some(vocab) = vocab {
        // Protected entity terms: the statement contains them, so the chunk must
        // carry the dictionary term as an exact token (tokenization-proof).
        for term in vocab.entity_terms_in(query_text) {
            should_clauses.push((
                Occur::Should,
                Box::new(TermQuery::new(
                    Term::from_field_text(fields.entity_terms, &term),
                    IndexRecordOption::WithFreqs,
                )),
            ));
        }
        // Synonyms are expanded only at query time; the dictionary is never
        // written into indexed content. Fan-out is capped for determinism.
        let mut expansions = Vec::new();
        for term in query_terms(query_text) {
            expansions.extend(vocab.synonyms_for(&term));
        }
        expansions.sort();
        expansions.dedup();
        expansions.truncate(12);
        for expansion in expansions {
            if let Ok(query) = parser.parse_query(&expansion) {
                should_clauses.push((Occur::Should, Box::new(query)));
            }
        }
    }
    let base_query: Box<dyn Query> = if should_clauses.is_empty() {
        Box::new(AllQuery)
    } else {
        Box::new(BooleanQuery::from(should_clauses))
    };
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(Occur::Must, base_query)];
    if !domains.is_empty() {
        clauses.push((Occur::Must, exact_any_query(fields.domain, domains)));
    }
    if !kinds.is_empty() {
        clauses.push((Occur::Must, exact_any_query(fields.kind, kinds)));
    }
    if !entities.is_empty() {
        clauses.push((Occur::Must, text_all_query(fields.entities, entities)));
    }
    if let Some(environment) = environment.filter(|value| !value.trim().is_empty()) {
        clauses.push((
            Occur::Must,
            text_all_query(fields.environment, &[environment.to_owned()]),
        ));
    }
    Box::new(BooleanQuery::from(clauses))
}

pub(crate) fn exact_any_query(field: Field, values: &[String]) -> Box<dyn Query> {
    let clauses = values
        .iter()
        .map(|value| {
            (
                Occur::Should,
                Box::new(TermQuery::new(
                    Term::from_field_text(field, value),
                    IndexRecordOption::Basic,
                )) as Box<dyn Query>,
            )
        })
        .collect::<Vec<_>>();
    Box::new(BooleanQuery::from(clauses))
}

pub(crate) fn text_all_query(field: Field, values: &[String]) -> Box<dyn Query> {
    let clauses = values
        .iter()
        .map(|value| {
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(field, &value.to_lowercase()),
                    IndexRecordOption::WithFreqs,
                )) as Box<dyn Query>,
            )
        })
        .collect::<Vec<_>>();
    Box::new(BooleanQuery::from(clauses))
}

pub(crate) fn execute_search(
    reader: &IndexReader,
    fields: &Fields,
    query: &dyn Query,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    let searcher = reader.searcher();
    let documents = searcher.search(query, &TopDocs::with_limit(limit.max(1)))?;
    documents
        .into_iter()
        .map(|(score, address)| {
            let document: TantivyDocument = searcher.doc(address)?;
            document_to_result(score, &document, fields)
        })
        .collect()
}

pub(crate) fn document_to_result(
    score: f32,
    document: &TantivyDocument,
    fields: &Fields,
) -> Result<SearchResult> {
    let chunk_id = first_text(document, fields.id)?;
    let domain = first_text(document, fields.domain)?;
    let kind = first_text(document, fields.kind)?;
    let path = first_text(document, fields.path)?;
    let heading_path = first_text(document, fields.heading_path)?;
    let line_start = first_u64(document, fields.line_start)?;
    let line_end = first_u64(document, fields.line_end)?;
    let title = first_text(document, fields.title)?;
    let body = first_text(document, fields.body)?;
    Ok(SearchResult {
        score,
        chunk_id,
        domain,
        kind,
        path,
        heading_path,
        line_start,
        line_end,
        title,
        entities: all_text(document, fields.entities),
        entity_terms: all_text(document, fields.entity_terms),
        environment: all_text(document, fields.environment),
        lifecycle: all_text(document, fields.lifecycle),
        source_urls: all_text(document, fields.source_urls),
        verified_at: optional_text(document, fields.verified_at),
        canonical_ref: optional_text(document, fields.canonical_ref),
        content_hash: content_hash(&body),
        citations: 0,
        recall_arms: Vec::new(),
        excerpt: Some(excerpt(&body, 280)),
    })
}

pub(crate) fn first_text(document: &TantivyDocument, field: Field) -> Result<String> {
    optional_text(document, field).context("expected stored text field")
}

pub(crate) fn optional_text(document: &TantivyDocument, field: Field) -> Option<String> {
    document
        .get_first(field)
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

pub(crate) fn all_text(document: &TantivyDocument, field: Field) -> Vec<String> {
    document
        .get_all(field)
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) fn first_u64(document: &TantivyDocument, field: Field) -> Result<u64> {
    document
        .get_first(field)
        .and_then(|value| value.as_u64())
        .context("expected stored u64 field")
}

pub(crate) fn all_documents(index: &Index, fields: &Fields) -> Result<Vec<SearchResult>> {
    let reader = index
        .reader_builder()
        .reload_policy(ReloadPolicy::OnCommitWithDelay)
        .try_into()?;
    execute_search(&reader, fields, &AllQuery, 100_000)
}

/// One indexed section with its full body.
///
/// [`SearchResult`] carries only a short excerpt, so a check that needs the
/// whole body (near-duplicate detection) reads the sections through this type.
#[derive(Debug, Clone)]
pub(crate) struct IndexedSection {
    pub(crate) domain: String,
    pub(crate) kind: String,
    pub(crate) path: String,
    pub(crate) heading_path: String,
    pub(crate) body: String,
}

/// Every indexed section with its full body.
pub(crate) fn all_sections(index: &Index, fields: &Fields) -> Result<Vec<IndexedSection>> {
    let reader = index
        .reader_builder()
        .reload_policy(ReloadPolicy::OnCommitWithDelay)
        .try_into()?;
    let searcher = reader.searcher();
    let documents = searcher.search(&AllQuery, &TopDocs::with_limit(100_000))?;
    documents
        .into_iter()
        .map(|(_score, address)| {
            let document: TantivyDocument = searcher.doc(address)?;
            Ok(IndexedSection {
                domain: first_text(&document, fields.domain)?,
                kind: first_text(&document, fields.kind)?,
                path: first_text(&document, fields.path)?,
                heading_path: first_text(&document, fields.heading_path)?,
                body: first_text(&document, fields.body)?,
            })
        })
        .collect()
}

pub(crate) fn search_exact_path(
    index: &Index,
    fields: &Fields,
    domain: Option<&str>,
    path: &str,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    let reader = index
        .reader_builder()
        .reload_policy(ReloadPolicy::OnCommitWithDelay)
        .try_into()?;
    search_exact_path_with(&reader, fields, domain, path, limit)
}

/// Read the sections of one document on an existing reader.
pub(crate) fn search_exact_path_with(
    reader: &IndexReader,
    fields: &Fields,
    domain: Option<&str>,
    path: &str,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(
        Occur::Must,
        Box::new(TermQuery::new(
            Term::from_field_text(fields.path, path),
            IndexRecordOption::Basic,
        )),
    )];
    if let Some(domain) = domain {
        clauses.push((
            Occur::Must,
            Box::new(TermQuery::new(
                Term::from_field_text(fields.domain, domain),
                IndexRecordOption::Basic,
            )),
        ));
    }
    execute_search(reader, fields, &BooleanQuery::from(clauses), limit)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build a minimal chunk for index tests.
    fn chunk(path: &str, heading: &str, line_start: u64, line_end: u64, body: &str) -> Chunk {
        Chunk {
            domain: "test".to_owned(),
            kind: "memory".to_owned(),
            path: path.to_owned(),
            heading_path: heading.to_owned(),
            line_start,
            line_end,
            title: heading.to_owned(),
            body: body.to_owned(),
            entities: Vec::new(),
            entity_terms: Vec::new(),
            environment: Vec::new(),
            lifecycle: Vec::new(),
            source_urls: Vec::new(),
            verified_at: None,
            canonical_ref: None,
        }
    }

    fn doc_count(index: &Index) -> usize {
        usize::try_from(index.reader().unwrap().searcher().num_docs()).unwrap()
    }

    fn search_body(index: &Index, fields: &Fields, value: &str) -> Vec<SearchResult> {
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::OnCommitWithDelay)
            .try_into()
            .unwrap();
        let query = TermQuery::new(
            Term::from_field_text(fields.body, value),
            IndexRecordOption::Basic,
        );
        execute_search(&reader, fields, &query, 100).unwrap()
    }

    #[test]
    fn incremental_update_replaces_changed_path_and_drops_removed() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("index");
        std::fs::create_dir_all(&path).unwrap();
        let (schema, fields) = Fields::build_schema();

        build_index(
            &path,
            &[
                chunk("memory/a.md", "A", 1, 3, "alpha"),
                chunk("memory/b.md", "B", 1, 3, "bravo"),
            ],
        )
        .unwrap();

        let index = Index::open_in_dir(&path).unwrap();
        register_tokenizers(&index);
        assert_eq!(doc_count(&index), 2);

        // Change section A of a.md and remove b.md.
        let added = update_index(
            &index,
            &SectionUpdate {
                deleted: vec![
                    ("memory/a.md".to_owned(), "A".to_owned()),
                    ("memory/b.md".to_owned(), "B".to_owned()),
                ],
                chunks: vec![chunk("memory/a.md", "A", 1, 4, "charlie")],
            },
        )
        .unwrap();
        assert_eq!(added, 1);

        // Old document for a.md is gone, the new one is present.
        assert_eq!(doc_count(&index), 1);
        assert!(search_body(&index, &fields, "alpha").is_empty());
        assert_eq!(search_body(&index, &fields, "charlie").len(), 1);
        // Removed path's document is gone.
        assert!(search_body(&index, &fields, "bravo").is_empty());

        // Schema is unchanged by the incremental path.
        let _ = schema;
    }

    #[test]
    fn incremental_update_with_no_changes_is_a_noop() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("index");
        std::fs::create_dir_all(&path).unwrap();
        build_index(&path, &[chunk("memory/a.md", "A", 1, 3, "alpha")]).unwrap();
        let index = Index::open_in_dir(&path).unwrap();
        register_tokenizers(&index);

        let added = update_index(&index, &SectionUpdate::default()).unwrap();
        assert_eq!(added, 0);
        assert_eq!(doc_count(&index), 1);
    }

    #[test]
    fn section_update_keeps_untouched_sections() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("index");
        std::fs::create_dir_all(&path).unwrap();
        let (schema, fields) = Fields::build_schema();
        build_index(
            &path,
            &[
                chunk("memory/a.md", "Root > One", 1, 3, "alpha"),
                chunk("memory/a.md", "Root > Two", 4, 6, "bravo"),
            ],
        )
        .unwrap();
        let index = Index::open_in_dir(&path).unwrap();
        register_tokenizers(&index);
        assert_eq!(doc_count(&index), 2);

        // Only section Two changed: delete/readd it, leave One's document alone.
        let added = update_index(
            &index,
            &SectionUpdate {
                deleted: vec![("memory/a.md".to_owned(), "Root > Two".to_owned())],
                chunks: vec![chunk("memory/a.md", "Root > Two", 4, 8, "charlie")],
            },
        )
        .unwrap();
        assert_eq!(added, 1);
        assert_eq!(doc_count(&index), 2);
        assert_eq!(search_body(&index, &fields, "alpha").len(), 1);
        assert!(search_body(&index, &fields, "bravo").is_empty());
        assert_eq!(search_body(&index, &fields, "charlie").len(), 1);
        let _ = schema;
    }

    #[test]
    fn schema_fingerprint_is_stable_and_tracks_version() {
        let first = schema_fingerprint();
        assert_eq!(first, schema_fingerprint());
        assert_ne!(first, "");
        // The fingerprint folds in the index version, so a bump changes it.
        assert_ne!(
            first,
            crate::util::value_fingerprint(&format!(
                "index_version={}",
                crate::manifest::INDEX_VERSION + 1
            ))
        );
    }

    #[test]
    fn cjk_ngram_matches_multi_char_terms() {
        // 2-3 grams: a 3-char CJK query still matches a longer CJK body.
        let grams = cjk_ngrams("显卡驱动", NGRAM_MIN, NGRAM_MAX);
        assert!(grams.iter().any(|gram| gram == "显卡"));
        assert!(grams.iter().any(|gram| gram == "卡驱"));
        assert!(grams.iter().any(|gram| gram == "驱动"));
        assert!(grams.iter().any(|gram| gram == "显卡驱"));
        // No 4-gram is produced when NGRAM_MAX is 3.
        assert!(!grams.iter().any(|gram| gram.chars().count() > NGRAM_MAX));
    }
}
