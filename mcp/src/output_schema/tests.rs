use std::collections::BTreeSet;

use super::*;
use crate::results::{DocumentResult, DocumentsResult, SearchResult};

const KINDS: [&str; 3] = [
    "DocumentMetadata",
    "ConversationMetadata",
    "TranscriptionMetadata",
];

fn schemas() -> [(Arc<JsonObject>, Arc<JsonObject>); 3] {
    [
        (
            schema_for_output::<SearchResult>(),
            output_schema::<SearchResult>(),
        ),
        (
            schema_for_output::<DocumentResult>(),
            output_schema::<DocumentResult>(),
        ),
        (
            schema_for_output::<DocumentsResult>(),
            output_schema::<DocumentsResult>(),
        ),
    ]
}

/// Property names of an object schema, with `required` marked.
fn fields(schema: &Value) -> BTreeSet<(String, bool)> {
    let required = schema["required"].as_array().unwrap();
    let properties = schema["properties"].as_object().unwrap();
    let field = |name: &String| (name.clone(), required.iter().any(|r| r == name));
    properties.keys().map(field).collect()
}

#[test]
fn metadata_kinds_compose_one_dublin_core_definition() {
    for (generated, compact) in schemas() {
        let defs = &compact["$defs"];
        let dublin_core = fields(&defs["DublinCoreMetadata"]);
        assert!(dublin_core.contains(&("creator".to_string(), true)));
        assert!(dublin_core.contains(&("date_source".to_string(), false)));
        for kind in KINDS {
            assert_eq!(
                defs[kind]["allOf"],
                json!([{ "$ref": "#/$defs/DublinCoreMetadata" }])
            );
            let own = fields(&defs[kind]);
            assert!(own.is_disjoint(&dublin_core), "{kind}: {own:?}");
            let composed: BTreeSet<_> = own.union(&dublin_core).cloned().collect();
            assert_eq!(composed, fields(&generated["$defs"][kind]), "{kind}");
        }
        let text = serde_json::to_string(&compact).unwrap();
        assert_eq!(text.matches("\"publisher\":").count(), 1);
    }
}

#[test]
fn defaults_are_dropped_and_schemas_stay_open() {
    for (generated, compact) in schemas() {
        let text = serde_json::to_string(&compact).unwrap();
        assert!(!text.contains("\"default\":"), "{text}");
        assert!(!text.contains("additionalProperties"), "{text}");
        assert!(text.len() < serde_json::to_string(&generated).unwrap().len());
    }
}

/// Only the annotation goes: a property that happens to be called `default`
/// is part of the result.
#[test]
fn a_property_named_default_is_kept() {
    #[derive(serde::Serialize, JsonSchema)]
    struct Setting {
        #[serde(default)]
        default: Option<String>,
    }
    let schema = output_schema::<Setting>();
    assert_eq!(
        schema["properties"],
        json!({ "default": { "type": ["string", "null"] } })
    );
}

#[test]
fn an_occurrence_describes_only_what_a_citation_does_not() {
    let schema = output_schema::<SearchResult>();
    let citation = &schema["$defs"]["Citation"]["properties"];
    let occurrence = &schema["$defs"]["CitationOccurrence"]["properties"];
    assert!(citation["uri"].get("description").is_some());
    assert_eq!(occurrence["uri"], json!({ "type": "string" }));
    for own in ["snippet", "snippet_ref", "metadata"] {
        assert!(occurrence[own].get("description").is_some(), "{own}");
    }
}
