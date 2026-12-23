# Local Codex cost status line

This branch ports the native `local-token-cost` footer item to upstream
`rust-v0.179.0`. It preserves the built-in item picker, task progress,
and theme. The 0.174.0 external provider snapshot exposes usage
but omits plan progress. The native footer can display both values.

The `atown` remote is `A-Town-corp/codex`. The `origin` remote is OpenAI.
The Windows launcher follows `.local/codex-cost-current/bin/codex.exe`.
The package version for this branch is `0.179.0+local-cost.1`. When the terminal narrows, the
native footer can use up to eight rows, including active hints, subject to the
composer's height budget. Widening the terminal returns fields to a single row
as soon as they fit. In fullscreen and scrollback, resizing a populated footer
from 165 to 38 to 25 columns and back retained every field. The last cost field
was also visible in a 39-column Herdr split. On 0.177.3, the focused test run passed all 159 cases. Nextest flagged an
open handle in `split_status_lines_reflow_across_focus_switches`.

The estimate values cumulative thread tokens at the selected model's Standard
short-context API rate. Cached input is discounted, reasoning tokens are already
included in output, and switching models revalues the total. This is an
API-equivalent estimate, not a subscription bill. Tools, cache writes, Fast mode,
long-context premiums, and regional premiums are excluded. Unknown models show
`API est unavailable`.

Use the pinned Rust toolchain in `codex-rs/rust-toolchain.toml` and dependencies
in `codex-rs/Cargo.lock`. From the repository root:

```powershell
just test -p codex-tui --lib -E 'test(local_token_cost)'
just test -p codex-tui --lib -E 'test(local_token_cost) | test(status_line) | test(status_surface_preview) | test(status_surface::tests)'
```

See [UPDATES.md](UPDATES.md) for update architecture and
[BACKLOG.md](BACKLOG.md) for current verification status.

The first 0.169.0 source run passed all 7 focused tests. The official release's
live terminal check fails with `CLI rejected local-token-cost as an invalid
footer item`, proving the missing feature independently of the source tests.
The broader footer selection passed all 117 selected tests; 5,932 tests were
outside that selection.
`cargo fmt --all --check`, `cargo check --locked -p codex-tui --all-targets`,
and `cargo clippy --locked -p codex-tui --all-targets -- -D warnings` passed.
The release build and all 3 native launcher integration tests passed. Live PTY
checks rendered `API est ~$0.00` in the packaged executable with both an isolated
profile and the saved account, then through the installed normal launcher.
These checks sent no model prompt and left saved config unchanged. Nonzero cost
and model changes are covered by source tests.

