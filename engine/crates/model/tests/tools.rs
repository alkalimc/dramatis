//! Contract: the tool schemas the model sees.
//!
//! Both lists, in all three wire shapes, are snapshotted byte for byte. A schema change drops
//! the cache for every session, and changes what a stored call parses as, so it has to be
//! a deliberate act: regenerate with `UPDATE_SNAPSHOTS=1 cargo test -p model --test tools`
//! and commit the new file.

use llm::{Canned, Llm, MemoryTransport, Retry};
use std::path::PathBuf;
use std::sync::Arc;

use api::endpoints::WireApi;
use api::tools::{Descriptions, ToolSpec, host_tools, shared_tools};
use serde_json::{Value, json};

/// Snapshot the actual production renderers. The shared fixture stays with the
/// schema definitions because Forge and pack checks read it too.
async fn to_wire(tools: &[ToolSpec], wire_api: WireApi) -> Value {
    let profile = api::endpoints::Profile {
        name: "test".into(),
        base_url: "https://example.invalid/v1".into(),
        wire_api,
        models: vec![],
    };
    // Inspect what a real call hands to the transport, including any
    // protocol adaptation or normalization performed during binding.
    let reply = json!({"choices":[{"message":{"content":"ok"}}], "content":[], "output":[]});
    let transport = Arc::new(MemoryTransport::new([Ok(Canned::ok(reply.to_string()))]));
    let client = model::Client::new(
        Llm::new(transport.clone(), Retry::none()),
        Arc::new(model::StaticKeys::default()),
    );
    let target = client.bind(&profile, "test").unwrap();
    let request = model::Request {
        tools: model::tools(tools),
        ..Default::default()
    };
    target.complete(&request).await.unwrap();
    let sent = transport.sent();
    assert_eq!(sent.len(), 1);
    let mut body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    body["tools"].take()
}

async fn render() -> String {
    let none = Descriptions::new();
    let (shared, host) = (shared_tools(&none), host_tools(&none));
    let mut all = json!({
        "shared": {
            "chat": to_wire(&shared, WireApi::Chat).await,
            "responses": to_wire(&shared, WireApi::Responses).await,
            "messages": to_wire(&shared, WireApi::Messages).await,
        },
        "host": {
            "chat": to_wire(&host, WireApi::Chat).await,
            "responses": to_wire(&host, WireApi::Responses).await,
            "messages": to_wire(&host, WireApi::Messages).await,
        },
    });
    all.sort_all_objects();
    serde_json::to_string_pretty(&all).unwrap() + "\n"
}

#[tokio::test]
async fn tool_schemas_match_snapshot() {
    let path = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run with cargo test"))
        .join("../api/tests/tools.snapshot.json");
    let now = render().await;
    assert_eq!(
        now,
        render().await,
        "tool schema serialization is not deterministic"
    );
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&path, &now).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == now,
        "tool schemas differ from {}.\n\
         If the change is intended, run `UPDATE_SNAPSHOTS=1 cargo test -p model --test tools` \
         and commit the snapshot.",
        path.display()
    );
}
