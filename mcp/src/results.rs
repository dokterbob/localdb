//! Tool results: the typed payload of each tool, and the two envelopes every
//! tool answers with.
//!
//! Each payload struct is both what a tool serializes and what its advertised
//! `outputSchema` is generated from (`handler.rs`), so the two describe the
//! same JSON. Field order is the order clients see. See
//! specs/05-surfaces.md §4.

use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Serialize;

use localdb_core::{
    citation::{Citation, CitationStore},
    metadata::{serialize_emitted, Metadata},
    types::Span,
    DocumentInfo,
};

/// Build a successful result: `payload` as `structuredContent`, and the same
/// JSON, compact, as the single text block.
pub(crate) fn success(payload: &impl Serialize) -> CallToolResult {
    match serde_json::to_value(payload) {
        Ok(value) => CallToolResult::structured(value),
        Err(e) => typed_error("internal", format!("failed to serialize tool result: {e}")),
    }
}

/// Build a tool-level error with a machine-readable code and message.
///
/// The single text block holds compact `{"error":{"code","message"}}`. There
/// is no `structuredContent`: it would have to conform to the tool's
/// `outputSchema`, which describes successful results only.
/// Use `localdb_core::Error::code()` for the code when mapping a domain error.
pub(crate) fn typed_error(code: &str, message: impl Into<String>) -> CallToolResult {
    let body = serde_json::json!({
        "error": {
            "code": code,
            "message": message.into(),
        }
    });
    CallToolResult::error(vec![ContentBlock::text(body.to_string())])
}

/// Result of `search`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchResult {
    /// Matching passages in ranked order.
    pub citations: Vec<Citation>,
    /// Distinct occurrences in the retrieved pool.
    pub total_candidates: usize,
    /// Passage groups in the retrieved pool, before `limit`.
    pub total_results: usize,
}

/// Result of `get_document`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DocumentResult {
    pub resource_id: String,
    pub uri: String,
    pub title: Option<String>,
    /// The document's own claimed date, as its source expressed it.
    pub date_original: Option<String>,
    /// `date_original` normalized to ISO 8601.
    pub date_parsed: Option<String>,
    pub store: CitationStore,
    pub provenance: DocumentProvenance,
    #[serde(serialize_with = "serialize_emitted")]
    pub metadata: Metadata,
    pub chunk_count: usize,
    /// Normalized text of the whole document.
    pub text: String,
}

/// Where and when a document's stored text was acquired.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DocumentProvenance {
    /// Acquisition time (RFC 3339).
    pub fetched_at: String,
    /// blake3 hash of the normalized text.
    pub content_hash: String,
    /// When the store last wrote this document.
    pub index_updated_at: Option<String>,
}

/// Result of `get_chunks`: one page of a document's chunks.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChunksResult {
    pub resource_id: String,
    pub uri: String,
    pub title: Option<String>,
    pub store: CitationStore,
    pub total_chunks: usize,
    /// Position of the first returned chunk among all of the document's.
    pub offset: usize,
    pub limit: usize,
    pub returned: usize,
    /// Index of the anchor within `chunks`; null without an anchor.
    pub anchor_index: Option<usize>,
    pub chunks: Vec<ChunkSummary>,
}

/// One chunk of a document.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChunkSummary {
    pub chunk_id: String,
    pub block_seq: u32,
    pub seq_in_block: u32,
    pub block_kind: Option<String>,
    pub span: Span,
    pub heading_path: Vec<String>,
    pub text: String,
}

/// Result of `list_stores`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StoresResult {
    pub stores: Vec<StoreSummary>,
}

/// One store and its size.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StoreSummary {
    pub id: String,
    pub name: String,
    /// `private` or `shared`.
    pub visibility: String,
    pub chunk_count: u64,
    pub document_count: u64,
}

/// Result of `list_documents`: one page of a store's documents.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DocumentsResult {
    pub store: CitationStore,
    /// Documents matching the request across all pages.
    pub total: u64,
    pub offset: usize,
    pub limit: usize,
    pub returned: usize,
    pub documents: Vec<DocumentInfo>,
}
