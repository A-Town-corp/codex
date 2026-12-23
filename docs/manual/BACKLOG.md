# Backlog

## Now

- Verify the server's side of the control socket with a real client of opposite elevation.
  A Windows socket denial before accept does not exercise the application check. The client's
  side is covered by `remote_peer_tests.rs`, which starts a real standard server.
- Before installing the router launcher: repeat the README's five-session benchmark with
  real terminals on a release build, and answer one approval in the installed dock.

## Next

- After a reconnect to the administrator daemon, reopen every running session of the terminal,
  not only the one on its screen. The others stop after 10 seconds today.
- Reject elevated `--listen` socket paths outside the administrator directory, or keep the
  directory pinned through bind. Only an explicitly chosen path is affected; plain `codex`
  always uses the administrator directory.
- Accept a running daemon after the system clock is set back. Its start time then looks later
  than the lookup, so clients refuse it and new terminals run embedded until the clock catches up.
- Include the administrator daemon's logs in feedback reports. They are read from `CODEX_HOME`.
- Make two tests dependable. `restrictive_launcher_uses_embedded_if_daemon_cannot_start`
  sometimes captures the transcript header in the same line as the warning, also without the
  2026-12-23 changes. `socket_validation_rejects_broad_acl_without_repairing_it` cannot
  prepare its directory without administrator privileges.
- Implement and exercise the fork build workflow and custom artifact updater
  described in [UPDATES.md](UPDATES.md).

## Icebox

- Revisit the upstream custom provider if its snapshot gains plan progress.

## Done

- 2026-12-23: Two outside models reviewed the three entries below and the sharing of MCP
  connections. They found no way for sessions on one connection to mix approvals, sandbox
  settings or tool filters. The two remaining path and clock items are listed under Next.
  The socket, client, daemon and transport suites passed again, elevated.

- 2026-12-23: Independently checked the two entries below. The 14 new regression tests and the
  changed directory access test fail when their fixes are reverted and pass with them. The
  socket, transport, daemon and client tests, the thread environment and recovery tests, and
  the real-terminal suites ran with and without administrator privileges. Only the two tests listed under Next and
  `windows_terminal_reports_exit_before_closing_the_console` failed.
- 2026-12-23: Only connections that were sent a request can answer it, also for requests to
  every client, and a closed connection loses that right. A prediction fork uses the
  environment its client sends. An interrupted turn stays interrupted when its terminal does
  not return after a daemon restart, instead of running in the daemon's environment. The
  client's `apply_patch` helper directory is removed from every spelling of `PATH`. A first
  stop request during an idle exit no longer forces it. Each regression test failed first.
- 2026-12-23: Every Windows Unix-socket client checks its server's process before it sends
  anything, peer checks refuse a process that exited or was created after the lookup, and
  elevated processes use administrator-only directories whatever the path looks like. An
  elevated client refused a real standard server without sending a byte; before the change it
  sent the WebSocket handshake. The executable of an elevated daemon stays locked while it is
  identified and started. The two daemon lifecycle suites passed elevated.

- 2026-12-23: An interrupted turn now waits for its terminal after a daemon restart, so its
  commands and hooks run with that terminal's environment. The regression test failed before
  the fix because the daemon's environment was used. Live elevated terminals kept the cost
  footer and answered approvals from separate docks. The managed daemon recovery tests also
  pass when elevated. See the README for the five-terminal benchmark.
- 2026-12-22: Approvals belong to the clients that received them, each terminal brings its
  own environment, and closed administrator terminals leave no work behind.

- 2026-12-22: Plain `codex` attaches elevated terminals to the administrator daemon. In a
  test with real terminals, two simultaneous launches shared one daemon and one MCP
  worker, recovered onto one replacement after a crash, resumed and forked on it, and the
  daemon and worker exited after the last terminal closed. A non-elevated terminal
  attached to the standard daemon. Many TUI snapshots fail in this workspace because they
  expect version 0.0.0 or Unix paths.

