//! A paired viewer asks the existing desktop owner to operate on one Bot.
//! No Tauri command accepts a remote record, model context or worker result.
//! Only an opaque wake-up is emitted. Replies go to the originating connection.
use super::*;

pub(super) const WAKE: &str = "starlink:bot-request";
type Reply = Result<Value, String>;

pub(super) struct Pending {
    client: String,
    session: uuid::Uuid,
    action: Option<Value>,
    reply: oneshot::Sender<Reply>,
}

impl StarlinkHost {
    fn check_bot(&self, app: &AppHandle, client: &str, session: uuid::Uuid) -> Result<(), String> {
        let status = self.status(app);
        if crate::server::is_headless()
            || app.state::<StarlinkState>().client.is_active()
            || !status.enabled
            || !status.connected
            || session.is_nil()
            || self.client_caps(client).tabs.id != session
        {
            return Err("目标机 Bot 连接已失效".into());
        }
        Ok(())
    }

    pub(super) fn clear_bot_client(&self, client: &str) {
        self.bot_requests
            .lock()
            .unwrap()
            .retain(|_, p| p.client != client);
    }

    async fn bot_request(
        &self,
        app: &AppHandle,
        client: &str,
        session: uuid::Uuid,
        payload: Value,
    ) -> Reply {
        self.check_bot(app, client, session)?;
        let action = parse(payload, session)?;
        let id = uuid::Uuid::new_v4().to_string();
        let (reply, rx) = oneshot::channel();
        {
            let mut pending = self.bot_requests.lock().unwrap();
            if pending.len() >= 24 || pending.values().filter(|p| p.client == client).count() >= 4 {
                return Err("目标机忙，请稍后重试".into());
            }
            pending.insert(
                id.clone(),
                Pending {
                    client: client.to_owned(),
                    session,
                    action: Some(action),
                    reply,
                },
            );
        }
        let result = if app.emit_to("main", WAKE, &id).is_ok() {
            timeout(Duration::from_secs(12), rx)
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        self.bot_requests.lock().unwrap().remove(&id);
        result.unwrap_or_else(|| Err("主窗口未确认，请核对 Bot 最新状态".into()))
    }

    pub(super) async fn dispatch_bot(
        &self,
        app: &AppHandle,
        client: &str,
        session: uuid::Uuid,
        mut frame: Value,
    ) {
        let result = self
            .bot_request(app, client, session, frame["payload"].take())
            .await;
        if self.check_bot(app, client, session).is_err() {
            return;
        }
        let mut response =
            json!({"op":"invoke.res", "id":frame["id"], "ok":result.is_ok(), "kind":"json"});
        match result {
            Ok(value) => response["data"] = Value::String(value.to_string()),
            Err(error) => response["error"] = Value::String(error),
        }
        // A relay can reuse a client ID. Keep the session check and enqueue
        // together so an old answer cannot enter a new connection's queue.
        let clients = self.clients.lock().unwrap();
        if clients.get(client).is_some_and(|c| c.tabs.id == session) {
            self.send(client, response);
        }
    }
}

fn parse(mut payload: Value, session: uuid::Uuid) -> Reply {
    if session.is_nil() || payload["session"].as_str() != Some(session.to_string().as_str()) {
        return Err("Bot 连接已变化，请重新打开".into());
    }
    let action = payload["action"].take();
    let limit = match action["kind"].as_str() {
        Some(
            "read" | "index" | "create" | "approval" | "respond_approval" | "stop_turn"
            | "history" | "tasks" | "memory" | "forget" | "remember" | "select" | "skip_ask"
            | "mark_followup" | "dismiss_followup" | "remove" | "cancel",
        ) => 8192,
        Some("save") => 128 * 1024,
        Some("send") => 12 * 1024 * 1024,
        _ => return Err("无效的 Bot 操作".into()),
    };
    if action.to_string().len() > limit {
        return Err("Bot 请求过大，请减少附件".into());
    }
    Ok(action)
}

#[tauri::command]
pub fn starlink_claim_bot(app: AppHandle, webview: Webview, id: String) -> Reply {
    crate::workspace_terminal::require_main(&webview)?;
    let host = &app.state::<StarlinkState>().host;
    let mut pending = host.bot_requests.lock().unwrap();
    let request = pending.get_mut(&id).ok_or("Bot 请求已失效")?;
    host.check_bot(&app, &request.client, request.session)?;
    request.action.take().ok_or_else(|| "Bot 请求已受理".into())
}

#[tauri::command]
pub fn starlink_finish_bot(
    app: AppHandle,
    webview: Webview,
    id: String,
    data: Value,
    error: Option<String>,
) -> Result<(), String> {
    crate::workspace_terminal::require_main(&webview)?;
    let host = &app.state::<StarlinkState>().host;
    if let Some(request) = host.bot_requests.lock().unwrap().remove(&id) {
        if request.action.is_none() {
            host.check_bot(&app, &request.client, request.session)?;
            let _ = request.reply.send(match error {
                Some(e) => Err(e),
                None if data.to_string().len() <= 2 * 1024 * 1024 => Ok(data),
                None => Err("Bot 内容过大，请在目标机查看".into()),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_actions_only_from_current_connection() {
        let session = uuid::Uuid::new_v4();
        let request = json!({"session":session.to_string(),"action":{"kind":"read"}});
        assert!(parse(request.clone(), session).is_ok());
        assert!(parse(request, uuid::Uuid::new_v4()).is_err());
        let index = json!({"session":session.to_string(),"action":{"kind":"index"}});
        assert!(parse(index.clone(), session).is_ok());
        assert!(parse(index, uuid::Uuid::new_v4()).is_err());
        for kind in ["respond_approval", "stop_turn", "skip_ask", "mark_followup", "dismiss_followup"] {
            assert!(parse(
                json!({"session":session.to_string(),"action":{"kind":kind,"id":"b1"}}),
                session
            )
            .is_ok());
        }
        for action in [
            json!({"kind":"replace"}),
            json!({"kind":"result"}),
            json!({"kind":"read","data":"x".repeat(8192)}),
        ] {
            assert!(parse(
                json!({"session":session.to_string(),"action":action}),
                session
            )
            .is_err());
        }
        assert!(!valid_event_name(WAKE));
        for name in ["starlink_claim_bot", "starlink_finish_bot"] {
            assert!(LOCAL_ONLY_COMMANDS.contains(&name));
        }
    }
}
