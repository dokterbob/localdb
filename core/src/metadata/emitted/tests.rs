use serde_json::{json, Value};

use super::serialize_emitted;
use crate::{
    ids::compute_metadata_hash,
    metadata::{
        ConversationMetadata, DocumentMetadata, DublinCoreMetadata, Metadata, TranscriptionMetadata,
    },
};

fn emitted<T: serde::Serialize>(metadata: &T) -> Value {
    serialize_emitted(metadata, serde_json::value::Serializer).unwrap()
}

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

/// Each kind of metadata with every field set.
fn full_metadata() -> [Metadata; 3] {
    [
        Metadata::Document(DocumentMetadata {
            dublin_core: full_dublin_core(),
            page_count: Some(3),
            word_count: Some(1200),
        }),
        Metadata::Conversation(ConversationMetadata {
            dublin_core: full_dublin_core(),
            platform: Some("chat".to_string()),
            message_count: Some(7),
            date_range: Some(("2026-01-01".to_string(), "2026-01-02".to_string())),
        }),
        Metadata::Transcription(TranscriptionMetadata {
            dublin_core: full_dublin_core(),
            duration_ms: Some(90_000),
            speakers: vec!["Ada".to_string()],
            media_uri: Some("file:///talk.mp3".to_string()),
        }),
    ]
}

/// Each kind of metadata with no field set.
fn empty_metadata() -> [Metadata; 3] {
    [
        Metadata::Document(DocumentMetadata::default()),
        Metadata::Conversation(ConversationMetadata::default()),
        Metadata::Transcription(TranscriptionMetadata::default()),
    ]
}

/// A document with some fields set and others absent.
fn partial_document() -> Metadata {
    Metadata::Document(DocumentMetadata {
        dublin_core: DublinCoreMetadata {
            title: Some("Guide".to_string()),
            creator: vec!["Ada".to_string(), "Bob".to_string()],
            date: Some("2026-01-02".to_string()),
            date_source: Some("front-matter".to_string()),
            ..Default::default()
        },
        page_count: None,
        word_count: Some(120),
    })
}

#[test]
fn metadata_without_values_is_only_its_kind() {
    let kinds = empty_metadata().map(|metadata| emitted(&metadata));
    assert_eq!(
        kinds,
        [
            json!({ "kind": "document" }),
            json!({ "kind": "conversation" }),
            json!({ "kind": "transcription" }),
        ]
    );
}

#[test]
fn only_fields_with_a_value_are_written_in_declaration_order() {
    let mut json = Vec::new();
    serialize_emitted(
        &partial_document(),
        &mut serde_json::Serializer::new(&mut json),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(json).unwrap(),
        concat!(
            r#"{"kind":"document","title":"Guide","creator":["Ada","Bob"],"#,
            r#""date":"2026-01-02","date_source":"front-matter","word_count":120}"#
        )
    );
}

#[test]
fn metadata_with_every_field_set_is_unchanged() {
    for metadata in full_metadata() {
        assert_eq!(emitted(&metadata), json!(metadata));
    }
}

#[test]
fn falsy_scalars_are_values() {
    let metadata = Metadata::Document(DocumentMetadata {
        dublin_core: DublinCoreMetadata {
            title: Some(String::new()),
            creator: vec![String::new()],
            ..Default::default()
        },
        page_count: Some(0),
        word_count: None,
    });
    assert_eq!(
        emitted(&metadata),
        json!({ "kind": "document", "title": "", "creator": [""], "page_count": 0 })
    );
    assert_eq!(emitted(&json!({ "flag": false })), json!({ "flag": false }));
}

#[test]
fn nested_objects_are_reduced_and_omitted_when_nothing_is_left() {
    let nested = json!({
        "kind": "conversation",
        "range": { "start": "2026-01-01", "end": null, "zones": [] },
        "empty": {},
        "emptied": { "start": null, "inner": { "zones": [] } },
        "list": [null, {}, 0],
    });
    assert_eq!(
        emitted(&nested),
        json!({
            "kind": "conversation",
            "range": { "start": "2026-01-01" },
            "list": [null, {}, 0],
        })
    );
}

#[test]
fn the_emitted_form_reads_back_as_the_same_metadata() {
    let values = empty_metadata()
        .into_iter()
        .chain(full_metadata())
        .chain([partial_document()]);
    for metadata in values {
        let read: Metadata = serde_json::from_value(emitted(&metadata)).unwrap();
        assert_eq!(read, metadata);
    }
}

/// The store persists the full form and the hash covers its bytes, so any
/// change to it makes every indexed document look changed.
#[test]
fn stored_form_and_metadata_hash_are_pinned() {
    let stored = |metadata: &Metadata| serde_json::to_string(metadata).unwrap();
    let hash =
        |metadata: &Metadata| compute_metadata_hash(metadata, Some("id"), None, Some("2026-01-02"));

    assert_eq!(
        stored(&partial_document()),
        concat!(
            r#"{"kind":"document","title":"Guide","creator":["Ada","Bob"],"subject":[],"#,
            r#""description":null,"publisher":null,"contributor":[],"date":"2026-01-02","#,
            r#""date_source":"front-matter","type":null,"format":null,"identifier":null,"#,
            r#""source":null,"language":null,"relation":[],"coverage":null,"rights":null,"#,
            r#""page_count":null,"word_count":120}"#
        )
    );
    assert_eq!(
        hash(&partial_document()),
        "17e0d7238dc67245b3d512dbf8e6364fdbe6a57795cd1ac11bfdee7d31789401"
    );

    let dublin_core = concat!(
        r#""title":null,"creator":[],"subject":[],"description":null,"publisher":null,"#,
        r#""contributor":[],"date":null,"type":null,"format":null,"identifier":null,"#,
        r#""source":null,"language":null,"relation":[],"coverage":null,"rights":null"#
    );
    let own = [
        r#""page_count":null,"word_count":null"#,
        r#""platform":null,"message_count":null,"date_range":null"#,
        r#""duration_ms":null,"speakers":[],"media_uri":null"#,
    ];
    let hashes = [
        "86d200252541035d785aff8f7fbdc7e2b26efe5b83e65655efc6571c0dfacb59",
        "670b729fd9477619009ae9a738944c823cccf5de25305b61f0886588fbbb091e",
        "a068c6d54d2433e4dcdfc33c1fd9c68fc91248276a8819919632bee4f0760ba5",
    ];
    let kinds = ["document", "conversation", "transcription"];
    for (i, metadata) in empty_metadata().iter().enumerate() {
        assert_eq!(
            stored(metadata),
            format!(r#"{{"kind":"{}",{dublin_core},{}}}"#, kinds[i], own[i])
        );
        assert_eq!(hash(metadata), hashes[i], "{}", kinds[i]);
    }
}
