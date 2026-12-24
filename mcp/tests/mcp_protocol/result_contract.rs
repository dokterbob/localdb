//! The shared result check accepts and rejects what it says it does.

use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::json;

use crate::support::{json_of, relayed_json_of};

#[test]
fn compact_json_with_json_like_text_inside_a_string_is_accepted() {
    let body = json!({
        "citations": [{ "snippet": "{ \"enabled\": true }, [1, 2]\n", "score": 0.1 }],
    });
    let result = CallToolResult::structured(body.clone());

    assert_eq!(json_of(&result), body);
    assert_eq!(relayed_json_of(&result), body);
}

/// A successful result whose text block is `text`, carrying `body` as
/// structured content.
fn result_with_text(text: String, body: serde_json::Value) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(body);
    result
}

#[test]
#[should_panic(expected = "the text block must be compact JSON")]
fn pretty_printed_json_is_rejected() {
    let body = json!({ "citations": [] });
    let text = serde_json::to_string_pretty(&body).unwrap();

    json_of(&result_with_text(text, body));
}

#[test]
#[should_panic(expected = "the text block must be compact JSON")]
fn a_space_after_a_comma_is_rejected() {
    let body = json!([1, 2]);

    json_of(&result_with_text("[1, 2]".to_string(), body));
}
