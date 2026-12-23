//! Authenticate implicitly discovered Windows socket peers before sending data.
//! The socket's kernel-reported PID, rather than a PID file, identifies the token.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::os::windows::io::RawSocket;
use std::ptr;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::SetLastError;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::Networking::WinSock::SIO_AF_UNIX_GETPEERPID;
use windows_sys::Win32::Networking::WinSock::SOCKET_ERROR;
use windows_sys::Win32::Networking::WinSock::WSAGetLastError;
use windows_sys::Win32::Networking::WinSock::WSAIoctl;
use windows_sys::Win32::Security::EqualSid;
use windows_sys::Win32::Security::GetTokenInformation;
use windows_sys::Win32::Security::IsTokenRestricted;
use windows_sys::Win32::Security::TOKEN_ELEVATION;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::Security::TOKEN_STATISTICS;
use windows_sys::Win32::Security::TOKEN_USER;
use windows_sys::Win32::Security::TokenElevation;
use windows_sys::Win32::Security::TokenSessionId;
use windows_sys::Win32::Security::TokenStatistics;
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::GetProcessTimes;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Session {
    logon: (i32, u32),
    desktop_session: u32,
    elevated: bool,
    restricted: bool,
}

impl Session {
    fn read(token: HANDLE) -> io::Result<Self> {
        let mut stats = TOKEN_STATISTICS::default();
        let mut session = 0u32;
        let mut elevation = TOKEN_ELEVATION::default();
        // Keep each fixed-size Windows information class paired with its native type.
        for (class, buffer, length) in [
            (
                TokenStatistics,
                ptr::addr_of_mut!(stats).cast(),
                size_of::<TOKEN_STATISTICS>(),
            ),
            (
                TokenSessionId,
                ptr::addr_of_mut!(session).cast(),
                size_of::<u32>(),
            ),
            (
                TokenElevation,
                ptr::addr_of_mut!(elevation).cast(),
                size_of::<TOKEN_ELEVATION>(),
            ),
        ] {
            let mut returned = 0;
            // SAFETY: token is held open by the caller. Each destination is a live,
            // aligned local of the exact type and size required by its class.
            if unsafe { GetTokenInformation(token, class, buffer, length as u32, &mut returned) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            if returned as usize != length {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incomplete Windows token information",
                ));
            }
        }
        // Zero means either "not restricted" or failure, so clear the error first.
        // SAFETY: token is held open by the caller.
        let restricted = unsafe {
            SetLastError(0);
            IsTokenRestricted(token) != 0
        };
        if !restricted {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(0) {
                return Err(err);
            }
        }
        Ok(Self {
            logon: (
                stats.AuthenticationId.HighPart,
                stats.AuthenticationId.LowPart,
            ),
            desktop_session: session,
            elevated: elevation.TokenIsElevated != 0,
            restricted,
        })
    }

    fn validate(self, peer: Self, same_user: bool, policy: PeerPolicy) -> io::Result<()> {
        // A sandboxed command keeps our user, logon and desktop session, and from a standard
        // parent also our elevation. It must never drive the daemon that launched it.
        if !same_user
            || self != peer
            || peer.restricted
            || (self.elevated && matches!(policy, PeerPolicy::Standard))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Windows daemon peer outside permitted logon or elevation context",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum PeerPolicy {
    Standard,
    SameSession,
}

/// Reports whether this process has administrator privileges, rather than merely
/// belonging to an administrator account.
pub fn is_elevated() -> io::Result<bool> {
    let token = current_process_token()?;
    Ok(Session::read(token.as_raw_handle())?.elevated)
}

fn current_process_token() -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: the pseudo handle is always valid, and a successful call gives us ownership
    // of the token handle written to the live local.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// The current time in the format and clock of process creation times.
fn now() -> u64 {
    let mut time = FILETIME::default();
    // SAFETY: the destination is a live local.
    unsafe { GetSystemTimePreciseAsFileTime(&mut time) };
    file_time(time)
}

fn file_time(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// Opens the process that had `pid` at `looked_up`. Windows reuses PIDs, so this refuses a
/// process created after the lookup.
fn open_peer(pid: u32, looked_up: u64) -> io::Result<OwnedHandle> {
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            /*binherithandle*/ 0,
            pid,
        )
    };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut created = FILETIME::default();
    let mut unused = [FILETIME::default(); 3];
    let [exited, kernel, user] = &mut unused;
    // SAFETY: the process handle is open, and every destination is a live local.
    if unsafe { GetProcessTimes(process.as_raw_handle(), &mut created, exited, kernel, user) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if file_time(created) > looked_up {
        return Err(peer_changed());
    }
    ensure_running(&process)?;
    Ok(process)
}

fn ensure_running(process: &OwnedHandle) -> io::Result<()> {
    // SAFETY: the process handle is open and has synchronize access.
    match unsafe {
        WaitForSingleObject(process.as_raw_handle(), /*dwmilliseconds*/ 0)
    } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err(peer_changed()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn peer_changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Windows socket peer process exited or changed",
    )
}

