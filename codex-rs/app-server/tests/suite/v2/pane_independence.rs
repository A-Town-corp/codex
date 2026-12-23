//! Two clients of one app-server keep their approvals, environments and private MCP
//! connections apart, as if each still had a server of its own.

use std::collections::HashMap;
use std::net::SocketAddr;

use anyhow::Context;
use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::create_final_assistant_message_sse_response;
use app_test_support::create_mock_responses_server_sequence_unchecked;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCRequest;
use codex_app_server_protocol::JSONRPCResponse;
use codex_features::Feature;
use core_test_support::responses;
use core_test_support::skip_if_remote;
use core_test_support::stdio_server_bin;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::connection_handling_websocket::WsClient;
use super::connection_handling_websocket::connect_websocket;
use super::connection_handling_websocket::read_jsonrpc_message;
use super::connection_handling_websocket::read_notification_for_method;
use super::connection_handling_websocket::read_response_for_id;
use super::connection_handling_websocket::send_jsonrpc;
use super::connection_handling_websocket::send_request;
use super::connection_handling_websocket::spawn_websocket_server;
use super::connection_handling_websocket::spawn_websocket_server_with_env;

/// One terminal pane's connection.
struct Pane {
    socket: WsClient,
    next_id: i64,
}

impl Pane {
    async fn open(address: SocketAddr, name: &str) -> Result<Self> {
        let mut pane = Self {
            socket: connect_websocket(address).await?,
            next_id: 1,
        };
        pane.request(
            "initialize",
            json!({
                "clientInfo": { "name": name, "version": "0.1.0" },
                "capabilities": { "experimentalApi": true },
            }),
        )
        .await?;
        Ok(pane)
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<i64> {
        self.next_id += 1;
        send_request(&mut self.socket, method, self.next_id, Some(params)).await?;
        Ok(self.next_id)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params).await?;
        Ok(read_response_for_id(&mut self.socket, id).await?.result)
    }

    /// Starts or resumes a thread and returns its id.
    async fn thread(&mut self, method: &str, params: Value) -> Result<String> {
        let response = self.request(method, params).await?;
        let id = response["thread"]["id"].as_str().context("thread id")?;
        Ok(id.to_string())
    }

    async fn start_turn(&mut self, thread_id: &str) -> Result<()> {
        let input = json!([{ "type": "text", "text": "go", "text_elements": [] }]);
        self.send(
            "turn/start",
            json!({ "threadId": thread_id, "input": input }),
        )
        .await?;
        Ok(())
    }

    async fn turn_completed(&mut self) -> Result<()> {
        read_notification_for_method(&mut self.socket, "turn/completed").await?;
        Ok(())
    }

    async fn server_request(&mut self) -> Result<JSONRPCRequest> {
        loop {
            if let JSONRPCMessage::Request(request) = read_jsonrpc_message(&mut self.socket).await?
            {
                return Ok(request);
            }
        }
    }

    async fn answer(&mut self, request: &JSONRPCRequest, decision: &str) -> Result<()> {
        send_jsonrpc(
            &mut self.socket,
            JSONRPCMessage::Response(JSONRPCResponse {
                id: request.id.clone(),
                result: json!({ "decision": decision }),
            }),
        )
        .await
    }
}

fn exec_command(arguments: Value) -> String {
    responses::sse(vec![
        responses::ev_response_created("resp-1"),
        responses::ev_function_call("call-1", "exec_command", &arguments.to_string()),
        responses::ev_completed("resp-1"),
    ])
}

#[tokio::test]
async fn a_pane_cannot_answer_the_approval_of_another_pane() -> Result<()> {
    skip_if_remote!(Ok(()), "commands run on the app-server host");
    let codex_home = TempDir::new()?;
    let marker = codex_home.path().join("approved");
    let server = create_mock_responses_server_sequence_unchecked(vec![
        exec_command(json!({
            "cmd": format!("mkdir '{}'", marker.display()),
            "sandbox_permissions": "require_escalated",
            "justification": "Test approval request.",
        })),
        create_final_assistant_message_sse_response("done")?,
    ])
    .await;
    MockResponsesConfig::new(&server.uri())
        .with_approval_policy("on-request")
        .write(codex_home.path())?;
    let (mut process, address) = spawn_websocket_server(codex_home.path()).await?;
    let mut first = Pane::open(address, "first").await?;
    let mut second = Pane::open(address, "second").await?;

    let thread_id = first.thread("thread/start", json!({})).await?;
    second.thread("thread/start", json!({})).await?;
    first.start_turn(&thread_id).await?;
    let approval = first.server_request().await?;
    assert_eq!(approval.method, "item/commandExecution/requestApproval");

    second.answer(&approval, "accept").await?;
    // A round trip proves that the server handled the foreign answer first.
    second.request("thread/loaded/list", json!({})).await?;
    first.answer(&approval, "decline").await?;
    first.turn_completed().await?;
    assert!(!marker.exists(), "another pane approved the command");

    process.kill().await?;
    Ok(())
}

