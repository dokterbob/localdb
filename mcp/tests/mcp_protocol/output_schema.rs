//! Real results of every tool, validated against the `outputSchema` the
//! server advertises for it.

use std::collections::HashMap;

use rmcp::service::{RoleClient, RunningService};
use serde_json::{json, Value};

use localdb_core::{
    metadata::{
        ConversationMetadata, DocumentMetadata, DublinCoreMetadata, Metadata, TranscriptionMetadata,
    },
    store::{ChunkRecord, FakeStore, RetrievalStore},
    types::Span,
    FakeEmbedder,
};
use mcp::{AvailableStore, StoreDescriptor};

use crate::harness::{call_tool, client_for, handler_with_stores};
use crate::support::json_of;

/// Every Dublin Core field set.
fn full_dublin_core() -> DublinCoreMetadata {
    let some = |value: &str| Some(value.to_string());
    let list = |value: &str| vec![value.to_string()];
    DublinCoreMetadata {
        title: some("Title"),
        creator: list("Ada"),
        subject: list("subject"),
        description: some("description"),
        publisher: some("publisher"),
        contributor: list("Bob"),
        date: some("2026-01"),
        date_source: some("front-matter"),
        r#type: some("Text"),
        format: some("text/markdown"),
        identifier: some("identifier"),
        source: some("source"),
        language: some("en"),
        relation: list("relation"),
        coverage: some("coverage"),
        rights: some("rights"),
    }
}

/// Each kind of metadata, with every optional field null and with every
/// field set.
fn every_metadata() -> Vec<Metadata> {
    vec![
        Metadata::default(),
        Metadata::Document(DocumentMetadata {
            dublin_core: full_dublin_core(),
            page_count: Some(3),
            word_count: Some(1200),
        }),
        Metadata::Conversation(ConversationMetadata::default()),
        Metadata::Conversation(ConversationMetadata {
            dublin_core: full_dublin_core(),
            platform: Some("chat".to_string()),
            message_count: Some(7),
            date_range: Some(("2026-01-01".to_string(), "2026-01-02".to_string())),
        }),
        Metadata::Transcription(TranscriptionMetadata::default()),
        Metadata::Transcription(TranscriptionMetadata {
            dublin_core: full_dublin_core(),
            duration_ms: Some(90_000),
            speakers: vec!["Ada".to_string()],
            media_uri: Some("file:///talk.mp3".to_string()),
        }),
    ]
}

/// One single-chunk document. Every chunk shares a stored vector, so a
/// default search groups all of them.
fn document(id: &str, text: &str, metadata: Metadata) -> ChunkRecord {
    ChunkRecord {
        id: format!("chunk-{id}"),
        resource_id: format!("doc-{id}"),
        store_id: "store-1".to_string(),
        text: text.to_string(),
        span: Span::new(0, text.len()),
        heading_path: vec![],
        embedding: vec![0.8, 0.2, 0.1, 0.5],
        policy_version: "v1".to_string(),
        fetched_at: "2026-06-10T12:00:00Z".to_string(),
        modified_at: None,
        content_hash: "hash".to_string(),
        origin_store: "store-1".to_string(),
        source_id: "source-1".to_string(),
        ingestor_kind: "path".to_string(),
        mime: None,
        uri: format!("file:///docs/{id}.md"),
        metadata,
        block_seq: 0,
        seq_in_block: 0,
        block_kind: None,
        page: None,
        window_block_seqs: vec![],
        date_original: None,
        date_parsed: None,
        external_id: None,
        external_etag: None,
    }
}

/// One document per metadata value, then copies that exercise passage
/// grouping: a text owner, a reference to it, and an exact copy.
fn corpus() -> Vec<ChunkRecord> {
    let mut chunks: Vec<ChunkRecord> = every_metadata()
        .into_iter()
        .enumerate()
        .map(|(i, metadata)| document(&format!("kind-{i}"), "shared passage", metadata))
        .collect();
    chunks.push(document("owner", "variant passage", Metadata::default()));
    chunks.push(document(
        "reference",
        "variant passage",
        Metadata::default(),
    ));
    chunks.push(ChunkRecord {
        heading_path: vec!["Chapter".to_string()],
        mime: Some("application/pdf".to_string()),
        modified_at: Some("2026-06-10T12:00:00Z".to_string()),
        block_kind: Some("text".to_string()),
        page: Some(4),
        window_block_seqs: vec![0, 1],
        date_original: Some("June 2026".to_string()),
        date_parsed: Some("2026-06-01".to_string()),
        ..document("populated", "shared passage", Metadata::default())
    });
    chunks
}