- 2026-12-22: Peer checks now reject restricted (sandboxed) tokens. The policy test
  failed before the fix and passes after it; another test uses a real restricted
  copy of the process token. All 13 codex-uds and 163 app-server-transport tests
  passed, with formatting and strict Clippy for both crates.

- 2026-12-22: Added Windows control socket admission checks. All 12 codex-uds
  tests passed, including a separate matching client process and the identity
  policy matrix. All 163 app-server-transport tests passed. Formatting,
  all-target checks and strict Clippy for the two changed crates passed.
  Dependency-inclusive Clippy flags the existing large enum in
  `history/src/lib.rs` (`RolloutItem`).

- 2026-12-22: Built 0.179.0+local-cost.1. All 161 selected TUI tests and
  three launcher tests passed, with formatting, all-target TUI checks and
  Clippy. Nextest again flagged an open handle in the split-window test.
  The packaged CLI rendered the cost footer with fixture and saved settings.

- 2026-12-17: Installed `0.178.0+local-cost.1` from build source `cc14ebcf38`.
  Both custom launchers and the official CLI reported 0.178.0. All 160 selected
  TUI tests and three launcher tests passed, with formatting, all-target TUI
  checks and Clippy. The live terminal rendered the cost footer. At normal
  desktop privilege, denying the synthetic dock request resolved it in Codex.

- 2026-12-12: Installed `0.177.3+local-cost.1` from build source `026ce61f46`.
  Both launch commands and the official CLI report 0.177.3. All 159 selected
  tests passed (one open-handle warning), along with formatting, all-target
  TUI checks, Clippy, and three launcher tests. The installed launcher showed
  GPT-6.3 Astra and its API estimate in the same terminal row. Denying a
  synthetic command through the dock resolved it in the requesting session.

- 2026-12-08: Installed `0.174.0+local-cost.1` and verified the saved footer
  through the normal launcher. Both launch commands report 0.174.0. The
  previous version remains available for rollback.
- 2026-11-17: Added Standard API cost estimates for GPT-6.2 Astra and Sol and
  installed `0.169.0+local-cost.2`. The 117 footer tests, release build, and
  3 launcher tests passed. Both models displayed the footer in isolated PTYs,
  and Sol displayed it through the installed launcher with the saved account.
- 2026-11-16: Installed `0.169.0+local-cost.1` behind the stable custom junction.
  Normal `codex` and `codex-cost` report 0.169.0. Live PTY checks passed for the
  packaged executable in isolated and real-account startup, and for the normal
  installed launcher. Saved config and running sessions were preserved. The
  broader footer selection passed all 117 tests; formatting, all-target TUI
  checks, Clippy, release compilation, and all 3 launcher tests passed.
- 2026-11-16: Fixed the launcher's duplicate `--no-daemon` injection. The installed
  old launcher reproduced CLI exit 2; the forwarding regression went from RED
  to GREEN and covers explicit flags and literal arguments after `--`.
- 2026-11-16: Ported the footer integration to 0.169.0. All 7 focused tests pass,
  covering all 13 supported model rates, cached-input discounts, negative and
  excessive counters, overflow, reasoning-token accounting, unknown models,
  sub-cent formatting, pending usage, and the visible footer snapshot. The
  broader checks and installation subsequently passed as recorded above.
- 2026-11-16: Proved the footer regression in both isolated and real-account
  terminals: official 0.169.0 rejects `local-token-cost`. The initial account
  routing error came from the test driver's stripped environment; explicit
  exec-server environment inheritance corrected the test without changing auth.
- 2026-11-16: Tested and installed the stable custom launcher path. Integration
  tests cover quoted TOML arguments, child exit codes, missing packages, invalid
  user-profile paths, and explicit/literal `--no-daemon` arguments. Restored the
  official install path to its stock package, separately from the custom CLI.
- 2026-11-16: Backed up `local-cost-0.159.3` (`95b022ec`) and
  `local-cost-statusline` (`a2b12595`) to the fork and verified both SHAs through a
  fresh remote query. Created an isolated 0.169.0 worktree and verified the
  matching official Windows helper archive's SHA-256.
