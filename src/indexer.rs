use std::path::Path;
use tantivy::schema::*;
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{doc, query::QueryParser, Index, IndexWriter, Searcher, Term};

use crate::resources;

// Re-export tantivy types
pub use tantivy::IndexReader;

/// Search scope: filename, path, content
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchScope {
    pub filename: bool,
    pub path: bool,
    pub content: bool,
}

impl SearchScope {
    /// True if no fields selected (search all)
    pub fn is_empty_selection(&self) -> bool {
        !(self.filename || self.path || self.content)
    }
}

/// Char-level 1-gram tokenizer
#[derive(Clone)]
struct Ngram1Tokenizer;

impl Ngram1Tokenizer {
    fn new() -> Self {
        Ngram1Tokenizer
    }
}

impl Tokenizer for Ngram1Tokenizer {
    type TokenStream<'a> = Ngram1TokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let mut tokens = Vec::new();
        let mut pos = 0;

        for (byte_idx, c) in text.char_indices() {
            // Skip whitespace
            if c.is_whitespace() {
                continue;
            }
            // ASCII lowercase for case-insensitive
            let char_str = if c.is_ascii_alphabetic() {
                c.to_ascii_lowercase().to_string()
            } else {
                c.to_string()
            };

            tokens.push(Token {
                offset_from: byte_idx,
                offset_to: byte_idx + c.len_utf8(),
                position: pos,
                position_length: 1,
                text: char_str,
            });
            pos += 1;
        }

        Ngram1TokenStream {
            tokens: tokens.into_iter(),
            current: Token::default(),
        }
    }
}

struct Ngram1TokenStream {
    tokens: std::vec::IntoIter<Token>,
    current: Token,
}

impl TokenStream for Ngram1TokenStream {
    fn advance(&mut self) -> bool {
        if let Some(token) = self.tokens.next() {
            self.current = token;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.current
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.current
    }
}

/// Snippet segment for highlighting
#[derive(Debug, Clone, Default)]
pub struct SnippetSegment {
    pub text: String,
    pub is_keyword: bool,
}

/// Search result (relative path, no drive letter)
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub relative_path: String,
    pub title: String,
    pub modified: u64,
    pub size: u64,
    pub score: f32,
    pub snippet_segments: Vec<SnippetSegment>,
}

pub struct DriveIndexer {
    pub index: Index,
    pub reader: IndexReader,
    pub writer: Option<IndexWriter>, // Option for explicit close
    pub schema: Schema,
}

// SAFETY: DriveIndexer protected by Mutex, writer single-threaded
unsafe impl Send for DriveIndexer {}
unsafe impl Sync for DriveIndexer {}

impl DriveIndexer {
    /// Build the canonical index schema (shared by read-write and read-only open).
    fn build_schema() -> Schema {
        let mut schema_builder = Schema::builder();

        // path: STRING for exact delete + storage
        schema_builder.add_text_field("path", STORED | STRING);

        // path_text: ngram1 tokenized path for search (no storage)
        let path_text_indexing = TextFieldIndexing::default()
            .set_tokenizer("ngram1")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions);
        let path_text_options = TextOptions::default()
            .set_indexing_options(path_text_indexing);
        schema_builder.add_text_field("path_text", path_text_options);

