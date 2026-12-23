//! Exercises the standard and administrator Windows daemons through the real CLI.
//! The standard daemon installs from the WinGet archive layout; the elevated one runs in place.
#![cfg(windows)]

use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use codex_app_server_client::DEFAULT_IN_PROCESS_CHANNEL_CAPACITY;
use codex_app_server_client::RemoteAppServerClient;
use codex_app_server_client::RemoteAppServerConnectArgs;
use codex_app_server_client::RemoteAppServerEndpoint;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::RemoteControlEnableResponse;
use codex_app_server_protocol::RequestId;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_cargo_bin::copy_executable;
use pretty_assertions::assert_eq;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;

#[path = "common/terminal_queries.rs"]
mod terminal_queries;

#[test]
fn winget_package_starts_and_reselects_daemon() -> Result<()> {
    if codex_app_server_daemon::is_elevated()? {
        eprintln!("requires a non-elevated Windows runner");
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("home");
    // An explicit CODEX_HOME must exist before any command resolves it.
    std::fs::create_dir(&home)?;
    let package = temp.path().join("WinGet/Packages/OpenAI.Codex");
    let target = format!("{}-pc-windows-msvc", std::env::consts::ARCH);
    let entrypoint = format!("codex-{target}.exe");
    let codex = package.join(&entrypoint);
    for directory in ["bin", "codex-path", "codex-resources/voice"] {
        std::fs::create_dir_all(package.join(directory))?;
    }
    copy_executable(&codex_utils_cargo_bin::cargo_bin("codex")?, &codex)?;
    for helper in [
        "codex-code-mode-host.exe",
        "codex-path/rg.exe",
        "codex-resources/codex-command-runner.exe",
        "codex-resources/codex-windows-sandbox-setup.exe",
    ] {
        std::fs::write(package.join(helper), b"runtime fixture")?;
    }
    let mut metadata = serde_json::json!({
        "layoutVersion": 1, "version": env!("CARGO_PKG_VERSION"),
        "target": target, "entrypoint": entrypoint
    });
    let manifest_bytes = serde_json::to_vec(&metadata)?;
    std::fs::write(package.join("codex-package.json"), &manifest_bytes)?;
    let checksum = format!("{:x}", Sha256::digest(std::fs::read(&codex)?));
    let voice_bytes = serde_json::to_vec(&serde_json::json!({
        "sha256": { &entrypoint: checksum, "codex-resources/voice/runtime": "untouched" }
    }))?;
    std::fs::write(
        package.join("codex-resources/voice/manifest.json"),
        &voice_bytes,
    )?;

    let current = home.join("packages/app-server-daemon/current");
    // Drop before temp so assertion failures also release the managed executable.
    struct StopDaemon(Command);
    impl Drop for StopDaemon {
        fn drop(&mut self) {
            let _ = self.0.output();
        }
    }
    let mut stop = Command::new(&codex);
    stop.env("CODEX_HOME", &home)
        .args(["app-server", "daemon", "stop"]);
    let mut daemon = StopDaemon(stop);
    for args in [
        vec!["start"],
        vec!["update", "--from-cli", "--yes"],
        vec!["update", "--from-cli", "--yes"],
    ] {
        let output = Command::new(&codex)
            .env("CODEX_HOME", &home)
            .args(["app-server", "daemon"])
            .args(&args)
            .output()?;
        ensure!(
            output.status.success(),
            "daemon {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let selected_metadata: Value =
        serde_json::from_slice(&std::fs::read(current.join("codex-package.json"))?)?;
    metadata["entrypoint"] = "bin/codex.exe".into();
    assert_eq!(selected_metadata, metadata);
    let selected_voice: Value = serde_json::from_slice(&std::fs::read(
        current.join("codex-resources/voice/manifest.json"),
    )?)?;
    assert_eq!(
        selected_voice,
        serde_json::json!({
            "sha256": {
                "bin/codex.exe": checksum,
                "codex-resources/voice/runtime": "untouched"
            }
        })
    );
    assert_eq!(
        std::fs::read(current.join("bin/codex-code-mode-host.exe"))?,
        b"runtime fixture"
    );
    let selected = current.canonicalize()?;
    std::fs::remove_file(package.join("codex-code-mode-host.exe"))?;
    let invalid = Command::new(&codex)
        .env("CODEX_HOME", &home)
        .args(["app-server", "daemon", "update", "--from-cli", "--yes"])
        .output()?;
    ensure!(
        !invalid.status.success(),
        "an incomplete WinGet package was accepted"
    );
    assert_eq!(current.canonicalize()?, selected);
    assert_eq!(
        std::fs::read(package.join("codex-package.json"))?,
        manifest_bytes
    );
    assert_eq!(
        std::fs::read(package.join("codex-resources/voice/manifest.json"))?,
        voice_bytes
    );
    let stopped = daemon.0.output()?;
    ensure!(
        stopped.status.success(),
        "failed to stop daemon: {}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    Ok(())
}

/// Stops this home's elevated daemon and removes its state, even after a failed assertion.
struct ElevatedState {
    codex: PathBuf,
    home: PathBuf,
    root: PathBuf,
}

impl ElevatedState {
    fn daemon(&self, codex: &Path, action: &str) -> Result<std::process::Output> {
        Ok(Command::new(codex)
            .env("CODEX_HOME", &self.home)
            .args(["app-server", "daemon", action])
            .output()?)
    }

    fn succeed(&self, codex: &Path, action: &str) -> Result<Value> {
        let output = self.daemon(codex, action)?;
        ensure!(
            output.status.success(),
            "daemon {action} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn fail(&self, codex: &Path, action: &str, expected: &str) -> Result<()> {
        let output = self.daemon(codex, action)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(!output.status.success(), "daemon {action} succeeded");
        ensure!(stderr.contains(expected), "daemon {action}: {stderr}");
        Ok(())
    }
}

impl Drop for ElevatedState {
    fn drop(&mut self) {
        if let Err(error) = self.daemon(&self.codex, "stop") {
            eprintln!("failed to stop the test daemon: {error:#}");
        }
        // A process that just exited can briefly hold its working directory.
        let mut removed = std::fs::remove_dir_all(&self.root);
        for _ in 0..50 {
            if removed.is_ok() || !self.root.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            removed = std::fs::remove_dir_all(&self.root);
        }
        if let Err(error) = removed
            && self.root.exists()
        {
            eprintln!("failed to remove {}: {error}", self.root.display());
        }
    }
}

#[tokio::test]
async fn elevated_daemon_serves_only_its_own_build_from_administrator_state() -> Result<()> {
    if !codex_app_server_daemon::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("home");
    std::fs::create_dir(&home)?;
    let codex = codex_utils_cargo_bin::cargo_bin("codex")?.canonicalize()?;
    let root = codex_app_server::daemon_state_root(&home)?;
    let state = ElevatedState {
        codex: codex.clone(),
        home: home.clone(),
        root: root.clone(),
    };

    let started = state.succeed(&codex, "start")?;
    assert_eq!(started["status"], "started");
    assert_eq!(started["backend"], "pid");
    let launched: PathBuf = serde_json::from_value(started["managedCodexPath"].clone())?;
    assert_eq!(launched, codex, "the elevated daemon must run in place");
    let socket: PathBuf = serde_json::from_value(started["socketPath"].clone())?;
    ensure!(socket.starts_with(&root), "{}", socket.display());
    ensure!(root.starts_with(codex_uds::elevated_state_base()?));
    for name in ["app-server-daemon", "app-server-control", "packages"] {
        ensure!(!home.join(name).exists(), "{name} leaked into CODEX_HOME");
    }
    ensure!(!root.join("packages").exists());
    ensure!(!root.join("app-server-daemon/daemon-updater.pid").exists());

    assert_eq!(state.succeed(&codex, "start")?["status"], "alreadyRunning");
    assert_eq!(state.succeed(&codex, "version")?["status"], "running");

    // Connect with the TUI's own local-daemon policy.
    let client = RemoteAppServerClient::connect_local_daemon(RemoteAppServerConnectArgs {
        required_human_approval: false,
        endpoint: RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::from_absolute_path(&socket)?,
        },
        client_name: "elevated-daemon-test".to_string(),
        client_version: "0.1.0".to_string(),
        experimental_api: true,
        mcp_server_openai_form_elicitation: false,
        opt_out_notification_methods: Vec::new(),
        channel_capacity: DEFAULT_IN_PROCESS_CHANNEL_CAPACITY,
    })
    .await?;
    let remote_control = client
        .request_typed::<RemoteControlEnableResponse>(ClientRequest::RemoteControlEnable {
            request_id: RequestId::Integer(1),
            params: None,
        })
        .await;
    ensure!(
        remote_control.is_err(),
        "remote control reached the administrator daemon"
    );
    client.shutdown().await?;

    // Another build reports the same version, so only the executable tells them apart.
    let other = temp.path().join("codex.exe");
    copy_executable(&codex, &other)?;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&other)?
        .write_all(b"another build")?;
    state.fail(&other, "start", "different Codex build")?;
    state.fail(&other, "version", "different Codex build")?;
    assert_eq!(state.succeed(&other, "restart")?["status"], "restarted");
    state.fail(&codex, "start", "different Codex build")?;
    assert_eq!(state.succeed(&codex, "stop")?["status"], "stopped");

    // A server that no lifecycle command started is never adopted.
    let mut unmanaged = Command::new(&codex)
        .env("CODEX_HOME", &home)
        .args(["app-server", "--listen", "unix://"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let refused = tokio::time::timeout(Duration::from_secs(60), async {
        while codex_app_server_daemon::probe_app_server_version(&socket)
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        state.fail(&codex, "start", "not managed")
    })
    .await
    .context("the unmanaged server did not listen");
    unmanaged.kill()?;
    unmanaged.wait()?;
    refused??;
    Ok(())
}

fn local_app_data(home: &Path, pane: &str) -> PathBuf {
    home.join("local-app-data").join(pane)
}

/// A real Codex TUI in its own pseudoterminal, started the way an administrator types `codex`.
struct Terminal {
    session: codex_utils_pty::ProcessHandle,
    output: Arc<Mutex<String>>,
}

impl Terminal {
    async fn open(state: &ElevatedState, cwd: &Path, pane: &str, args: &[&str]) -> Result<Self> {
        let mut env: HashMap<String, String> = std::env::vars().collect();
        // Approvals must never reach the operator's own dock.
        let local_app_data = local_app_data(&state.home, pane);
        std::fs::create_dir_all(&local_app_data)?;
        for key in [
            "CODEX_EXEC_SERVER_URL",
            "CODEX_ACCESS_TOKEN",
            "CODEX_API_KEY",
            "OPENAI_API_KEY",
        ] {
            env.remove(key);
        }
        env.extend(
            [
                ("CODEX_HOME", state.home.to_string_lossy().as_ref()),
                ("CODEX_SQLITE_HOME", state.home.to_string_lossy().as_ref()),
                ("NO_PROXY", "127.0.0.1,localhost"),
                ("TERM", "xterm-256color"),
                ("PANE_NAME", pane),
                ("LOCALAPPDATA", local_app_data.to_string_lossy().as_ref()),
            ]
            .map(|(key, value)| (key.to_string(), value.to_string())),
        );
        let spawned = codex_utils_pty::spawn_pty_process(
            state.codex.as_os_str(),
            &["--no-alt-screen"]
                .iter()
                .chain(args)
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            cwd,
            &env,
            /*arg0*/ &None,
            codex_utils_pty::TerminalSize {
                rows: 40,
                cols: 120,
            },
            codex_utils_pty::ChildFds::Inherited(&[]),
        )
        .await?;
        let output = Arc::new(Mutex::new(String::new()));
        let writer = spawned.session.writer_sender();
        let mut stdout = spawned.stdout_rx;
        // Drain continuously, so an idle test step never blocks the TUI.
        tokio::spawn({
            let output = Arc::clone(&output);
            async move {
                let mut queries = terminal_queries::TerminalQueries::default();
                while let Some(bytes) = stdout.recv().await {
                    output
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push_str(&String::from_utf8_lossy(&bytes));
                    let replies = queries.feed(&bytes);
                    if !replies.is_empty() && writer.send(replies).await.is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Self {
            session: spawned.session,
            output,
        })
    }

    fn screen(&self) -> String {
        let mut screen = vt100::Parser::new(
            /*rows*/ 40, /*cols*/ 120, /*scrollback_len*/ 0,
        );
        screen.process(self.output().as_bytes());
        screen.screen().contents()
    }

    fn output(&self) -> String {
        self.output
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn enter(&self, text: &str) -> Result<()> {
        // A key that arrives with the text counts as a pasted newline.
        for input in [text, "\r"] {
            self.session
                .writer_sender()
                .send(input.as_bytes().to_vec())
                .await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    async fn quit(&self) -> Result<()> {
        self.enter("/quit").await?;
        eventually("the TUI to exit", Duration::from_secs(30), async || {
            Ok(self.session.has_exited().then_some(()))
        })
        .await
        .with_context(|| self.output())
    }
}

async fn eventually<T>(
    what: &str,
    limit: Duration,
    mut check: impl AsyncFnMut() -> Result<Option<T>>,
) -> Result<T> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if let Some(value) = check().await? {
            return Ok(value);
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The parent of every live process that runs `executable`.
fn parents_of(executable: &Path) -> Result<Vec<u32>> {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg("Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $env:WORKER | ForEach-Object ParentProcessId")
        .env("WORKER", executable)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)?
        .split_whitespace()
        .map(|pid| Ok(pid.parse()?))
        .collect()
}

/// Whether the model received a turn containing `prompt`.
async fn model_saw(server: &MockServer, prompt: &str) -> Result<Option<()>> {
    let requests = server.received_requests().await.context("requests")?;
    Ok(requests
        .iter()
        .any(|request| String::from_utf8_lossy(&request.body).contains(prompt))
        .then_some(()))
}

/// A Codex home with a mock model and one shareable MCP server, for real elevated terminals.
struct SharedHome {
    // Stops the daemon and removes its state before the directories below go away.
    state: ElevatedState,
    project: PathBuf,
    worker: PathBuf,
    server: MockServer,
    _temp: tempfile::TempDir,
}

impl SharedHome {
    async fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let project = temp.path().join("project");
        std::fs::create_dir(&home)?;
        std::fs::create_dir(&project)?;
        // A private copy identifies this test's workers among other running fixtures.
        let worker = std::path::absolute(temp.path().join("shared-worker.exe"))?;
        copy_executable(
            &codex_utils_cargo_bin::cargo_bin("test_stdio_server")?,
            &worker,
        )?;
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(
                        app_test_support::create_final_assistant_message_sse_response("done")?,
                    ),
            )
            .mount(&server)
            .await;
        app_test_support::MockResponsesConfig::new(&server.uri())
            .with_root_config("check_for_update_on_startup = false")
            .with_extra_config(&format!(
                "[mcp_servers.shared]\ncommand = {worker}\nenabled_tools = [\"echo\"]\n\
                 [mcp_servers.shared.env]\nMCP_TEST_DYNAMIC_SERVER_METADATA = \"1\"\n\
                 [projects.{project}]\ntrust_level = \"trusted\"\n",
                worker = toml::Value::String(worker.to_string_lossy().into_owned()),
                project = serde_json::to_string(&project)?,
            ))
            .write(&home)?;
        let root = codex_app_server::daemon_state_root(&home)?;
        let state = ElevatedState {
            codex: codex_utils_cargo_bin::cargo_bin("codex")?.canonicalize()?,
            home,
            root,
        };
        Ok(Self {
            state,
            project,
            worker,
            server,
            _temp: temp,
        })
    }

    fn daemon_pid(&self) -> Option<u32> {
        let record = std::fs::read(self.state.root.join("app-server-daemon/daemon.pid")).ok()?;
        let record: Value = serde_json::from_slice(&record).ok()?;
        record["pid"].as_u64()?.try_into().ok()
    }

    async fn open(&self, args: &[&str]) -> Result<Terminal> {
        self.open_pane("unnamed", args).await
    }

    async fn open_pane(&self, pane: &str, args: &[&str]) -> Result<Terminal> {
        Terminal::open(&self.state, &self.project, pane, args).await
    }

    /// Makes the model answer the turn containing `prompt` with one shell command.
    async fn run_on(&self, prompt: &'static str, command: &str) {
        self.call_on(
            prompt,
            serde_json::json!({ "cmd": command, "yield_time_ms": 10_000 }),
        )
        .await;
    }

    async fn call_on(&self, prompt: &'static str, arguments: Value) {
        let call = core_test_support::responses::ev_function_call(
            prompt,
            "exec_command",
            &arguments.to_string(),
        );
        Mock::given(wiremock::matchers::method("POST"))
            .and(move |request: &wiremock::Request| {
                let body = String::from_utf8_lossy(&request.body);
                body.contains(prompt) && !body.contains("function_call_output")
            })
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(core_test_support::responses::sse(vec![
                        core_test_support::responses::ev_response_created(prompt),
                        call,
                        core_test_support::responses::ev_completed(prompt),
                    ])),
            )
            .with_priority(1)
            .mount(&self.server)
            .await;
    }

    /// Waits until the model received a turn containing `prompt`.
    async fn served(&self, terminal: &Terminal, prompt: &str) -> Result<()> {
        eventually(prompt, LIMIT, async || {
            model_saw(&self.server, prompt).await
        })
        .await
        .with_context(|| terminal.output())
    }
}

const LIMIT: Duration = Duration::from_secs(120);

/// Private memory in MiB and number of the live processes that run `executable`.
fn private_memory(executable: &Path) -> Result<(u64, usize)> {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(r"$plain = { param($path) $path -replace '^\\\\\?\\', '' }; Get-CimInstance Win32_Process | Where-Object { (& $plain $_.ExecutablePath) -eq (& $plain $env:MEASURED) } | ForEach-Object PrivatePageCount")
        .env("MEASURED", executable)
        .output()?;
    ensure!(output.status.success(), "process query failed");
    let sizes = String::from_utf8(output.stdout)?
        .split_whitespace()
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()?;
    Ok((sizes.iter().sum::<u64>() / (1024 * 1024), sizes.len()))
}

/// Prints what five concurrent terminals cost with and without the shared daemon. The small
/// fixture stands in for one MCP server, so real servers save more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "benchmark: starts ten terminals"]
async fn five_elevated_terminals_use_less_memory_with_the_daemon() -> Result<()> {
    if !codex_app_server_daemon::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let prompts = ["prompt-a", "prompt-b", "prompt-c", "prompt-d", "prompt-e"];
    let mut totals = Vec::new();
    for (mode, arguments, workers) in [
        ("embedded", vec!["--no-daemon"], prompts.len()),
        ("daemon", Vec::new(), 1),
    ] {
        let home = SharedHome::new().await?;
        let mut terminals = Vec::new();
        for prompt in prompts {
            let mut arguments = arguments.clone();
            arguments.push(prompt);
            let terminal = home.open(&arguments).await?;
            home.served(&terminal, prompt).await?;
            terminals.push(terminal);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let (codex, codex_count) = private_memory(&home.state.codex)?;
        let (worker, worker_count) = private_memory(&home.worker)?;
        println!(
            "{mode}: {codex} MiB in {codex_count} codex processes, {worker} MiB in {worker_count} MCP workers"
        );
        assert_eq!(worker_count, workers, "{mode}");
        totals.push(codex + worker);
        for terminal in &terminals {
            terminal.quit().await?;
        }
    }
    ensure!(totals[1] < totals[0], "{totals:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elevated_terminals_keep_their_cost_footer_and_dock_approvals() -> Result<()> {
    if !codex_app_server_daemon::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let home = SharedHome::new().await?;
    let config = home.state.home.join("config.toml");
    let mut contents: toml::Table = std::fs::read_to_string(&config)?.parse()?;
    contents.insert("model".into(), "gpt-5.4".into());
    contents.insert("approval_policy".into(), "on-request".into());
    contents.insert(
        "tui".into(),
        toml::toml! { status_line = ["local-token-cost"] }.into(),
    );
    std::fs::write(&config, toml::to_string(&contents)?)?;

    // 100,000 input tokens at $2.50 per million.
    Mock::given(wiremock::matchers::method("POST"))
        .and(|request: &wiremock::Request| {
            String::from_utf8_lossy(&request.body).contains("priced-prompt")
        })
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(core_test_support::responses::sse(vec![
                    core_test_support::responses::ev_response_created("priced"),
                    core_test_support::responses::ev_assistant_message("priced", "done"),
                    core_test_support::responses::ev_completed_with_tokens("priced", 100_000),
                ])),
        )
        .with_priority(1)
        .mount(&home.server)
        .await;
    let priced = home.open(&["priced-prompt"]).await?;
    eventually("the cost footer", LIMIT, async || {
        Ok(priced.screen().contains("API est ~$0.25").then_some(()))
    })
    .await
    .with_context(|| priced.screen())?;

    // Each terminal has its own dock. Only the user interface of the dock is a stand-in.
    let mut terminals = Vec::new();
    for (pane, prompt, decision) in [
        ("accepting", "accepted-prompt", "accept"),
        ("declining", "declined-prompt", "decline"),
    ] {
        let alerts = local_app_data(&home.state.home, pane).join("RemainingQuotaDock/alerts");
        std::fs::create_dir_all(&alerts)?;
        std::fs::write(alerts.join("manual-approvals.enabled"), "")?;
        std::fs::write(
            alerts.join("dock-alert.ps1"),
            format!("[Console]::In.ReadToEnd() | Set-Content card.json\nWrite-Output {decision}"),
        )?;
        let marker = home.project.join(pane);
        home.call_on(
            prompt,
            serde_json::json!({
                "cmd": format!("Set-Content -LiteralPath '{}' -Value ran", marker.display()),
                "yield_time_ms": 10_000,
                "sandbox_permissions": "require_escalated",
                "justification": "Test approval request.",
            }),
        )
        .await;
        let terminal = home.open_pane(pane, &[prompt]).await?;
        eventually("the dock card", LIMIT, async || {
            let card = std::fs::read_to_string(alerts.join("card.json")).unwrap_or_default();
            Ok(card.contains(pane).then_some(()))
        })
        .await
        .with_context(|| terminal.screen())?;
        terminals.push((terminal, marker));
    }
    let (accepting, accepted) = &terminals[0];
    eventually("the accepted command", LIMIT, async || {
        Ok(accepted.exists().then_some(()))
    })
    .await
    .with_context(|| accepting.screen())?;
    let (declining, declined) = &terminals[1];
    // The terminal takes another turn only after the dock settled its approval.
    eventually("a turn after the declined command", LIMIT, async || {
        declining.enter("after-decline").await?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        model_saw(&home.server, "after-decline").await
    })
    .await
    .with_context(|| declining.screen())?;
    ensure!(!declined.exists(), "a declined command ran");
    ensure!(home.daemon_pid().is_some(), "no daemon was used");
    for terminal in [&priced, accepting, declining] {
        terminal.quit().await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elevated_terminals_share_one_daemon_and_worker_until_the_last_one_exits() -> Result<()> {
    if !codex_app_server_daemon::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let home = SharedHome::new().await?;

    // Both launch at once with no daemon running: one starts it and the other waits.
    let (first, second) =
        tokio::try_join!(home.open(&["first-prompt"]), home.open(&["second-prompt"]),)?;
    for (terminal, prompt) in [(&first, "first-prompt"), (&second, "second-prompt")] {
        home.served(terminal, prompt).await?;
    }
    let pid = home
        .daemon_pid()
        .with_context(|| format!("no daemon was started: {}", first.output()))?;
    assert_eq!(
        parents_of(&home.worker)?,
        vec![pid],
        "expected one shared worker"
    );
    first.enter("/status").await?;
    eventually("the daemon name in /status", LIMIT, async || {
        let named = first.output().contains("Administrator background server");
        Ok(named.then_some(()))
    })
    .await
    .with_context(|| first.output())?;
    first.session.writer_sender().send(b"\x03".to_vec()).await?;

    // A crash leaves a stale record. Both terminals recover onto one replacement.
    let killed = Command::new("taskkill.exe")
        .args(["/F", "/PID", &pid.to_string()])
        .output()?;
    ensure!(killed.status.success(), "failed to stop the test daemon");
    let replacement = eventually("a replacement daemon", LIMIT, async || {
        Ok(home.daemon_pid().filter(|current| *current != pid))
    })
    .await
    .with_context(|| first.output())?;
    for (terminal, prompt) in [(&first, "third-prompt"), (&second, "fourth-prompt")] {
        eventually(prompt, LIMIT, async || {
            terminal.enter(prompt).await?;
            tokio::time::sleep(Duration::from_secs(3)).await;
            model_saw(&home.server, prompt).await
        })
        .await
        .with_context(|| terminal.output())?;
    }
    assert_eq!(home.daemon_pid(), Some(replacement));
    assert_eq!(parents_of(&home.worker)?, vec![replacement]);

    // The daemon outlives a closed terminal and serves the ones that resume or fork its session.
    first.quit().await?;
    for (action, prompt) in [("resume", "fifth-prompt"), ("fork", "sixth-prompt")] {
        let terminal = home.open(&[action, "--last", prompt]).await?;
        home.served(&terminal, prompt).await?;
        assert_eq!(home.daemon_pid(), Some(replacement), "{action}");
        assert_eq!(parents_of(&home.worker)?, vec![replacement], "{action}");
        terminal.quit().await?;
    }

    // It ends with the last terminal, and takes its worker with it.
    assert_eq!(
        home.state.succeed(&home.state.codex, "version")?["status"],
        "running"
    );
    second.quit().await?;
    // Probing the daemon would count as use, so look at the process itself.
    eventually("the idle daemon to exit", LIMIT, async || {
        let found = Command::new("tasklist.exe")
            .args(["/NH", "/FI", &format!("PID eq {replacement}")])
            .output()?;
        ensure!(found.status.success(), "tasklist failed");
        let running = String::from_utf8_lossy(&found.stdout).contains(&replacement.to_string());
        Ok((!running).then_some(()))
    })
    .await?;
    eventually("the worker to exit", Duration::from_secs(10), async || {
        Ok(parents_of(&home.worker)?.is_empty().then_some(()))
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elevated_terminals_keep_their_environment_and_leave_no_command_behind() -> Result<()> {
    if !codex_app_server_daemon::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let home = SharedHome::new().await?;
    let show = "Write-Output \"pane-$env:PANE_NAME-end\"";
    home.run_on("first-prompt", show).await;
    home.run_on("second-prompt", show).await;
    let started = home.project.join("command.pid");
    home.run_on(
        "endless-prompt",
        &format!(
            "Set-Content -LiteralPath '{}' -Value $PID; Start-Sleep -Seconds 600",
            started.display()
        ),
    )
    .await;

    let full_access = ["--sandbox", "danger-full-access"];
    let open = async |pane: &str, prompt: &str| {
        home.open_pane(pane, &[full_access[0], full_access[1], prompt])
            .await
    };
    let first = open("first", "first-prompt").await?;
    home.served(&first, "pane-first-end").await?;
    let second = open("second", "second-prompt").await?;
    home.served(&second, "pane-second-end").await?;
    let daemon = home.daemon_pid().context("no daemon was started")?;

    let third = open("third", "endless-prompt").await?;
    let command = eventually("the command to start", LIMIT, async || {
        Ok(std::fs::read_to_string(&started)
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok()))
    })
    .await
    .with_context(|| third.output())?;
    third.session.terminate();
    eventually("the command to stop", Duration::from_secs(40), async || {
        let found = Command::new("tasklist.exe")
            .args(["/NH", "/FI", &format!("PID eq {command}")])
            .output()?;
        ensure!(found.status.success(), "tasklist failed");
        let running = String::from_utf8_lossy(&found.stdout).contains(&command.to_string());
        Ok((!running).then_some(()))
    })
    .await?;

    // The other terminals keep their daemon.
    second.enter("later-prompt").await?;
    home.served(&second, "later-prompt").await?;
    assert_eq!(home.daemon_pid(), Some(daemon));
    first.quit().await?;
    second.quit().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elevated_terminal_runs_embedded_with_a_warning_beside_another_build() -> Result<()> {
    if !codex_app_server_daemon::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let home = SharedHome::new().await?;
    let other = home.project.join("codex.exe");
    copy_executable(&home.state.codex, &other)?;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&other)?
        .write_all(b"another build")?;
    home.state.succeed(&other, "start")?;
    let pid = home.daemon_pid().context("no daemon record")?;

    let terminal = home.open(&["embedded-prompt"]).await?;
    home.served(&terminal, "embedded-prompt").await?;
    assert_eq!(home.daemon_pid(), Some(pid));
    let parents = parents_of(&home.worker)?;
    ensure!(
        parents.len() == 1 && !parents.contains(&pid),
        "{parents:?} includes the other build's daemon {pid}"
    );
    // F2 opens the warning center. The fixture's unknown model causes the first warning.
    for key in ["\x1bOQ", "\x1b[C"] {
        terminal
            .session
            .writer_sender()
            .send(key.as_bytes().to_vec())
            .await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eventually("the fallback warning", LIMIT, async || {
        let shown = terminal
            .screen()
            .contains("Running without the administrator background server");
        Ok(shown.then_some(()))
    })
    .await
    .with_context(|| terminal.output())
}