/// A client over one store holding `chunks`, plus the schema each tool
/// advertises.
struct Fixture {
    client: RunningService<RoleClient, ()>,
    schemas: HashMap<String, Value>,
}

impl Fixture {
    async fn new(chunks: Vec<ChunkRecord>) -> Self {
        let store = std::sync::Arc::new(FakeStore::new());
        store.upsert_chunks(chunks).await.unwrap();
        let descriptor = StoreDescriptor {
            id: "store-1".to_string(),
            name: "notes".to_string(),
            visibility: "private".to_string(),
        };
        let handler = handler_with_stores(
            vec![AvailableStore::from_arc(descriptor, store)],
            std::sync::Arc::new(FakeEmbedder::new(4)),
            false,
        );
        let client = client_for(handler).await;
        let tools = client.list_tools(None).await.unwrap().tools;
        let schemas = tools
            .into_iter()
            .map(|tool| {
                let schema = tool.output_schema.expect("an outputSchema");
                (tool.name.to_string(), Value::Object((*schema).clone()))
            })
            .collect();
        Self { client, schemas }
    }

    /// Call `tool` and validate its result twice: against the advertised
    /// schema, and against the same schema closed to undeclared properties,
    /// so a field the schema fails to mention is caught too.
    async fn call(&self, tool: &'static str, arguments: Value) -> Value {
        let result = call_tool(&self.client, tool, arguments).await.unwrap();
        assert_eq!(result.is_error, Some(false), "{tool}: {result:?}");
        let body = json_of(&result);
        let advertised = &self.schemas[tool];
        for schema in [advertised.clone(), closed(advertised.clone())] {
            let validator = jsonschema::validator_for(&schema).expect("a valid JSON Schema");
            let errors: Vec<String> = validator
                .iter_errors(&body)
                .map(|e| format!("{}: {e}", e.instance_path()))
                .collect();
            assert!(errors.is_empty(), "{tool}: {errors:#?}\n{body:#}");
        }
        body
    }
}

/// `schema` with every object schema rejecting properties it does not list.
///
/// The per-kind metadata definitions stay open: each is only referenced by
/// the `Metadata` variant that adds `kind` to it, and that variant is closed.
fn closed(mut schema: Value) -> Value {
    match &mut schema {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if !key.ends_with("Metadata") || key == "Metadata" {
                    *value = closed(value.take());
                }
            }
            if map.contains_key("properties") {
                map.insert("unevaluatedProperties".to_string(), json!(false));
            }
        }
        Value::Array(items) => {
            for item in items {
                *item = closed(item.take());
            }
        }
        _ => {}
    }
    schema
}

/// `metadata` as every tool writes it: only fields that have a value, which
/// still read back as one of the corpus's metadata values.
fn assert_emitted(metadata: &Value) {
    for (name, value) in metadata.as_object().expect("a metadata object") {
        assert!(!value.is_null() && value != &json!([]), "{name}: {value}");
    }
    let read: Metadata = serde_json::from_value(metadata.clone()).unwrap();
    assert!(every_metadata().contains(&read), "{metadata}");
}

#[tokio::test]
async fn search_results_conform() {
    let fixture = Fixture::new(corpus()).await;

    let grouped = fixture.call("search", json!({ "query": "passage" })).await;
    let duplicates = grouped["citations"][0]["duplicates"].as_array().unwrap();
    let any = |test: fn(&Value) -> bool| duplicates.iter().any(|d| test(&d["citation"]));
    assert!(any(|c| c.get("snippet_ref").is_some()), "{grouped:#}");
    assert!(any(|c| c.get("snippet").is_some()), "{grouped:#}");
    assert!(any(|c| c.get("metadata").is_none()), "{grouped:#}");
    assert!(any(|c| c.get("metadata").is_some()), "{grouped:#}");
    assert_emitted(&grouped["citations"][0]["metadata"]);
    for duplicate in duplicates {
        let metadata = duplicate["citation"].get("metadata");
        metadata.into_iter().for_each(assert_emitted);
    }

    let flat = fixture
        .call("search", json!({ "query": "passage", "dedup": "off" }))
        .await;
    let citations = flat["citations"].as_array().unwrap();
    assert_eq!(citations.len(), corpus().len());
    for kind in ["document", "conversation", "transcription"] {
        let of_kind = citations.iter().filter(|c| c["metadata"]["kind"] == kind);
        assert!(of_kind.count() >= 2, "{kind}: {flat:#}");
        let without_values = json!({ "kind": kind });
        assert!(citations.iter().any(|c| c["metadata"] == without_values));
    }
    assert!(citations.iter().any(|c| c["title"].is_null()));
    assert!(citations.iter().any(|c| c["block"].get("page").is_some()));
    assert!(citations
        .iter()
        .any(|c| c["location"].get("window_block_seqs").is_some()));
}

