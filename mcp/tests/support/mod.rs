//! Helpers shared by the MCP integration-test binaries: the tool-result
//! contract (specs/05-surfaces.md §4) and a client reaching an arbitrary
//! upstream through a real `ProxyHandler`.
//!
//! Each test binary compiles its own copy and uses a subset of it.
#![allow(dead_code)]

use rmcp::{
    model::CallToolResult,
    service::{RoleClient, RunningService},
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ServerHandler, ServiceExt,
};
use serde_json::Value;

/// The JSON body of a tool result, after asserting the contract that carries
/// it: exactly one text block of compact JSON, repeated exactly as
/// `structuredContent` on success and only there.
///
/// For a search result the proxy relayed, use [`relayed_json_of`].
pub fn json_of(result: &CallToolResult) -> Value {
    checked_json(result, Value::clone)
}

/// [`json_of`] for a result relayed by the proxy, whose `structuredContent`
/// has been parsed and written once more than its text block.
pub fn relayed_json_of(result: &CallToolResult) -> Value {
    checked_json(result, reparsed)
}

/// `value` written out and parsed again. `serde_json`'s default float parsing
/// can land one unit in the last place away from the number written, so this
/// need not equal `value`.
pub fn reparsed(value: &Value) -> Value {
    serde_json::from_str(&value.to_string()).unwrap()
}

/// The text block's JSON, after asserting the contract with
/// `structuredContent` expected to be `structured(body)`.
fn checked_json(result: &CallToolResult, structured: fn(&Value) -> Value) -> Value {
    assert_eq!(result.content.len(), 1, "one content block: {result:?}");
    let text = &result.content[0].as_text().expect("a text block").text;
    let body: Value = serde_json::from_str(text)
        .unwrap_or_else(|e| panic!("the whole text block must be JSON ({e}): {text}"));
    // Compact means byte-identical to the parsed value written back: key order
    // is preserved, and these test builds parse floats exactly because the
    // `jsonschema` dev-dependency enables `float_roundtrip`.
    assert_eq!(
        *text,
        body.to_string(),
        "the text block must be compact JSON"
    );
    if result.is_error == Some(true) {
        assert_eq!(
            result.structured_content, None,
            "an error does not conform to the output schema, so it carries no structured content"
        );
    } else {
        assert_eq!(
            result.structured_content.as_ref(),
            Some(&structured(&body)),
            "structured content and text must be the same object"
        );
    }
    body
}

/// Serve `upstream` over Streamable HTTP at `/mcp`, connect a proxy scoped to
/// `scope` to it, and return a client speaking to that proxy.
pub async fn client_through_proxy<S>(
    upstream: S,
    scope: &[String],
) -> RunningService<RoleClient, ()>
where
    S: ServerHandler + Clone + Sync,
{
    let service = StreamableHttpService::<_, LocalSessionManager>::new(
        move || Ok(upstream.clone()),
        Default::default(),
        StreamableHttpServerConfig::default().disable_allowed_hosts(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    let proxy = mcp::proxy::ProxyHandler::connect(&format!("http://{address}"), scope)
        .await
        .unwrap();
    let (server, client) = tokio::io::duplex(8192);
    tokio::spawn(async move {
        proxy.serve(server).await.unwrap().waiting().await.unwrap();
    });
    ().serve(client).await.unwrap()
}
