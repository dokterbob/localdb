//! `ProxyHandler` in front of daemons of either tool-result shape: one that
//! answers with text only, and one that adds `structuredContent` and
//! `outputSchema` (specs/05-surfaces.md §4.3).

mod support;

use rmcp::{
    model::*,
    service::{RequestContext, RoleClient, RoleServer, RunningService},
    ErrorData, ServerHandler,
};
use serde_json::{json, Value};
use support::{client_through_proxy, json_of, relayed_json_of, reparsed};

/// A daemon that answers every tool with the canned result `answer` returns.
#[derive(Clone)]
struct Daemon {
    tools: Value,
    answer: fn(&str) -> CallToolResult,
}

impl ServerHandler for Daemon {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(serde_json::from_value(json!({ "tools": self.tools })).unwrap())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        Ok((self.answer)(&request.name).into())
    }
}

fn two_stores() -> Value {
    json!({ "stores": [
        { "id": "id-books", "name": "books", "visibility": "private" },
        { "id": "id-hydra", "name": "hydra", "visibility": "private" },
    ]})
}

fn text_only(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

const OLD_SEARCH_TEXT: &str =
    "{\n  \"citations\": [],\n  \"total_results\": 0\n}\n\n---\nNo results found.";

/// Text-only daemon: pretty-printed JSON, plus a prose rendering on `search`.
fn old_daemon() -> Daemon {
    Daemon {
        tools: json!([{ "name": "search", "inputSchema": { "type": "object" } }]),
        answer: |tool| match tool {
            "list_stores" => text_only(serde_json::to_string_pretty(&two_stores()).unwrap()),
            _ => text_only(OLD_SEARCH_TEXT),
        },
    }
}

/// Scores with full-length decimal forms, some of which `serde_json`'s
/// default float parsing does not read back exactly.
fn scores() -> Vec<f64> {
    (0..200)
        .map(|rank| 1.0 / f64::from(61 + rank) + 1.0 / f64::from(97 + 3 * rank))
        .collect()
}

/// Structured daemon. `list_stores`' text is deliberately not JSON, so a
/// proxy that reads the text block first cannot find the stores.
fn new_daemon() -> Daemon {
    Daemon {
        tools: json!([{
            "name": "search",
            "inputSchema": { "type": "object" },
            "outputSchema": {
                "type": "object",
                "properties": { "citations": { "type": "array" } },
                "$defs": { "FutureType": { "type": "string" } },
            },
        }]),
        answer: |tool| match tool {
            "list_stores" => {
                let mut result = text_only("not JSON");
                result.structured_content = Some(two_stores());
                result
            }
            _ => CallToolResult::structured(json!({ "future": true, "scores": scores() })),
        },
    }
}

async fn call(client: &RunningService<RoleClient, ()>, tool: &'static str) -> CallToolResult {
    let arguments = json!({ "query": "x", "dedup": "off" });
    let request =
        CallToolRequestParams::new(tool).with_arguments(arguments.as_object().unwrap().clone());
    client.call_tool(request).await.unwrap()
}

fn books() -> Vec<String> {
    vec!["books".to_string()]
}

#[tokio::test]
async fn text_only_daemon_is_relayed_as_it_answers() {
    for scope in [vec![], books()] {
        let client = client_through_proxy(old_daemon(), &scope).await;
        let tools = client.list_tools(None).await.unwrap().tools;
        assert_eq!(tools[0].output_schema, None);

        let result = call(&client, "search").await;
        assert_ne!(result.is_error, Some(true), "scope {scope:?}: {result:?}");
        assert_eq!(result.content[0].as_text().unwrap().text, OLD_SEARCH_TEXT);
        assert_eq!(result.structured_content, None);
    }
}

#[tokio::test]
async fn structured_daemon_is_relayed_intact() {
    for scope in [vec![], books()] {
        let client = client_through_proxy(new_daemon(), &scope).await;
        let tools = client.list_tools(None).await.unwrap().tools;
        let schema = Value::Object(tools[0].output_schema.as_deref().unwrap().clone());
        assert_eq!(schema, new_daemon().tools[0]["outputSchema"]);

        let result = call(&client, "search").await;
        let expected = json!({ "future": true, "scores": scores() });
        assert_eq!(relayed_json_of(&result), reparsed(&expected));
        assert_eq!(
            result.content[0].as_text().unwrap().text,
            expected.to_string(),
            "the text block is relayed digit for digit"
        );
    }
}

/// The filtered `list_stores` answer is the proxy's own, so it follows the
/// contract whichever shape the daemon sent.
#[tokio::test]
async fn scoped_list_stores_is_structured_for_either_daemon() {
    for daemon in [old_daemon(), new_daemon()] {
        let client = client_through_proxy(daemon, &books()).await;
        let body = json_of(&call(&client, "list_stores").await);
        assert_eq!(body, json!({ "stores": [two_stores()["stores"][0]] }));
    }
}