        // title: ngram1 tokenized, stored
        let title_indexing = TextFieldIndexing::default()
            .set_tokenizer("ngram1")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions);
        let title_options = TextOptions::default()
            .set_stored()
            .set_indexing_options(title_indexing);
        schema_builder.add_text_field("title", title_options);

        // content: ngram1 tokenized, stored for snippet
        let content_indexing = TextFieldIndexing::default()
            .set_tokenizer("ngram1")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions);
        let content_options = TextOptions::default()
            .set_stored() // Stored for snippet extraction
            .set_indexing_options(content_indexing);
        schema_builder.add_text_field("content", content_options);

        // snippet: preview, stored only
        schema_builder.add_text_field("snippet", STORED);

        schema_builder.add_u64_field("modified", STORED);
        schema_builder.add_u64_field("size", STORED);
        schema_builder.build()
    }

    pub fn new(index_dir: &Path) -> tantivy::Result<Self> {
        let schema = Self::build_schema();

        let index = if index_dir.join("meta.json").exists() {
            // Schema version check: v10 = path_text field
            let version_path = index_dir.join(".schema_version");
            let needs_rebuild = match std::fs::read_to_string(&version_path) {
                Ok(v) => v.trim() != "10",
                Err(_) => true,
            };

            if needs_rebuild {
                println!("[INFO] Old index schema detected, rebuilding index directory...");
                std::fs::remove_dir_all(index_dir)?;
                std::fs::create_dir_all(index_dir)?;
                let idx = Index::create_in_dir(index_dir, schema.clone())?;
                // Write version marker
                std::fs::write(&version_path, "10")?;
                idx
            } else {
                Index::open_in_dir(index_dir)?
            }
        } else {
            std::fs::create_dir_all(index_dir)?;
            let idx = Index::create_in_dir(index_dir, schema.clone())?;
            // Write version marker for new index
            let version_path = index_dir.join(".schema_version");
            std::fs::write(&version_path, "10").ok();
            idx
        };

        // Register ngram1 tokenizer before creating writer/reader
        index
            .tokenizers()
            .register("ngram1", Ngram1Tokenizer::new());

        let writer_threads = resources::cpu_plan().index_writer_threads;
        println!("[resources] Tantivy writer uses {} index thread(s)", writer_threads);
        let writer = index.writer_with_num_threads(writer_threads, 50_000_000)?;
        let reader = index
            .reader_builder()
            .reload_policy(tantivy::ReloadPolicy::Manual)
            .try_into()?;

        Ok(Self {
            index,
            reader,
            writer: Some(writer),
            schema,
        })
    }

    /// Open an existing index read-only: no `IndexWriter`, no lock acquisition.
    /// Used by the standalone CLI mode so it can search while the GUI (which
    /// holds the write lock) is running. Never creates or rebuilds the index.
    /// Fails when the index directory doesn't exist yet.
    pub fn open_readonly(index_dir: &Path) -> tantivy::Result<Self> {
        if !index_dir.join("meta.json").exists() {
            return Err(tantivy::TantivyError::IoError(std::sync::Arc::new(
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("index not found: {}", index_dir.display()),
                ),
            )));
        }
        let schema = Self::build_schema();
        let index = Index::open_in_dir(index_dir)?;
        index
            .tokenizers()
            .register("ngram1", Ngram1Tokenizer::new());
        let reader = index
            .reader_builder()
            .reload_policy(tantivy::ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            reader,
            writer: None,
            schema,
        })
    }

    /// Explicitly close writer, wait for merge threads
    #[allow(dead_code)]
    pub fn close(&mut self) {
        if let Some(mut writer) = self.writer.take() {
            let _ = writer.commit();
            // Drop calls wait_merging_threads
        }
    }

    /// Force close writer, skip merge (for drive removal, avoids SIGSEGV)
    pub fn force_close(&mut self) {
        if let Some(writer) = self.writer.take() {
            std::mem::forget(writer);
        }
    }

    /// Commit pending writes, skip merge wait
    pub fn commit_and_forget(&mut self) {
        if let Some(mut writer) = self.writer.take() {
            let _ = writer.commit();
            std::mem::forget(writer);
        }
    }

    pub fn add_or_update(
        &mut self,
        relative_path: &str,
        title: &str,
        content: &str,
        modified: u64,
        size: u64,
    ) -> tantivy::Result<()> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| tantivy::TantivyError::SchemaError("Writer closed".to_string()))?;

        let path_field = self.schema.get_field("path").unwrap();
        let path_text_field = self.schema.get_field("path_text").unwrap();
        let title_field = self.schema.get_field("title").unwrap();
        let content_field = self.schema.get_field("content").unwrap();
        let snippet_field = self.schema.get_field("snippet").unwrap();
        let modified_field = self.schema.get_field("modified").unwrap();
        let size_field = self.schema.get_field("size").unwrap();

        // Delete old doc first (incremental update)
        writer.delete_term(Term::from_field_text(path_field, relative_path));

        // Preview: first 500 chars
        let snippet: String = content.chars().take(500).collect();

        let doc = doc!(
            path_field => relative_path,
            path_text_field => relative_path,
            title_field => title,
            content_field => content,
            snippet_field => snippet,
            modified_field => modified,
            size_field => size,
        );

        writer.add_document(doc)?;
        // No auto-commit; caller batches and commits once
        Ok(())
    }

    /// Delete doc by path
    pub fn delete(&mut self, relative_path: &str) -> tantivy::Result<()> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| tantivy::TantivyError::SchemaError("Writer closed".to_string()))?;

        let path_field = self.schema.get_field("path").unwrap();
        writer.delete_term(Term::from_field_text(path_field, relative_path));

        // No auto-commit; caller batches and commits once
        Ok(())
    }

    /// Commit all pending writes (call once after batch)
    pub fn commit(&mut self) -> tantivy::Result<()> {
        if let Some(writer) = self.writer.as_mut() {
            writer.commit()?;
        }
        Ok(())
    }

    /// Reload reader to see latest commits
    pub fn reload(&self) -> tantivy::Result<()> {
        self.reader.reload()
    }

    /// Search with external Searcher (caller reloads first to avoid long lock)
    ///
    /// `scope` selects query fields: filename/path/content; empty = search all three.
    pub fn search_with_searcher(
        &self,
        searcher: &Searcher,
        keyword: &str,
        limit: usize,
        scope: &SearchScope,
    ) -> tantivy::Result<Vec<SearchResult>> {
        let path_field = self.schema.get_field("path").unwrap();
        let path_text_field = self.schema.get_field("path_text").unwrap();
        let title_field = self.schema.get_field("title").unwrap();
        let content_field = self.schema.get_field("content").unwrap();
        let modified_field = self.schema.get_field("modified").unwrap();
        let size_field = self.schema.get_field("size").unwrap();

        // Select query fields by scope: filename→title, path→path_text, content→content
        let mut query_fields = Vec::new();
        if scope.filename {
            query_fields.push(title_field);
        }
        if scope.path {
            query_fields.push(path_text_field);
        }
        if scope.content {
            query_fields.push(content_field);
        }
        // Empty → search all three fields (legacy default)
        if query_fields.is_empty() {
            query_fields.extend_from_slice(&[path_text_field, title_field, content_field]);
        }

        // Query only scope-selected fields
        let mut query_parser = QueryParser::for_index(&self.index, query_fields);
        query_parser.set_conjunction_by_default();

        let query = query_parser.parse_query(keyword)?;

        // Limit results via TopDocs to avoid excess processing
        let top_docs = searcher.search(
            &query,
            &tantivy::collector::TopDocs::with_limit(limit.min(1000)),
        )?;

        // Sanitized keywords for snippet highlighting (quotes stripped,
        // pure-punctuation tokens dropped)
        let keywords_owned = highlight_keywords(keyword);
        let keywords: Vec<&str> = keywords_owned.iter().map(|s| s.as_str()).collect();

        let mut results = Vec::new();
        // Cap processed docs to prevent lag
        for (score, doc_address) in top_docs.into_iter().take(1000) {
            let doc: tantivy::TantivyDocument = searcher.doc(doc_address)?;
            let relative_path = doc
                .get_first(path_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let title = doc
                .get_first(title_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let modified = doc
                .get_first(modified_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let size = doc
                .get_first(size_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);

            // Use full content for snippet extraction to match all positions
            let full_content = doc
                .get_first(content_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // Snippet follows scope: content→full, filename→title,
            // path→relative_path; empty (=all) defaults to content
            let snippet_source: &str = if scope.content {
                &full_content
            } else if scope.filename {
                &title
            } else if scope.path {
                &relative_path
            } else {
                &full_content
            };
            let snippet_segments = extract_snippet(snippet_source, &keywords);

            results.push(SearchResult {
                relative_path,
                title,
                modified,
                size,
                score,
                snippet_segments,
            });
        }

        Ok(results)
    }

    /// Get full indexed content by path (for popup view)
    /// Returns (title, content)
    ///
    /// Note: does not call reader.reload() — reload touches mmap, causes SIGSEGV
    /// when drive is removed. Caller should verify drive via check_available first.
    pub fn get_content_by_path(&self, relative_path: &str) -> Option<(String, String)> {
        let searcher = self.reader.searcher();

        let path_field = self.schema.get_field("path").unwrap();
        let title_field = self.schema.get_field("title").unwrap();
        let content_field = self.schema.get_field("content").unwrap();

        let query = tantivy::query::TermQuery::new(
            Term::from_field_text(path_field, relative_path),
            tantivy::schema::IndexRecordOption::Basic,
        );

        let docs = searcher
            .search(&query, &tantivy::collector::TopDocs::with_limit(1))
            .ok()?;

        if let Some((_score, doc_address)) = docs.first() {
            let doc: tantivy::TantivyDocument = searcher.doc(*doc_address).ok()?;
            let title = doc
                .get_first(title_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let content = doc
                .get_first(content_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            return Some((title, content));
        }
        None
    }

}

/// Extract highlightable keywords from the raw query string.
/// - Strips surrounding quotes/brackets (quoted phrases like `"foo bar"` must
///   highlight the inner text, not the literal quote characters)
/// - Drops pure-punctuation tokens (".", "..", "...", "//" etc.) — they only
///   produce noise highlights (e.g. a yellow "...")
pub fn highlight_keywords(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in query.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}')
        });
        if trimmed.is_empty() {
            continue;
        }
        // Require at least one alphanumeric char
        if !trimmed.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        let owned = trimmed.to_string();
        if !out.contains(&owned) {
            out.push(owned);
        }
    }
    out
}

/// Extract snippet with keyword matches, prioritize matched regions
/// Strategy: show first 2 matches + context (char-indexed to avoid UTF-8 boundary issues)
fn extract_snippet(content: &str, keywords: &[&str]) -> Vec<SnippetSegment> {
    if content.is_empty() {
        return vec![SnippetSegment::default()];
    }

    // println!(" >>> content: {}", content);

    // Convert to char array for easy indexing
    let chars: Vec<char> = content.chars().collect();
    let chars_lower: Vec<char> = content.to_lowercase().chars().collect();

    // Find all keyword matches (char-level indices)
    let mut matches: Vec<(usize, usize)> = Vec::new(); // (char_start, char_end)

    for kw in keywords {
        // Skip empty / whitespace-only / pure-punctuation keywords
        // (".", "...", "//" etc. would highlight every punctuation run)
        let trimmed = kw.trim();
        if trimmed.is_empty() || !trimmed.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }

        let kw_chars: Vec<char> = trimmed.to_lowercase().chars().collect();
        let kw_len = kw_chars.len();

        // Keyword longer than content: no match possible
        if kw_len == 0 || kw_len > chars_lower.len() {
            continue;
        }

        // Sliding window search
        for i in 0..=chars_lower.len() - kw_len {
            if &chars_lower[i..i + kw_len] == kw_chars.as_slice() {
                matches.push((i, i + kw_len));
            }
        }
    }

    if matches.is_empty() {
        // No match: return first 150 chars
        let preview_len = 150.min(chars.len());
        let text: String = chars[..preview_len].iter().collect();
        let mut segments = vec![SnippetSegment {
            text: text.replace('\n', " ").replace('\r', " "),
            is_keyword: false,
        }];
        if chars.len() > 150 {
            segments.push(SnippetSegment {
                text: "...".to_string(),
                is_keyword: false,
            });
        }
        return segments;
    }

    // Sort and merge overlapping matches
    matches.sort_by_key(|m| m.0);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in matches {
        if merged.is_empty() {
            merged.push((start, end));
        } else {
            let last = merged.last_mut().unwrap();
            if start <= last.1 {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
    }

    // Up to 20 matches may be highlighted in one snippet
    const MAX_SNIPPET_MATCHES: usize = 20;

    let selected = &merged[..merged.len().min(MAX_SNIPPET_MATCHES)];
    let context_len = 40; // Context chars on each side

    // Build a context window per match, merging overlapping /
    // near-adjacent windows (short files: windows overlap and would
    // otherwise print the same content twice). No length cap — the UI
    // clips overflow horizontally.
    let mut windows: Vec<(usize, usize)> = Vec::new();
    for &(match_start, match_end) in selected {
        let window_start = match_start.saturating_sub(context_len);
        let window_end = (match_end + context_len).min(chars.len());
        if let Some(last) = windows.last_mut() {
            // Overlapping, or gap too small to be worth an ellipsis
            if window_start <= last.1.saturating_add(8) {
                last.1 = last.1.max(window_end);
                continue;
            }
        }
        windows.push((window_start, window_end));
    }

    // Matches beyond the 20-match cap are not shown
    let omitted = merged.len() > selected.len();

    let mut segments = Vec::new();

    for (widx, &(window_start, window_end)) in windows.iter().enumerate() {
        // Separator between disjoint windows
        if widx > 0 {
            segments.push(SnippetSegment {
                text: " ... ".to_string(),
                is_keyword: false,
            });
        }

        // Prefix ellipsis
        if window_start > 0 {
            segments.push(SnippetSegment {
                text: "...".to_string(),
                is_keyword: false,
            });
        }

        // Emit every match inside this window together with its context
        let mut cursor = window_start;
        for &(match_start, match_end) in selected {
            if match_end <= window_start || match_start >= window_end {
                continue; // Match outside this window
            }
            let match_start = match_start.max(window_start);
            let match_end = match_end.min(window_end);

            // Context before match (keep spaces so words don't glue together)
            if cursor < match_start {
                let text: String = chars[cursor..match_start].iter().collect();
                let clean = text.replace('\n', " ").replace('\r', " ");
                if !clean.trim().is_empty() {
                    segments.push(SnippetSegment {
                        text: clean,
                        is_keyword: false,
                    });
                }
            }

            // Matched keyword (highlighted)
            let matched: String = chars[match_start..match_end].iter().collect();
            segments.push(SnippetSegment {
                text: matched,
                is_keyword: true,
            });
            cursor = match_end;
        }

        // Trailing context inside the window
        if cursor < window_end {
            let text: String = chars[cursor..window_end].iter().collect();
            let clean = text.replace('\n', " ").replace('\r', " ");
            if !clean.trim().is_empty() {
                segments.push(SnippetSegment {
                    text: clean,
                    is_keyword: false,
                });
            }
        }

        // Suffix ellipsis: truncated content, or more matches omitted
        let is_last_window = widx == windows.len() - 1;
        if window_end < chars.len() || (is_last_window && omitted) {
            segments.push(SnippetSegment {
                text: "...".to_string(),
                is_keyword: false,
            });
        }
    }

    if segments.is_empty() {
        segments.push(SnippetSegment::default());
    }

    // Merge consecutive ellipses
    let mut merged_segments: Vec<SnippetSegment> = Vec::new();
    for seg in segments {
        if seg.text == "..." || seg.text == " ... " {
            // Check if previous segment is also ellipsis
            if let Some(last) = merged_segments.last() {
                if last.text == "..." || last.text == " ... " {
                    // Skip consecutive ellipses
                    continue;
                }
            }
        }
        merged_segments.push(seg);
    }

    merged_segments
}