#[tokio::test]
async fn each_pane_runs_commands_and_hooks_with_its_own_environment() -> Result<()> {
    skip_if_remote!(Ok(()), "commands run on the app-server host");
    let variable = |name: &str| {
        if cfg!(windows) {
            format!("$env:{name}")
        } else {
            format!("${name}")
        }
    };
    let command = format!(
        "echo \"command-{}-{}-end\"",
        variable("PANE_NAME"),
        variable("PANE_PRIVATE")
    );
    let mut bodies = Vec::new();
    for _ in 0..3 {
        bodies.push(exec_command(
            json!({ "cmd": command, "yield_time_ms": 10_000 }),
        ));
        bodies.push(create_final_assistant_message_sse_response("done")?);
    }
    let server = create_mock_responses_server_sequence_unchecked(bodies).await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_sandbox_mode("danger-full-access")
        .enable_feature(Feature::CodexHooks)
        .with_extra_config(&format!(
            "[shell_environment_policy]\nexclude = [\"PANE_PRIVATE\"]\n\
             [[hooks.UserPromptSubmit]]\n[[hooks.UserPromptSubmit.hooks]]\n\
             type = \"command\"\ncommand = 'echo \"hook-{}-end\"'\n",
            variable("PANE_NAME")
        ))
        .write(codex_home.path())?;
    let (mut process, address) = spawn_websocket_server_with_env(
        codex_home.path(),
        "ws://127.0.0.1:0",
        &[],
        &[("PANE_NAME", "server".as_ref())],
    )
    .await?;
    let mut first = Pane::open(address, "first").await?;
    let mut second = Pane::open(address, "second").await?;
    let params = |name: &str| {
        let mut environment: HashMap<String, String> = std::env::vars().collect();
        environment.insert("PANE_NAME".to_string(), name.to_string());
        environment.insert("PANE_PRIVATE".to_string(), "hidden".to_string());
        json!({ "clientEnvironment": environment, "config": { "bypass_hook_trust": true } })
    };

    let first_thread = first.thread("thread/start", params("first")).await?;
    let second_thread = second.thread("thread/start", params("second")).await?;
    first.start_turn(&first_thread).await?;
    first.turn_completed().await?;
    second.start_turn(&second_thread).await?;
    second.turn_completed().await?;

    // The pane that resumes a thread after its owner left brings its own environment.
    let thread = json!({ "threadId": first_thread });
    first.request("thread/unsubscribe", thread.clone()).await?;
    while second.request("thread/read", thread.clone()).await?["thread"]["status"]["type"] != "idle"
    {
        tokio::task::yield_now().await;
    }
    let mut resume = params("second");
    resume["threadId"] = json!(first_thread);
    second.thread("thread/resume", resume).await?;
    second.start_turn(&first_thread).await?;
    second.turn_completed().await?;

    let requests = server.received_requests().await.context("requests")?;
    let bodies = requests
        .iter()
        .filter(|request| request.url.path().ends_with("/responses"))
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect::<Vec<_>>();
    assert_eq!(bodies.len(), 6);
    for (body, name) in [
        (&bodies[1], "first"),
        (&bodies[3], "second"),
        (&bodies[5], "second"),
    ] {
        assert!(
            body.contains(&format!("command-{name}--end")),
            "command of {name}: {body}"
        );
        assert!(
            body.contains(&format!("hook-{name}-end")),
            "hook of {name}: {body}"
        );
        for leak in ["command-server-", "hook-server-"] {
            assert!(
                !body.contains(leak),
                "the server's environment leaked: {leak}"
            );
        }
    }

    process.kill().await?;
    Ok(())
}

