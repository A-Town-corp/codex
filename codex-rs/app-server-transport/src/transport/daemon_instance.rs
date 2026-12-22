//! Selects which of the two isolated Windows app-server daemons a process belongs to.
//! Every daemon path derives from this choice, so the two never share state.

use std::io::Result as IoResult;
use std::path::Path;
use std::path::PathBuf;

/// The daemon matching a process's own privileges. Other platforms only have `Standard`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonInstance {
    /// Serves ordinary sessions, with state in CODEX_HOME.
    Standard,
    /// Serves Windows administrator sessions, with state only administrators can access.
    Elevated,
}

impl DaemonInstance {
    /// Reads this process's own token. Arguments, environment and names never select it.
    pub fn current() -> IoResult<Self> {
        #[cfg(windows)]
        if codex_uds::is_elevated()? {
            return Ok(Self::Elevated);
        }
        Ok(Self::Standard)
    }

    /// The directory that holds this instance's daemon state for `codex_home`.
    /// Fails if existing elevated state is not administrator-only.
    pub fn state_root(self, codex_home: &Path) -> IoResult<PathBuf> {
        match self {
            Self::Standard => Ok(codex_home.to_path_buf()),
            #[cfg(windows)]
            Self::Elevated => {
                let root = codex_uds::elevated_state_base()?.join(elevated_state_name(codex_home)?);
                codex_uds::validate_elevated_state_root(&root)?;
                Ok(root)
            }
            #[cfg(not(windows))]
            Self::Elevated => Err(std::io::ErrorKind::Unsupported.into()),
        }
    }
}

/// Separates users and Codex homes. A digest keeps the socket path within its 107 bytes.
#[cfg(windows)]
fn elevated_state_name(codex_home: &Path) -> IoResult<String> {
    use sha2::Digest;
    use sha2::Sha256;
    use std::os::windows::ffi::OsStrExt;

    const NAME_BYTES: usize = 12;

    // A default home may not exist yet. Its lexical path matches the later canonical one
    // except for the extended-length prefix, which is removed below.
    let home = std::fs::canonicalize(codex_home).or_else(|_| std::path::absolute(codex_home))?;
    let mut hasher = Sha256::new();
    hasher.update(codex_uds::current_user_sid()?);
    hasher.update([0]);
    for unit in home.as_os_str().encode_wide().skip(
        if home.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
            4
        } else {
            0
        },
    ) {
        // Drive paths are case-insensitive. ASCII folding covers the drive letter.
        let unit = u8::try_from(unit).map_or(unit, |byte| byte.to_ascii_lowercase().into());
        hasher.update(unit.to_le_bytes());
    }
    Ok(hasher.finalize()[..NAME_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
#[path = "daemon_instance_tests.rs"]
mod tests;
