//! The `note_delete` confirmation enhancer over a handshake-era session with
//! a back-channel (stdio-shaped duplex pipe, in-process): the client is asked
//! to confirm, and the delete runs only on an explicit yes.

use app_mcp::{McpOptions, McpServer};
use engine::{AppContext, CommandRegistry, Db};
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult,
    ElicitationAction, Implementation, JsonObject, ProtocolVersion,
};
use rmcp::service::{RequestContext, RunningService};
use rmcp::{ClientHandler, ErrorData, RoleClient, ServiceExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone)]
struct Host {
    action: ElicitationAction,
    confirm: bool,
    asked: Arc<AtomicUsize>,
}

impl ClientHandler for Host {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_elicitation().build(),
            Implementation::new("e2e-host", "0"),
        )
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        if let ElicitRequestParams::FormElicitationParams { message, .. } = &request {
            assert!(message.starts_with("Delete note"), "{message}");
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        let r = ElicitResult::new(self.action.clone());
        Ok(if matches!(self.action, ElicitationAction::Accept) {
            r.with_content(json!({ "confirm": self.confirm }))
        } else {
            r
        })
    }
}

fn args(v: Value) -> JsonObject {
    v.as_object().cloned().unwrap()
}

async fn connect(host: Host) -> RunningService<RoleClient, Host> {
    let caps = AppContext::default().with_db(Db::in_memory().await.unwrap());
    let server = McpServer::new(
        Arc::new(caps),
        Arc::new(CommandRegistry::new()),
        McpOptions::default(),
    );
    let (s, c) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let running = server.serve(s).await.unwrap();
        let _ = running.waiting().await;
    });
    host.serve(c).await.unwrap()
}

/// Create a note, try to delete it; returns (delete result, notes left).
async fn try_delete(action: ElicitationAction, confirm: bool) -> (Value, usize, usize) {
    let asked = Arc::new(AtomicUsize::new(0));
    let client = connect(Host {
        action,
        confirm,
        asked: asked.clone(),
    })
    .await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("note_create").with_arguments(args(json!({"body": "x"}))),
        )
        .await
        .unwrap();
    let id = created.structured_content.unwrap()["id"].clone();
    let deleted = client
        .call_tool(
            CallToolRequestParams::new("note_delete").with_arguments(args(json!({"id": id}))),
        )
        .await
        .unwrap();
    let listed = client
        .call_tool(CallToolRequestParams::new("note_list"))
        .await
        .unwrap();
    let left = listed.structured_content.unwrap()["notes"]
        .as_array()
        .unwrap()
        .len();
    client.cancel().await.unwrap();
    (
        serde_json::to_value(deleted).unwrap(),
        left,
        asked.load(Ordering::SeqCst),
    )
}

#[tokio::test]
async fn confirmed_delete_runs() {
    let (r, left, asked) = try_delete(ElicitationAction::Accept, true).await;
    assert_eq!(asked, 1);
    assert_eq!(r["structuredContent"]["deleted"], true, "{r}");
    assert_eq!(left, 0);
}

#[tokio::test]
async fn unticked_declined_or_cancelled_delete_is_refused() {
    for (action, confirm) in [
        (ElicitationAction::Accept, false),
        (ElicitationAction::Decline, false),
        (ElicitationAction::Cancel, false),
    ] {
        let (r, left, asked) = try_delete(action.clone(), confirm).await;
        assert_eq!(asked, 1);
        assert_eq!(r["isError"], true, "{action:?}: {r}");
        assert!(r.to_string().contains("PERMISSION_DENIED"), "{r}");
        assert_eq!(left, 1, "{action:?} must not delete");
    }
}