/// A prediction fork copies the loaded parent's configuration, but not the environment of the
/// pane that owns the parent when another pane sends its own.
#[tokio::test]
async fn a_prediction_fork_uses_the_environment_that_its_pane_sends() -> Result<()> {
    skip_if_remote!(Ok(()), "commands run on the app-server host");
    let variable = if cfg!(windows) {
        "$env:PANE_NAME"
    } else {
        "$PANE_NAME"
    };
    let run = exec_command(
        json!({ "cmd": format!("echo \"command-{variable}-end\""), "yield_time_ms": 10_000 }),
    );
    let server = create_mock_responses_server_sequence_unchecked(vec![
        create_final_assistant_message_sse_response("parent")?,
        run.clone(),
        create_final_assistant_message_sse_response("done")?,
        run,
        create_final_assistant_message_sse_response("done")?,
    ])
    .await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_sandbox_mode("danger-full-access")
        .enable_feature(Feature::CodexHooks)
        .with_extra_config(&format!(
            "[[hooks.UserPromptSubmit]]\n[[hooks.UserPromptSubmit.hooks]]\n\
             type = \"command\"\ncommand = 'echo \"hook-{variable}-end\"'\n"
        ))
        .write(codex_home.path())?;
    let (mut process, address) = spawn_websocket_server(codex_home.path()).await?;
    let environment = |name: &str| {
        let mut environment: HashMap<String, String> = std::env::vars().collect();
        environment.insert("PANE_NAME".to_string(), name.to_string());
        environment
    };
    let mut first = Pane::open(address, "first").await?;
    let mut second = Pane::open(address, "second").await?;
    let parent = first
        .thread(
            "thread/start",
            json!({
                "clientEnvironment": environment("first"),
                "config": { "bypass_hook_trust": true },
            }),
        )
        .await?;
    first.start_turn(&parent).await?;
    first.turn_completed().await.context("parent turn")?;

    // Without an environment, the fork keeps everything of its parent.
    for sent in [Some(environment("second")), None] {
        let fork = second
            .thread(
                "thread/fork",
                json!({
                    "threadId": parent,
                    "experimentalPredictionMode": true,
                    "ephemeral": true,
                    "excludeTurns": true,
                    "clientEnvironment": sent,
                }),
            )
            .await?;
        second.start_turn(&fork).await?;
        second.turn_completed().await.context("turn of the fork")?;
    }

    let requests = server.received_requests().await.context("requests")?;
    let bodies = requests
        .iter()
        .filter(|request| request.url.path().ends_with("/responses"))
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect::<Vec<_>>();
    assert_eq!(bodies.len(), 5);
    let commands = [&bodies[2], &bodies[4]]
        .map(|body| ["first", "second"].map(|name| body.contains(&format!("command-{name}-end"))));
    assert_eq!(commands, [[false, true], [true, false]]);
    // The parent's prompt already ran the hook once in its own environment.
    let hooks = [&bodies[2], &bodies[4]].map(|body| {
        ["first", "second"].map(|name| body.matches(&format!("hook-{name}-end")).count())
    });
    assert_eq!(hooks, [[1, 1], [2, 0]]);

    process.kill().await?;
    Ok(())
}

#[tokio::test]
async fn a_private_mcp_server_gets_one_connection_per_pane() -> Result<()> {
    skip_if_remote!(Ok(()), "the local stdio executable is a host-local fixture");
    let server = create_mock_responses_server_sequence_unchecked(Vec::new()).await;
    let codex_home = TempDir::new()?;
    let command = toml::Value::String(stdio_server_bin()?);
    let mut config = "[features]\nmcp_connection_sharing = true\n".to_string();
    for (name, private) in [("shared", false), ("private", true)] {
        config.push_str(&format!(
            "[mcp_servers.{name}]\ncommand = {command}\nenabled_tools = [\"echo\"]\n\
             private_connection = {private}\n\
             [mcp_servers.{name}.env]\nMCP_TEST_DYNAMIC_SERVER_METADATA = \"1\"\n"
        ));
    }
    MockResponsesConfig::new(&server.uri())
        .with_extra_config(&config)
        .write(codex_home.path())?;
    let (mut process, address) = spawn_websocket_server(codex_home.path()).await?;

    let mut panes = Vec::new();
    let mut workers = Vec::new();
    for name in ["first", "second"] {
        let mut pane = Pane::open(address, name).await?;
        let thread_id = pane.thread("thread/start", json!({})).await?;
        let mut used = HashMap::new();
        for server in ["shared", "private"] {
            let result = pane
                .request(
                    "mcpServer/tool/call",
                    json!({
                        "threadId": thread_id,
                        "server": server,
                        "tool": "echo",
                        "arguments": { "message": "ping" },
                    }),
                )
                .await?;
            let worker = result["structuredContent"]["echo"]
                .as_str()
                .context("the fixture identifies its process")?;
            used.insert(server, worker.to_string());
        }
        workers.push(used);
        panes.push(pane);
    }
    assert_eq!(workers[0]["shared"], workers[1]["shared"]);
    assert_ne!(workers[0]["private"], workers[1]["private"]);

    process.kill().await?;
    Ok(())
}