fn peer_pid(socket: RawSocket) -> io::Result<u32> {
    let mut pid = 0u32;
    let mut returned = 0;
    if unsafe {
        WSAIoctl(
            socket as _,
            SIO_AF_UNIX_GETPEERPID,
            ptr::null(),
            /*cbinbuffer*/ 0,
            ptr::addr_of_mut!(pid).cast(),
            std::mem::size_of_val(&pid) as u32,
            &mut returned,
            ptr::null_mut(),
            /*lpcompletionroutine*/ None,
        )
    } == SOCKET_ERROR
    {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    // Older Windows versions can return a valid PID with zero bytes reported.
    if pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "socket peer PID unavailable",
        ));
    }
    Ok(pid)
}

/// The kernel reports only a PID, not a handle. The checks around the token query tie it to
/// one process that existed at the lookup and is still the socket's peer afterwards. They
/// cannot tell what happened before the lookup, so callers run this directly after
/// connecting or accepting, and private directories still decide who can reach a socket.
pub(super) fn validate_peer(socket: RawSocket, policy: PeerPolicy) -> io::Result<()> {
    let looked_up = now();
    let pid = peer_pid(socket)?;
    let process = open_peer(pid, looked_up)?;
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _token = unsafe { OwnedHandle::from_raw_handle(token) };
    let current_token = current_process_token()?;
    let current_token = current_token.as_raw_handle();
    let current_user = crate::windows_security::token_user(current_token)?;
    let peer_user = crate::windows_security::token_user(token)?;
    let same_user = unsafe {
        EqualSid(
            (*(current_user.as_ptr().cast::<TOKEN_USER>())).User.Sid,
            (*(peer_user.as_ptr().cast::<TOKEN_USER>())).User.Sid,
        ) != 0
    };
    Session::read(current_token)?.validate(Session::read(token)?, same_user, policy)?;
    ensure_running(&process)?;
    if peer_pid(socket)? != pid {
        return Err(peer_changed());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::CreateRestrictedToken;
    use windows_sys::Win32::Security::SID_AND_ATTRIBUTES;
    use windows_sys::Win32::Security::TOKEN_DUPLICATE;

    #[test]
    fn peer_process_must_predate_the_lookup_and_still_run() -> io::Result<()> {
        open_peer(std::process::id(), now())?;

        let before = now();
        let mut child = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep 60",
            ])
            .spawn()?;
        let created_later = open_peer(child.id(), before);
        let created_before = open_peer(child.id(), now());
        child.kill()?;
        child.wait()?;
        // The child handle keeps the process object, so its PID cannot be reused yet.
        let exited = open_peer(child.id(), now());

        created_before?;
        for refused in [created_later, exited] {
            assert_eq!(
                refused.expect_err("not the peer").kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        Ok(())
    }

    /// The unelevated sandbox runs commands under a restricted copy of our own token,
    /// which keeps the user, logon and desktop session.
    #[test]
    fn restricted_copy_of_own_token_is_rejected() -> io::Result<()> {
        let mut token = ptr::null_mut();
        let access = TOKEN_QUERY | TOKEN_DUPLICATE;
        if unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = unsafe { OwnedHandle::from_raw_handle(token) };
        let user = crate::windows_security::token_user(token)?;
        let restricting = SID_AND_ATTRIBUTES {
            Sid: unsafe { (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid },
            Attributes: 0,
        };
        // The sandbox adds DISABLE_MAX_PRIVILEGE, LUA_TOKEN and WRITE_RESTRICTED.
        for flags in [0, 0x1 | 0x4 | 0x8] {
            let mut sandboxed = ptr::null_mut();
            if unsafe {
                CreateRestrictedToken(
                    token,
                    flags,
                    /*disablesidcount*/ 0,
                    ptr::null(),
                    /*deleteprivilegecount*/ 0,
                    ptr::null(),
                    /*restrictedsidcount*/ 1,
                    &restricting,
                    &mut sandboxed,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let _sandboxed = unsafe { OwnedHandle::from_raw_handle(sandboxed) };

            let here = Session::read(token)?;
            let peer = Session::read(sandboxed)?;
            assert!(!here.restricted);
            assert!(peer.restricted);
            // Isolate the restriction check from any elevation difference.
            let peer = Session {
                elevated: here.elevated,
                ..peer
            };
            assert!(
                here == Session {
                    restricted: false,
                    ..peer
                }
            );
            assert!(here.validate(peer, true, PeerPolicy::SameSession).is_err());
        }
        Ok(())
    }

    #[test]
    fn local_peer_policy_isolates_both_directions() {
        for elevated in [false, true] {
            let here = Session {
                logon: (0, 7),
                desktop_session: 1,
                elevated,
                restricted: false,
            };
            for policy in [PeerPolicy::Standard, PeerPolicy::SameSession] {
                assert_eq!(
                    here.validate(here, true, policy).is_ok(),
                    !elevated || matches!(policy, PeerPolicy::SameSession)
                );
                assert!(here.validate(here, false, policy).is_err());
                let sandboxed = Session {
                    restricted: true,
                    ..here
                };
                assert!(here.validate(sandboxed, true, policy).is_err());
                assert!(sandboxed.validate(sandboxed, true, policy).is_err());
                for other in [
                    Session {
                        elevated: !elevated,
                        ..here
                    },
                    Session {
                        logon: (1, 7),
                        ..here
                    },
                    Session {
                        desktop_session: 2,
                        ..here
                    },
                ] {
                    assert!(here.validate(other, true, policy).is_err());
                }
            }
        }
    }
}
