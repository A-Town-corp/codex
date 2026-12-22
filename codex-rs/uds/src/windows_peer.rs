//! Authenticate implicitly discovered Windows socket peers before sending data.
//! The socket's kernel-reported PID, rather than a PID file, identifies the token.

use std::io;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::os::windows::io::RawSocket;
use std::ptr;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::SIO_AF_UNIX_GETPEERPID;
use windows_sys::Win32::Networking::WinSock::SOCKET_ERROR;
use windows_sys::Win32::Networking::WinSock::WSAGetLastError;
use windows_sys::Win32::Networking::WinSock::WSAIoctl;
use windows_sys::Win32::Security::EqualSid;
use windows_sys::Win32::Security::GetTokenInformation;
use windows_sys::Win32::Security::TOKEN_ELEVATION;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::Security::TOKEN_STATISTICS;
use windows_sys::Win32::Security::TOKEN_USER;
use windows_sys::Win32::Security::TokenElevation;
use windows_sys::Win32::Security::TokenSessionId;
use windows_sys::Win32::Security::TokenStatistics;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Session {
    logon: (i32, u32),
    desktop_session: u32,
    elevated: bool,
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
        Ok(Self {
            logon: (
                stats.AuthenticationId.HighPart,
                stats.AuthenticationId.LowPart,
            ),
            desktop_session: session,
            elevated: elevation.TokenIsElevated != 0,
        })
    }

    fn validate(self, peer: Self, same_user: bool, policy: PeerPolicy) -> io::Result<()> {
        if !same_user || self != peer || (self.elevated && matches!(policy, PeerPolicy::Standard)) {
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

pub(super) fn validate_peer(socket: RawSocket, policy: PeerPolicy) -> io::Result<()> {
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
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION,
            /*binherithandle*/ 0,
            pid,
        )
    };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut current_token = ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut current_token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _current_token = unsafe { OwnedHandle::from_raw_handle(current_token) };
    let current_user = crate::windows_security::token_user(current_token)?;
    let peer_user = crate::windows_security::token_user(token)?;
    let same_user = unsafe {
        EqualSid(
            (*(current_user.as_ptr().cast::<TOKEN_USER>())).User.Sid,
            (*(peer_user.as_ptr().cast::<TOKEN_USER>())).User.Sid,
        ) != 0
    };
    Session::read(current_token)?.validate(Session::read(token)?, same_user, policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_peer_policy_isolates_both_directions() {
        for elevated in [false, true] {
            let here = Session {
                logon: (0, 7),
                desktop_session: 1,
                elevated,
            };
            for policy in [PeerPolicy::Standard, PeerPolicy::SameSession] {
                assert_eq!(
                    here.validate(here, true, policy).is_ok(),
                    !elevated || matches!(policy, PeerPolicy::SameSession)
                );
                assert!(here.validate(here, false, policy).is_err());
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
