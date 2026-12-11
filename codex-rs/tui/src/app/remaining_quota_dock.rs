use std::io;
use std::path::PathBuf;
use std::process::Stdio;

use codex_app_server_client::AppServerReplyHandle;
use codex_app_server_protocol::CommandExecutionApprovalDecision as Decision;
use codex_app_server_protocol::ServerRequest;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::task::AbortOnDropHandle;

struct Card {
    payload: Value,
    actionable: bool,
    cancel_turn: bool,
}

impl Card {
    fn from_request(request: &ServerRequest) -> Option<Self> {
        let mut cancel_turn = false;
        let (thread, cwd, tool, input, actionable) = match request {
            ServerRequest::CommandExecutionRequestApproval { params, .. } => {
                let choices = params.available_decisions.as_deref().unwrap_or_default();
                cancel_turn =
                    !choices.contains(&Decision::Decline) && choices.contains(&Decision::Cancel);
                let actionable = choices.contains(&Decision::Accept)
                    && (choices.contains(&Decision::Decline) || cancel_turn)
                    && params.command.as_ref().is_some_and(|cmd| !cmd.is_empty())
                    && params.cwd.is_some();
                (
                    &params.thread_id,
                    params.cwd.as_ref().map(ToString::to_string),
                    "command",
                    json!({
                       "command": params.command, "reason": params.reason, "kind": params.kind,
                       "environment": params.environment_id, "permissions": params.additional_permissions,
                       "network": params.network_approval_context,
                    }),
                    actionable,
                )
            }
            ServerRequest::FileChangeRequestApproval { params, .. } => (
                &params.thread_id,
                None,
                "file change",
                json!({"reason": params.reason, "grant_root": params.grant_root}),
                false,
            ),
            ServerRequest::PermissionsRequestApproval { params, .. } => (
                &params.thread_id,
                None,
                "additional permissions",
                json!({"reason": params.reason, "permissions": params.permissions}),
                false,
            ),
            _ => return None,
        };
        let payload = json!({"hook_event_name":"ManualApproval", "session_id":thread,
            "cwd":cwd, "tool_name":tool, "tool_input":input, "actionable":actionable,"deny_ends_turn":cancel_turn});
        Some(Self {
            payload,
            actionable,
            cancel_turn,
        })
    }
}

// The pending RPC owns this task. Closing either UI or changing sessions cannot
// apply a decision to a different request. The terminal shares the one-shot reply.
pub(super) fn listen(
    request: &ServerRequest,
    reply: &AppServerReplyHandle,
) -> Option<AbortOnDropHandle<()>> {
    if cfg!(test) {
        return None; // Unit tests must never prompt on the operator's desktop.
    }
    let card = Card::from_request(request)?;
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("RemainingQuotaDock/alerts");
    let script = dir.join("dock-alert.ps1");
    if !dir.is_absolute() || !script.is_file() || !dir.join("manual-approvals.enabled").is_file() {
        return None;
    }
    let shell = PathBuf::from(std::env::var_os("ProgramFiles")?).join("PowerShell/7/pwsh.exe");
    if !shell.is_absolute() || !shell.is_file() {
        return None;
    }
    let reply = reply.clone();
    Some(AbortOnDropHandle::new(tokio::spawn(async move {
        let result = async {
            let mut child = tokio::process::Command::new(shell)
                .current_dir(dir)
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
                .arg(script)
                .arg("Codex")
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("dock stdin unavailable"))?;
            stdin.write_all(card.payload.to_string().as_bytes()).await?;
            drop(stdin);
            let output = child.wait_with_output().await?;
            if !card.actionable || !output.status.success() {
                return Ok(());
            }
            let decision = match output.stdout.trim_ascii() {
                b"accept" => Decision::Accept,
                b"decline" if card.cancel_turn => Decision::Cancel,
                b"decline" => Decision::Decline,
                _ => return Ok(()),
            };
            reply.resolve(json!({"decision": decision})).await
        }
        .await;
        if let Err(err) = result {
            tracing::debug!(kind = ?err.kind(), "dock approval unavailable; terminal retains its normal handling");
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_app_server_protocol::RequestId;

    #[test]
    fn only_explicit_one_time_decisions_can_be_returned() {
        for (choices, allowed) in [
            (json!(["accept", "decline", "cancel"]), true),
            (json!(["acceptForSession", "decline"]), false),
            (json!(["accept", "cancel"]), true),
            (json!(["accept"]), false),
            (json!(null), false),
        ] {
            let params = serde_json::from_value(json!({
                "threadId":"thread-1", "turnId":"turn-1", "itemId":"item-1", "startedAtMs":0,
                "command":"echo smoke", "cwd":"C:/test", "availableDecisions":choices
            }))
            .expect("valid command approval fixture");
            let request = ServerRequest::CommandExecutionRequestApproval {
                request_id: RequestId::Integer(1),
                params,
            };
            let card = Card::from_request(&request).expect("manual approval");
            assert_eq!(card.actionable, allowed);
            assert_eq!(card.cancel_turn, choices == json!(["accept", "cancel"]));
            assert_eq!(card.payload["tool_input"]["command"], "echo smoke");
            assert_eq!(card.payload["session_id"], "thread-1");
        }
    }
}
