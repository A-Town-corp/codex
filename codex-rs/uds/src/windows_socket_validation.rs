//! Read-only validation of Windows daemon rendezvous directories. Pin the
//! validated directory while connecting; never repair an untrusted listener's ACL.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;

use crate::windows_security::DirectoryAccess;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::ACCESS_ALLOWED_ACE;
use windows_sys::Win32::Security::ACE_HEADER;
use windows_sys::Win32::Security::Authorization::GetSecurityInfo;
use windows_sys::Win32::Security::Authorization::SE_FILE_OBJECT;
use windows_sys::Win32::Security::CONTAINER_INHERIT_ACE;
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::EqualSid;
use windows_sys::Win32::Security::GetAce;
use windows_sys::Win32::Security::GetSecurityDescriptorControl;
use windows_sys::Win32::Security::IsWellKnownSid;
use windows_sys::Win32::Security::OBJECT_INHERIT_ACE;
use windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION;
use windows_sys::Win32::Security::PSID;
use windows_sys::Win32::Security::SE_DACL_PROTECTED;
use windows_sys::Win32::Security::TOKEN_USER;
use windows_sys::Win32::Security::WinBuiltinAdministratorsSid;
use windows_sys::Win32::Security::WinLocalSystemSid;
use windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
use windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING;
use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

/// Validates an existing daemon socket directory without creating or changing it.
/// Connect using the returned path and retain the handle through connection setup
/// to prevent replacement of the validated directory. Ancestor junctions are
/// resolved before validation; the socket directory itself must not be a reparse point.
pub fn validate_private_socket_path(socket_path: &Path) -> io::Result<(PathBuf, OwnedHandle)> {
    let absolute = std::path::absolute(socket_path)?;
    let directory = absolute.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let socket_name = absolute.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let (directory, guard) = validate_private_directory(directory)?;
    Ok((directory.join(socket_name), guard))
}

fn validate_private_directory(directory: &Path) -> io::Result<(PathBuf, OwnedHandle)> {
    match crate::windows_elevated::elevated_levels(directory)? {
        Some(levels) => crate::windows_elevated::validate_levels(&levels),
        None => validate_directory(directory, DirectoryAccess::CurrentUser),
    }
}

pub(super) fn validate_directory(
    directory: &Path,
    access: DirectoryAccess,
) -> io::Result<(PathBuf, OwnedHandle)> {
    let parent = directory.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let directory_name = directory.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = std::fs::canonicalize(parent)?;
    let directory = parent.join(directory_name);
    let path_wide: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
    // Metadata-only access does not enforce sharing restrictions on Windows.
    // Directory listing access makes omission of FILE_SHARE_DELETE pin the path.
    let handle = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let guard = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted socket directory",
        ));
    }
    // The open handle keeps every ancestor from being renamed or turned into a link. Make sure
    // that none became a link between resolving the parent and opening the directory.
    if std::fs::canonicalize(&parent)? != parent {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "socket directory moved during validation",
        ));
    }
    let user = crate::windows_security::current_user()?;
    let user_sid = unsafe { (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid };
    let mut owner = ptr::null_mut();
    let mut dacl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: callers pass SIDs from the live descriptor, and user_sid is owned by `user`.
    let is_user = |sid: PSID| unsafe { EqualSid(sid, user_sid) != 0 };
    // SAFETY: as above.
    let is_administrators =
        |sid: PSID| unsafe { IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 };
    // SAFETY: as above.
    let is_system = |sid: PSID| unsafe { IsWellKnownSid(sid, WinLocalSystemSid) != 0 };
    // The trustees in the order creation writes them. The first is also the owner.
    let trustees: &[&dyn Fn(PSID) -> bool] = match access {
        DirectoryAccess::CurrentUser => &[&is_user],
        DirectoryAccess::Administrators => &[&is_administrators, &is_system],
    };
    // Accept exactly the protected, inheritable ACL set at daemon bind.
    // SAFETY: the owner and DACL point into the descriptor, which is freed only below. GetAce
    // checks each index, and the ACE type is checked before its fields are read.
    let trusted = unsafe {
        let mut control = 0;
        let mut revision = 0;
        !owner.is_null()
            && trustees[0](owner)
            && GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0
            && control & SE_DACL_PROTECTED != 0
            && !dacl.is_null()
            && usize::from((*dacl).AceCount) == trustees.len()
            && trustees.iter().zip(0..).all(|(is_trustee, index)| {
                let mut ace = ptr::null_mut();
                GetAce(dacl, index, &mut ace) != 0
                    && (*ace.cast::<ACE_HEADER>()).AceType == ACCESS_ALLOWED_ACE_TYPE as u8
                    && (*ace.cast::<ACE_HEADER>()).AceFlags
                        == (CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE) as u8
                    && (*ace.cast::<ACCESS_ALLOWED_ACE>()).Mask == FILE_ALL_ACCESS
                    && is_trustee(
                        ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast(),
                    )
            })
    };
    unsafe { LocalFree(descriptor as _) };
    if !trusted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            match access {
                DirectoryAccess::CurrentUser => {
                    "socket directory is not private to the current user"
                }
                DirectoryAccess::Administrators => {
                    "socket directory is not private to administrators"
                }
            },
        ));
    }
    Ok((directory, guard))
}
