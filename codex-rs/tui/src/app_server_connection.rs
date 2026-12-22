//! Applies the selected server's socket policy on initial connections and reconnects.
//! An administrator daemon that crashed or exited when idle is replaced before giving up.

use crate::AppServerTarget;
#[cfg(windows)]
use crate::DEFAULT_IN_PROCESS_CHANNEL_CAPACITY;
use crate::connect_remote_app_server;
use codex_app_server_client::AppServerClient;
#[cfg(windows)]
use codex_app_server_client::RemoteAppServerClient;
#[cfg(windows)]
use codex_app_server_client::RemoteAppServerConnectArgs;
#[cfg(windows)]
use codex_app_server_client::RemoteAppServerEndpoint;
#[cfg(windows)]
use codex_utils_absolute_path::AbsolutePathBuf;

pub(crate) async fn connect(target: &AppServerTarget) -> color_eyre::Result<AppServerClient> {
    let connected = connect_once(target).await;
    if connected.is_err() && restore_elevated_daemon(target).await? {
        return connect_once(target).await;
    }
    connected
}

/// Makes sure the administrator daemon behind `target` runs, and is this build. Returns false
/// for every other target, and after someone stopped the daemon on purpose.
pub(crate) async fn restore_elevated_daemon(target: &AppServerTarget) -> color_eyre::Result<bool> {
    #[cfg(windows)]
    if let AppServerTarget::LocalDaemon {
        endpoint: RemoteAppServerEndpoint::UnixSocket { socket_path },
        ..
    } = target
    {
        return Box::pin(codex_app_server_daemon::restore_elevated_daemon(
            socket_path.as_path(),
        ))
        .await
        .map_err(|err| color_eyre::eyre::eyre!("{err:#}"));
    }
    #[cfg(not(windows))]
    let _ = target;
    Ok(false)
}

async fn connect_once(target: &AppServerTarget) -> color_eyre::Result<AppServerClient> {
    match target {
        AppServerTarget::Cloud => {
            color_eyre::eyre::bail!("Reopen Codex to reconnect the cloud backend.");
        }
        AppServerTarget::Embedded => {
            color_eyre::eyre::bail!("embedded sessions have no remote connection");
        }
        #[cfg(windows)]
        AppServerTarget::LocalDaemon {
            endpoint: RemoteAppServerEndpoint::UnixSocket { socket_path },
            ..
        } => {
            // Revalidate at the real connection, not just the earlier discovery probe.
            let (socket_path, _directory) =
                codex_uds::validate_private_socket_path(socket_path.as_path())?;
            let app_server =
                RemoteAppServerClient::connect_local_daemon(RemoteAppServerConnectArgs {
                    required_human_approval: true,
                    endpoint: RemoteAppServerEndpoint::UnixSocket {
                        socket_path: AbsolutePathBuf::from_absolute_path_checked(socket_path)?,
                    },
                    client_name: "codex-tui".to_string(),
                    client_version: env!("CARGO_PKG_VERSION").to_string(),
                    experimental_api: true,
                    mcp_server_openai_form_elicitation: false,
                    opt_out_notification_methods: Vec::new(),
                    channel_capacity: DEFAULT_IN_PROCESS_CHANNEL_CAPACITY,
                })
                .await?;
            Ok(AppServerClient::Remote(app_server))
        }
        AppServerTarget::LocalDaemon { endpoint, .. } | AppServerTarget::Remote { endpoint } => {
            connect_remote_app_server(endpoint.clone()).await
        }
    }
}
