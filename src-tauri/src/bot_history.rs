//! Only the target's main WebView owns this store; Starlink gets projections via host_bot_request.
use tauri::{State, Webview};

#[tauri::command]
pub async fn personal_bot_store(
    webview: Webview,
    state: State<'_, crate::AppState>,
    op: nova_bot_store::Op,
) -> Result<serde_json::Value, String> {
    crate::workspace_terminal::require_main(&webview)?;
    let root = state.config_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut db = nova_bot_store::open(&root)?;
        nova_bot_store::execute(&mut db, op)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}
