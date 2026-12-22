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
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;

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