Model rates were checked against the
[official Standard pricing table](https://developers.openai.com/api/docs/pricing)
on 2026-11-16. Existing rates remain valid; GPT-6.1 Terra adds input $1.00,
cached input $0.05, and output $5.00 per million tokens.
Using the same Standard short-context table on 2026-11-17, the GPT-6.2
Astra rates are $8.00 input, $0.40 cached input, and $40.00 output per million
tokens. GPT-6.2 Sol uses $2.00, $0.10, and $10.00 respectively.

On 2026-12-12, [GPT-6.3 Astra](https://developers.openai.com/api/docs/models/gpt-6.3-astra) lists Standard short-context rates of $8 input, $0.40 cached input, and $40 output per million tokens.

## Windows control socket isolation

The Windows listener checks the kernel-reported peer before the WebSocket
handshake. User SID, authentication ID, Windows session ID and elevation must
match, and a peer running under a restricted token is always rejected. That covers
sandboxed commands, which keep the parent's user, logon and desktop session. A
missing token or failed identity query closes that connection, and so does a peer process
that exited or was created after the PID lookup. Every client applies the same check to
the server before it sends anything, also for `--remote unix://PATH` and `app-server
proxy --sock PATH`. Behind an SSH-forwarded socket the peer is the local SSH client, so start
it with the same privileges as Codex. `ws://` and `wss://` endpoints have no such check.

## Standard and administrator daemons on Windows

`DaemonInstance` in `codex-app-server-transport` is `Standard` or `Elevated`. It comes
only from the process token, and selects the state root of the socket, locks, PID
records, logs, settings and recovery file. There is no fallback from one to the other.

| | Standard | Elevated |
| --- | --- | --- |
| State root | `CODEX_HOME` | `CodexElevated\<hash of user SID and CODEX_HOME>` in the ProgramData known folder |
| Directory access | current user | Administrators (owner) and SYSTEM |
| Executable | installed daemon package | the running `codex.exe`, in place |
| Updater, bootstrap, remote control | yes | refused |
| Lifetime | resident | exits 30 seconds after its last client leaves and no turn runs |

An existing elevated directory with another owner, DACL or a reparse point is refused,
never repaired. The rule follows the process, not the spelling of the path: an elevated
`app-server --listen unix://PATH` creates the socket's directory for administrators only, and
refuses an existing directory that is not, or a path that is not on a local drive. `start` and `version` refuse an elevated server that the daemon commands
do not manage or whose executable contents differ; use `restart` to replace the latter.
Default `--remote unix://`, `app-server proxy`, archive and queue commands never select
the elevated daemon. Its directory is not removed on stop.

Plain `codex` attaches to the daemon that matches its own token and starts it if needed.
The first of several simultaneous launches starts the administrator daemon. The others
wait for it, at most 75 seconds for the lock and 30 for readiness. If that daemon cannot
be used, for example because another build is running, the terminal runs embedded and
shows a warning. It never tries the standard daemon. `/status` shows `Administrator
background server` or `Local background server`.

Open terminals replace an administrator daemon that crashed. After an explicit `daemon
stop` they stay disconnected until something starts it again.

### Terminals that share a daemon

- Only a client that was sent an approval, input or sign-in refresh request, and is still
  connected, can answer it. An answer from another client is ignored and the request stays
  pending. Connection numbers are never reused.
- On Windows the terminal sends its environment as `clientEnvironment` with thread start,
  resume and fork. Commands and hooks of that thread use it, after
  `shell_environment_policy`. Values are never logged. The daemon drops variables that
  describe the terminal that started it. Values that MCP servers take from the environment
  (`env_vars`) and the `command/exec` and `process/spawn` requests still use the daemon's.
- A thread keeps the environment of the client that loaded it. A second client that joins a
  loaded thread does not change it; the daemon logs a warning. Leaving `clientEnvironment` out
  of a resume or of a prediction fork means "keep what the loaded thread has". The daemon replaces only the
  client's `apply_patch` helper directory in `PATH` with its own, which outlives the client.
- A restart of the daemon does not save environments, because they can hold secrets. An
  interrupted turn waits up to 10 seconds for its terminal to reconnect and bring the
  environment back. Without a terminal it stays interrupted, and the session can be resumed
  later. A goal that continues by itself between turns does not wait.
- The administrator daemon stops a thread 10 seconds after the last terminal that opened it
  closed or lost its connection, also during a turn or while an approval waits. A terminal
  that reconnects reopens only the session on its screen, so its other running sessions stop
  too. The session can be resumed. Agents
  belong to the terminals that opened their root session. The exit menu therefore offers no
  "Run in background". The standard daemon keeps such work running, as upstream does.
- `private_connection = true` under `[mcp_servers.<name>]` gives every thread its own
  connection to that server. Without it, eligible servers are shared.

`scripts/build-local-cost.ps1` builds two launchers from one source: `codex-launcher.exe`
leaves the daemon choice to Codex, and `codex-no-daemon-launcher.exe` always adds
`--no-daemon`. To roll back, install the second one, or pass `--no-daemon` for one session.

Five concurrent elevated terminals in one project, debug build, one small MCP test server,
private memory on 2026-12-23:

| | codex processes | MCP workers |
| --- | --- | --- |
| `--no-daemon` | 5, 425 MiB | 5, 11 MiB |
| shared daemon | 6, 310 MiB | 1, 2 MiB |

Real MCP servers are larger, so sharing them saves more, but only servers that support
protocol 2026-07-28 are shared, and only between sessions with the same working directory
unless the server sets `cwd`.

Five sessions in five different projects, debug build, four real MCP servers (desktop
control, code index, sequential thinking, Git), one run each on 2026-12-23. These are
app-server processes without a TUI, a model turn or a tool call. "One process" is a single
app-server with five threads, so it measures sharing, not the daemon's own startup:

| | default MCP settings | trimmed MCP settings |
| --- | --- | --- |
| five processes | 6,280 MiB | 1,898 MiB |
| one process | 6,123 MiB | not measured |
| one process, `cwd` set on the desktop server | 3,576 MiB | 1,122 MiB |

So sharing needs `cwd` on servers that do not depend on the project directory. Do not set it
on servers that do. Use `private_connection = true` for servers that keep per-session state.

Build with `cargo build --locked -p codex-cli --bin codex`, then from an elevated
terminal use `codex app-server daemon start`, `version` and `stop`. `cargo test` runs
children in a job that blocks detached daemons, so run the built
`app_server_daemon_windows` test executable directly from `codex-rs/cli` with
`CARGO_BIN_EXE_codex` set. Run it elevated and non-elevated: each covers one instance.
Add `--ignored --nocapture` for the memory benchmark.
Its elevated terminal tests also need `cargo build --locked -p codex-rmcp-client --bin
test_stdio_server` and `CARGO_BIN_EXE_test_stdio_server`. Run the `daemon_startup` and
`worktree` test executables the same way when elevated.
Other suites need `RUST_MIN_STACK=8388608`, as in the `justfile`.

## Control socket tests

From `codex-rs`, run `cargo test --locked -p codex-uds -p codex-app-server-transport`.
The ACL tests invoke Windows PowerShell. If it cannot load `Get-Acl` under pwsh,
use a dedicated test shell and set
`$env:PSModulePath = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\Modules"`
for that process.

The policy matrix tests mismatched identities in both directions. The child
process test checks a live matching connection. A mixed-token test requires
two Windows tokens and proof the server received the connection before denial.

## Manual approvals in the Windows dock

The Windows TUI forwards pending human approval requests to the installed Remaining
Quota dock when its user-level installer has enabled the bridge. The dock uses the
same single-use reply as the terminal. Command cards offer one-time choices from
the request. File changes and scoped prompts can be completed in the terminal.
The local client returns immediately to normal terminal handling when the dock is
unavailable. The previous package is reachable via
`~/.local/codex-cost-current.pre-dock-approvals`.

The focused test filter is
`test(remaining_quota_dock) | test(retained_reply)`. All three tests passed.
A localhost model fixture opened a real Windows TUI approval for an echo command.
Choosing **Deny and stop turn** in the dock resolved it in the requesting session.

`elevated_terminals_keep_their_cost_footer_and_dock_approvals` in
`app_server_daemon_windows` covers the shared daemon with real terminals: the footer shows
a nonzero estimate, and one terminal's dock accepts while another's declines. Only the dock
script is a stand-in. Every terminal in that test executable has its own `LOCALAPPDATA`, so
approvals never reach the operator's dock.
