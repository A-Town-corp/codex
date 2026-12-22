use pretty_assertions::assert_eq;

use super::DaemonInstance;

#[test]
fn standard_instance_keeps_state_in_codex_home() -> std::io::Result<()> {
    let home = tempfile::TempDir::new()?;
    assert_eq!(
        DaemonInstance::Standard.state_root(home.path())?,
        home.path()
    );
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn only_the_standard_instance_exists_outside_windows() -> std::io::Result<()> {
    let home = tempfile::TempDir::new()?;
    assert_eq!(DaemonInstance::current()?, DaemonInstance::Standard);
    assert!(DaemonInstance::Elevated.state_root(home.path()).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn elevated_state_is_separate_for_each_home() -> std::io::Result<()> {
    if DaemonInstance::current()? != DaemonInstance::Elevated {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let first = tempfile::TempDir::new()?;
    let second = tempfile::TempDir::new()?;
    let root = DaemonInstance::Elevated.state_root(first.path())?;
    assert_eq!(
        root.parent(),
        Some(codex_uds::elevated_state_base()?.as_path())
    );
    assert_ne!(root, DaemonInstance::Elevated.state_root(second.path())?);
    // Equivalent spellings of one home must reach the same daemon.
    for home in [
        std::fs::canonicalize(first.path())?,
        first.path().to_string_lossy().to_uppercase().into(),
    ] {
        assert_eq!(DaemonInstance::Elevated.state_root(&home)?, root);
    }
    // Resolving paths must not create state, and every path must follow the instance.
    assert!(!root.exists());
    let socket = super::super::app_server_control_socket_path(first.path())?;
    let lock = super::super::app_server_startup_lock_path(first.path())?;
    assert!(socket.as_path().starts_with(&root));
    assert!(lock.as_path().starts_with(&root));
    // Validation adds an extended-length prefix before binding.
    let bound = format!(r"\\?\{}", socket.display());
    assert!(bound.len() <= 107, "{} bytes: {bound}", bound.len());
    Ok(())
}

#[cfg(windows)]
#[test]
fn remote_default_never_selects_the_elevated_daemon() -> std::io::Result<()> {
    let home = tempfile::TempDir::new()?;
    let default = super::super::default_remote_socket_path(home.path());
    match DaemonInstance::current()? {
        DaemonInstance::Standard => assert_eq!(
            default?,
            super::super::app_server_control_socket_path(home.path())?
        ),
        DaemonInstance::Elevated => assert_eq!(
            default.expect_err("elevated default").kind(),
            std::io::ErrorKind::PermissionDenied
        ),
    }
    Ok(())
}
