//! Checks the server's privileges with a real process whose elevation differs from ours.

use super::*;
use codex_uds::UnixListener;
use pretty_assertions::assert_eq;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use tokio::io::AsyncReadExt;
use windows_sys::Win32::Security::CreateRestrictedToken;
use windows_sys::Win32::Security::LUA_TOKEN;
use windows_sys::Win32::Security::TOKEN_ASSIGN_PRIMARY;
use windows_sys::Win32::Security::TOKEN_DUPLICATE;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT;
use windows_sys::Win32::System::Threading::CreateProcessAsUserW;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::STARTUPINFOW;
use windows_sys::Win32::System::Threading::TerminateProcess;

const TEST: &str = "remote::peer_tests::explicit_unix_socket_sends_nothing_to_a_standard_server";
const SERVER_HOME: &str = "CODEX_TEST_STANDARD_SERVER_HOME";
const DEADLINE: Duration = Duration::from_secs(20);

fn connect_args(home: &Path) -> IoResult<RemoteAppServerConnectArgs> {
    Ok(RemoteAppServerConnectArgs {
        required_human_approval: false,
        endpoint: RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::from_absolute_path(home.join("socket"))?,
        },
        client_name: "peer-test".to_string(),
        client_version: "0.0.0-test".to_string(),
        experimental_api: false,
        mcp_server_openai_form_elicitation: false,
        opt_out_notification_methods: Vec::new(),
        channel_capacity: 8,
    })
}

/// Accepts one client and records how many bytes it sent before it gave up.
async fn serve(home: &Path) -> IoResult<()> {
    assert!(!codex_uds::is_elevated()?);
    let mut listener = UnixListener::bind(home.join("socket")).await?;
    std::fs::write(home.join("ready"), [])?;
    let mut stream = listener.accept().await?;
    let mut buffer = [0; 1024];
    // A closed connection can end in an error instead of an empty read.
    let received = stream.read(&mut buffer).await.unwrap_or(0);
    std::fs::write(home.join("received.tmp"), received.to_string())?;
    std::fs::rename(home.join("received.tmp"), home.join("received"))
}

struct Server(OwnedHandle);

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: we own this process handle. Terminating an exited process only fails.
        unsafe {
            TerminateProcess(self.0.as_raw_handle(), /*uexitcode*/ 1)
        };
    }
}

/// Runs this test in a child process without our administrator privileges.
fn spawn_standard_server(home: &Path) -> IoResult<Server> {
    let wide = |value: &OsStr| value.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let executable = std::env::current_exe()?;
    let mut command_line = wide(&OsString::from(format!(
        "\"{}\" --exact {TEST} --nocapture",
        executable.display()
    )));
    let mut environment = Vec::new();
    for (name, value) in
        std::env::vars_os().chain([(OsString::from(SERVER_HOME), home.as_os_str().to_owned())])
    {
        environment.extend(name.encode_wide());
        environment.push(u16::from(b'='));
        environment.extend(wide(&value));
    }
    environment.push(0);
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: every pointer is null where allowed or refers to a live, terminated local, and
    // each returned handle is owned exactly once.
    unsafe {
        let access = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY;
        let mut token = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), access, &mut token) == 0 {
            return Err(IoError::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut standard = ptr::null_mut();
        if CreateRestrictedToken(
            token.as_raw_handle(),
            LUA_TOKEN,
            /*disablesidcount*/ 0,
            ptr::null(),
            /*deleteprivilegecount*/ 0,
            ptr::null(),
            /*restrictedsidcount*/ 0,
            ptr::null(),
            &mut standard,
        ) == 0
        {
            return Err(IoError::last_os_error());
        }
        let standard = OwnedHandle::from_raw_handle(standard);
        if CreateProcessAsUserW(
            standard.as_raw_handle(),
            ptr::null(),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            /*binherithandles*/ 0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            ptr::null(),
            &startup,
            &mut process,
        ) == 0
        {
            return Err(IoError::last_os_error());
        }
        drop(OwnedHandle::from_raw_handle(process.hThread));
        Ok(Server(OwnedHandle::from_raw_handle(process.hProcess)))
    }
}

async fn wait_for(path: &Path) {
    timeout(DEADLINE, async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("server did not write {}", path.display()));
}

#[tokio::test]
async fn explicit_unix_socket_sends_nothing_to_a_standard_server() -> IoResult<()> {
    if let Some(home) = std::env::var_os(SERVER_HOME) {
        return serve(&PathBuf::from(home)).await;
    }
    if !codex_uds::is_elevated()? {
        eprintln!("requires an elevated Windows runner");
        return Ok(());
    }
    let home = tempfile::TempDir::new()?;
    let _server = spawn_standard_server(home.path())?;
    wait_for(&home.path().join("ready")).await;

    let refused = timeout(
        Duration::from_secs(5),
        RemoteAppServerClient::connect(connect_args(home.path())?),
    )
    .await
    .map(|connected| connected.map(|_| ()).map_err(|err| err.kind()));
    wait_for(&home.path().join("received")).await;
    let received = std::fs::read_to_string(home.path().join("received"))?;
    assert_eq!(
        (received.as_str(), refused.ok()),
        ("0", Some(Err(ErrorKind::PermissionDenied)))
    );
    Ok(())
}
