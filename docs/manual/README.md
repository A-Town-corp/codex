# Local Codex cost status line

This branch ports the native `local-token-cost` footer item to upstream
`rust-v0.174.0`. It preserves the built-in item picker, task progress,
layout, and theme. The 0.174.0 external provider snapshot exposes usage
but omits plan progress. Keeping the native item preserves both on one line.

The `atown` remote is `A-Town-corp/codex`. The `origin` remote is OpenAI.
The Windows launcher follows `.local/codex-cost-current/bin/codex.exe`.
The installed version is `0.174.0+local-cost.1`. Its 127 selected footer tests
passed, with one test flagged by Nextest for leaving a handle open. The
formatting, all-targets TUI check, Clippy, release build and three launcher
tests passed. A live terminal rendered the estimate through the packaged CLI
and through the normal Windows launcher with the saved status line.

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
just test -p codex-tui --lib -E 'test(local_token_cost) | test(status_line) | test(status_surface_preview)'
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
