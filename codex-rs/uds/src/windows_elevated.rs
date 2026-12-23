//! Administrator-only state directories for the elevated app-server daemon.
//!
//! Every process of a UAC administrator shares one user SID, so a user-only DACL cannot
//! separate their elevated and standard daemons. Elevated state lives under the ProgramData
//! known folder, where standard processes can neither replace nor rename its directories.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::OwnedHandle;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::path::Prefix;
use std::ptr;

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::FOLDERID_ProgramData;
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

use crate::windows_security::DirectoryAccess;
use crate::windows_security::create_private_directory;
use crate::windows_socket_validation::validate_directory;

// Socket addresses hold 107 bytes, so this name and its children must stay short.
const ELEVATED_STATE_DIR_NAME: &str = "CodexElevated";

/// The administrator-owned parent of every elevated daemon's state.
pub fn elevated_state_base() -> io::Result<PathBuf> {
    let mut raw = ptr::null_mut();
    // SAFETY: the folder ID and output pointer are valid for the call. A null token selects
    // the calling user, and ProgramData is machine-wide.
    let status = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_ProgramData,
            /*dwflags*/ 0,
            ptr::null_mut(),
            &mut raw,
        )
    };
    let folder = (status >= 0 && !raw.is_null()).then(|| {
        let mut length = 0;
        // SAFETY: a successful call returns a NUL-terminated string that we own until freed.
        unsafe {
            while *raw.add(length) != 0 {
                length += 1;
            }
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, length)))
        }
    });
    // SAFETY: the pointer is null or came from SHGetKnownFolderPath, even on failure.
    unsafe { CoTaskMemFree(raw.cast_const().cast()) };
    let folder = folder.ok_or_else(|| {
        io::Error::other(format!(
            "cannot locate the ProgramData folder: HRESULT {status:#010x}"
        ))
    })?;
    // Later validation canonicalizes parents. Resolve a relocated folder now so both agree.
    Ok(plain_absolute(&std::fs::canonicalize(folder)?)?.join(ELEVATED_STATE_DIR_NAME))
}

/// Refuses elevated state whose existing directories are not administrator-only.
/// Missing directories are fine: preparation creates them before anything is written.
pub fn validate_elevated_state_root(root: &Path) -> io::Result<()> {
    let base = elevated_state_base()?;
    let levels = levels_below(&base, root)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "elevated daemon state must be in the administrator directory",
        )
    })?;
    match validate_levels(&levels) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result.map(|_| ()),
    }
}

/// Whether `path` is inside the administrator-owned base, whoever asks.
pub fn is_elevated_state_path(path: &Path) -> io::Result<bool> {
    Ok(levels_below(&elevated_state_base()?, path)?.is_some())
}

/// The directories an elevated process must find administrator-only before it uses `path`:
/// every level from the base down, or just `path` when a caller named another location.
/// None in a standard process, where the user-only policy applies.
pub(super) fn elevated_levels(path: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    if !crate::windows_peer::is_elevated()? {
        return Ok(None);
    }
    if let Some(levels) = levels_below(&elevated_state_base()?, path)? {
        return Ok(Some(levels));
    }
    let path = plain_absolute(path)?;
    let resolved = resolve_existing(&path)?;
    if !matches!(
        resolved.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "elevated daemon path must be on a local drive",
        ));
    }
    // Keep the caller's last component: validation refuses it if it is a link.
    Ok(Some(vec![path]))
}

fn levels_below(base: &Path, path: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    let path = plain_absolute(path)?;
    // The path as written comes first, so that a link inside the base is refused, not followed.
    let resolved;
    let relative = if let Some(relative) = strip_base(base, &path) {
        relative
    } else {
        resolved = resolve_existing(&path)?;
        let Some(relative) = strip_base(base, &resolved) else {
            return Ok(None);
        };
        relative
    };
    let mut levels = vec![base.to_path_buf()];
    let mut level = base.to_path_buf();
    for component in relative.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "elevated daemon path must not contain relative components",
            ));
        }
        level.push(component);
        levels.push(level.clone());
    }
    Ok(Some(levels))
}

/// Like `Path::strip_prefix`, but ignores ASCII case as Windows does.
fn strip_base<'a>(base: &Path, path: &'a Path) -> Option<&'a Path> {
    let mut components = path.components();
    base.components()
        .all(|expected| {
            components.next().is_some_and(|component| {
                component
                    .as_os_str()
                    .eq_ignore_ascii_case(expected.as_os_str())
            })
        })
        .then_some(components.as_path())
}

/// Replaces the existing part of `path` by its real location. This removes short names,
/// device prefixes, substituted drives and links. Returns `path` if no part of it exists.
fn resolve_existing(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        match std::fs::canonicalize(ancestor) {
            Ok(resolved) => {
                let missing = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                return Ok(plain_absolute(&resolved)?.join(missing));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            // Standard processes cannot open the administrator directories, only name them.
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    && !crate::windows_peer::is_elevated()? => {}
            Err(err) => return Err(err),
        }
    }
    Ok(path.to_path_buf())
}

/// Creates missing levels, refusing any existing one that is not administrator-only.
pub(super) fn prepare_levels(levels: &[PathBuf]) -> io::Result<()> {
    // Pin each validated level so its children are created inside it.
    let mut guards = Vec::with_capacity(levels.len());
    for level in levels {
        create_private_directory(level, DirectoryAccess::Administrators)?;
        guards.push(validate_directory(level, DirectoryAccess::Administrators)?);
    }
    Ok(())
}

/// Validates every level and returns the last one with the handle that pins it.
pub(super) fn validate_levels(levels: &[PathBuf]) -> io::Result<(PathBuf, OwnedHandle)> {
    let mut validated = Vec::with_capacity(levels.len());
    for level in levels {
        validated.push(validate_directory(level, DirectoryAccess::Administrators)?);
    }
    validated
        .pop()
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

/// Makes a path absolute and removes the extended-length prefix from drive paths.
fn plain_absolute(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut components = path.components();
    if let Some(Component::Prefix(prefix)) = components.next()
        && let Prefix::VerbatimDisk(drive) = prefix.kind()
    {
        let mut plain = PathBuf::from(format!("{}:", char::from(drive)));
        plain.push(components.as_path());
        return Ok(plain);
    }
    Ok(path)
}

#[cfg(test)]
#[path = "windows_elevated_tests.rs"]
mod tests;
