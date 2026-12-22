//! Invocation overrides apply on fresh starts or explicitly confirmed managed restarts.
//! The lifecycle lock serializes persistence against other clients and updates.

use crate::Caller;
use crate::Daemon;
use crate::LifecycleOutput;
use crate::ensure_supported_platform;
use crate::telemetry::StartError;
use anyhow::Result;
use anyhow::ensure;
use codex_app_server_transport::DaemonInstance;
use std::collections::BTreeMap;
use std::path::Path;

/// Start a missing daemon with these features, preserving other saved overrides,
/// or leave a running daemon unchanged.
/// Callers must check the running server's configuration before using it.
/// Startup diagnostics go to tracing, so a caller with a live TUI can keep rendering.
pub async fn start_with_features(features: &BTreeMap<String, bool>) -> Result<LifecycleOutput> {
    start_with_saved_features(features, Caller::FeatureAwareCommand)
        .await
        .map_err(|err| err.error)
}

/// Starts the daemon and classifies failures for the TUI startup counter.
/// On reuse, reports the running server's version and omits the installed binary's version.
pub async fn start_with_features_classified(
    features: &BTreeMap<String, bool>,
) -> Result<LifecycleOutput, StartError> {
    start_with_saved_features(features, Caller::TuiAutoStart).await
}

/// Replaces the administrator daemon behind `socket_path` if it crashed or exited when idle,
/// and checks that a running one is this build. Returns whether there is a daemon to connect to.
/// Does nothing for other sockets, or after an explicit stop, which removes the PID record.
pub async fn restore_elevated_daemon(socket_path: &Path) -> Result<bool> {
    if DaemonInstance::current()? != DaemonInstance::Elevated {
        return Ok(false);
    }
    let mut daemon = Daemon::from_environment()?;
    if daemon.socket_path != socket_path {
        return Ok(false);
    }
    daemon.caller = Caller::TuiAutoStart;
    let _operation_lock = daemon.acquire_operation_lock().await?;
    if !tokio::fs::try_exists(&daemon.pid_file).await? {
        return Ok(false);
    }
    let features = daemon.load_settings().await?.feature_overrides;
    Box::pin(daemon.start(&features))
        .await
        .map_err(|err| err.error)?;
    Ok(true)
}

async fn start_with_saved_features(
    features: &BTreeMap<String, bool>,
    caller: Caller,
) -> Result<LifecycleOutput, StartError> {
    ensure_supported_platform().map_err(StartError::at("preflight"))?;
    let mut daemon = Daemon::from_environment().map_err(StartError::at("environment"))?;
    daemon.caller = caller;
    let _operation_lock = daemon
        .acquire_operation_lock()
        .await
        .map_err(StartError::at("operation_lock"))?;
    let selected = daemon
        .current_installation()
        .map_err(StartError::at("select_installation"))?;
    let mut overrides = selected
        .load_settings()
        .await
        .map_err(StartError::at("load_settings"))?
        .feature_overrides;
    overrides.extend(features.clone());
    Box::pin(selected.start(&overrides)).await
}

/// Apply confirmed feature settings to an existing managed daemon and restart it.
/// Callers must obtain consent for changes to shared services and interrupted work,
/// then verify effective server compatibility after this operation completes.
pub async fn restart_with_features(features: &BTreeMap<String, bool>) -> Result<LifecycleOutput> {
    ensure_supported_platform()?;
    let daemon = Daemon::from_environment()?;
    let _operation_lock = daemon.acquire_operation_lock().await?;
    let selected = daemon.current_installation()?;
    Box::pin(selected.restart_with_features_locked(features)).await
}

impl Daemon {
    pub(super) async fn restart(
        &self,
        features: &BTreeMap<String, bool>,
    ) -> Result<LifecycleOutput> {
        let mut settings = self.load_settings().await?;
        // Explicit requests replace saved aliases as well as canonical keys.
        settings.feature_overrides.retain(|name, _| {
            let canonical = codex_features::feature_for_key(name)
                .map(codex_features::Feature::key)
                .unwrap_or(name);
            !features.contains_key(canonical)
        });
        settings.feature_overrides.extend(features.clone());
        self.restart_with_settings(settings).await
    }

    pub(super) async fn restart_with_features_locked(
        &self,
        features: &BTreeMap<String, bool>,
    ) -> Result<LifecycleOutput> {
        let mut settings = self.load_settings().await?;
        ensure!(
            self.running_backend_instance(&settings).await?.is_some(),
            "no running managed daemon; rerun the command to check the current server"
        );
        let previous = settings.feature_overrides.clone();
        settings.feature_overrides.extend(features.clone());
        if settings.feature_overrides == previous {
            return self.start(&previous).await.map_err(|err| err.error);
        }
        self.restart_with_settings(settings).await
    }
}