#[tokio::test]
async fn document_and_chunk_results_conform() {
    let fixture = Fixture::new(corpus()).await;
    for chunk in corpus() {
        let id = &chunk.resource_id;
        let document = fixture.call("get_document", json!({ "id": id })).await;
        assert_emitted(&document["metadata"]);
        let read: Metadata = serde_json::from_value(document["metadata"].clone()).unwrap();
        assert_eq!(read, chunk.metadata);

        let plain = fixture
            .call("get_chunks", json!({ "resource_id": id }))
            .await;
        assert!(plain["anchor_index"].is_null());
        let anchored = fixture
            .call(
                "get_chunks",
                json!({ "resource_id": id, "anchor_block_seq": 0 }),
            )
            .await;
        assert_eq!(anchored["anchor_index"], 0);
        let past_the_end = fixture
            .call("get_chunks", json!({ "resource_id": id, "offset": 9 }))
            .await;
        assert_eq!(past_the_end["chunks"], json!([]));
    }
}

#[tokio::test]
async fn listing_results_conform() {
    let fixture = Fixture::new(corpus()).await;
    let stores = fixture.call("list_stores", json!({})).await;
    assert_eq!(stores["stores"][0]["chunk_count"], corpus().len());
    let documents = fixture
        .call("list_documents", json!({ "store": "notes" }))
        .await;
    assert_eq!(documents["returned"], corpus().len());
    for document in documents["documents"].as_array().unwrap() {
        assert_emitted(&document["metadata"]);
    }
}

#[tokio::test]
async fn empty_results_conform() {
    let fixture = Fixture::new(vec![]).await;
    let search = fixture.call("search", json!({ "query": "passage" })).await;
    assert_eq!(search["citations"], json!([]));
    let documents = fixture
        .call("list_documents", json!({ "store": "notes" }))
        .await;
    assert_eq!(documents["documents"], json!([]));
}

/// The schemas constrain: a result missing a field that is always written,
/// or carrying an unknown metadata kind, does not validate.
#[tokio::test]
async fn schemas_reject_malformed_results() {
    let fixture = Fixture::new(corpus()).await;
    let schema = &fixture.schemas["search"];
    let valid = fixture
        .call("search", json!({ "query": "passage", "dedup": "off" }))
        .await;
    assert!(jsonschema::is_valid(schema, &valid));

    let mut without_title = valid.clone();
    let citation = without_title["citations"][0].as_object_mut().unwrap();
    citation.shift_remove("title").unwrap();
    assert!(!jsonschema::is_valid(schema, &without_title));

    let accepts = |metadata: Value| {
        let mut result = valid.clone();
        result["citations"][0]["metadata"] = metadata;
        jsonschema::is_valid(schema, &result)
    };
    // `creator` is common to every kind of metadata, `page_count` belongs to
    // documents.
    for field in ["creator", "page_count"] {
        assert!(!accepts(json!({ "kind": "document", field: true })));
    }
    assert!(!accepts(json!({ "kind": "unknown" })));
    assert!(!accepts(json!({ "title": "Title" })), "`kind` is required");
}

/// Metadata conforms both without its absent fields and in the full form,
/// which the proxy relays from a daemon that writes it.
#[tokio::test]
async fn absent_metadata_fields_may_be_omitted_or_explicit() {
    let fixture = Fixture::new(corpus()).await;
    for id in ["doc-kind-0", "doc-kind-2", "doc-kind-4"] {
        let mut document = fixture.call("get_document", json!({ "id": id })).await;
        let kind = document["metadata"]["kind"].clone();
        assert_eq!(document["metadata"], json!({ "kind": kind }));
        let metadata: Metadata = serde_json::from_value(document["metadata"].clone()).unwrap();
        document["metadata"] = json!(metadata);
        assert!(document["metadata"].get("title").unwrap().is_null());
        let schema = &fixture.schemas["get_document"];
        assert!(jsonschema::is_valid(schema, &document), "{id}");
    }
}
