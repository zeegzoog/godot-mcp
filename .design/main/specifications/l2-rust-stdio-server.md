# Rust Stdio Server

**Version:** 1.8.0
**Status:** Stable
**Layer:** implementation
**Implements:** l1-mcp-server.md

## Overview

The Tokio-based realization of the MCP server core: process entry point, logging setup, configuration loading, the stdio session loop with concurrent tool tasks and cancellation, JSON-RPC/MCP frame types, and the crate's error taxonomy.

## Related Specifications

- [l1-mcp-server.md](l1-mcp-server.md) - Parent concept.
- [l2-tool-handlers.md](l2-tool-handlers.md) - The tool manager the session dispatches to.
- [l2-bridge-client-rust.md](l2-bridge-client-rust.md) - Constructed at start-up from the configured port.
- [l2-agent-feedback-rust.md](l2-agent-feedback-rust.md) - Feedback settings, client info capture and guidance in `initialize`, unknown tool requests recorded by the session loop.

## 1. Motivation

Records how the concept's guarantees map onto this crate so a change to the session loop, configuration or error types can be checked against them without re-deriving the design.

## 2. Constraints & Assumptions

- Rust edition 2024, minimum toolchain 1.89; async runtime Tokio (multi-threaded).
- Command-line parsing with `clap` (flags with `env` fallbacks); `.env` loading with `dotenvy` (`select_dotenv_entries`, `load_dotenv_file`); diagnostics with `tracing` written to standard error, filter `godot_mcp=info,warn` unless `RUST_LOG` overrides it; colour codes are written only when standard error is a terminal, so a client that stores the log gets plain text.
- Observed conventions: `unwrap()` / `expect()` appear only in tests; mutexes are locked through a helper that recovers from poisoning; no lock is held across an `await` on the editor.

## 4. Invariant Compliance

| L1 Invariant | Implementation |
| --- | --- |
| MCP-1 Pristine protocol channel | `main` installs a `tracing` subscriber writing to stderr before anything else; a single writer task owns stdout and writes one serialized frame plus newline per message, a notification included; child processes are spawned with null stdio by the engine runner (see [l2-tool-handlers.md](l2-tool-handlers.md)). |
| MCP-2 One answer per request | Requests other than `tools/call` are answered inline; each `tools/call` task sends exactly one response on completion; notifications are never answered. |
| MCP-3 No head-of-line blocking | `tools/call` runs in a `JoinSet` task; the reader loop keeps reading and answering while tasks run. |
| MCP-4 Cancellation | In-flight tasks are registered in a map keyed by the JSON text of the request id (registration happens under the lock before the task can finish); `notifications/cancelled` removes the entry and aborts the task, so no response is sent. |
| MCP-5 Error contract | `parse_message` maps input to parse error (-32700), invalid request (-32600), method not found (-32601) and invalid params (-32602); tool failures are `ToolResult::error(message, hints)` with an "Actionable recovery suggestions" list and `isError: true`; a failure with a known code also sets `structuredContent.error` (`code`, `message`, and the game's `data`) through `ToolResult` in `protocol.rs`. |
| MCP-6 Version negotiation | `SUPPORTED_PROTOCOL_VERSIONS` (newest first); the requested version is echoed when present in the list, else the first entry. |
| MCP-7 Forgiving configuration | Path flags use an infallible parser (empty means unset), and so does the port parser : with `--debug-port` and `GODOT_DEBUG_PORT` unset or empty, `Config::resolve_bridge_port` derives the port from the project `find_project` finds from the working directory (`bridge_port.rs`, BR-13), and uses `LEGACY_DEBUG_PORT` (9333) only when it finds none; the origin of the port (option, variable, project path, default) is kept for the bridge's unavailable message; the person's settings file (`user_settings_path`: `%APPDATA%\godot-mcp\.env`, `~/Library/Application Support/godot-mcp/.env`, `$XDG_CONFIG_HOME/godot-mcp/.env` or `~/.config/godot-mcp/.env`) may set every variable the server reads (`DOTENV_KEYS`, which a unit test checks against every `clap` `env` setting) and the working directory's `.env` only `GODOT_DEBUG_PORT`, `GODOT_MCP_FEEDBACK` and `GODOT_MCP_LSP_PORT`, no parent directory is searched, the order is the environment, then the person's file, then the project's file, the first entry of a repeated key wins, and every key a file may not set is named in a warning on standard error with the file to use instead (an empty placeholder is not named); a file that cannot be parsed applies none of its entries and the warning carries the single-quote hint; the removed `--mcp-url` flag is rejected while a stale `GODOT_MCP_URL` variable is ignored. `GODOT_MCP_FEEDBACK` accepts `off`, `draft` and `full` in any case, and an unknown value logs a warning and selects `draft` (FB-10); `GODOT_MCP_GH_PATH` is parsed like the other path settings. |
| MCP-8 No crash paths | All fallible operations return `McpError`; `util::lock` recovers poisoned mutexes; serialization failures of a tool result become an internal-error tool result. |
| MCP-9 Graceful shutdown | On stdin EOF the loop awaits every remaining task, then drops the writer channel and waits for the writer to flush. |

## 5. Detailed Design

### 5.1 Module Map

```plaintext
src/
├── main.rs        entry: logging to stderr, Config::load, McpServer::run_stdio
├── lib.rs         module exports (integration tests link against the library)
├── server.rs      session loop, message classification, task registry, writer, initialize answer (with feedback guidance)
├── protocol.rs    JsonRpcResponse/Error, Tool, ToolResult, ToolContent (text, image)
├── progress.rs    `notifications/progress` for a call that carried `_meta.progressToken`: the newest line of a running script at most four times a second, a heartbeat every 5 s without output, `progress` in seconds since the start so it only grows; a call without a token sends no extra frame
├── config.rs      flags + env + .env, Godot binary auto-detection per OS, feedback mode, gh path and movie folder, the bridge port and its origin
├── version.rs     the reported version: the manifest version plus the commit the build names (see l2-ci-release-pipeline.md, DS-9)
├── bridge_port.rs the port derived from a project path, the same function as the addon's (see l2-bridge-client-rust.md)
├── feedback.rs    scrubber, fingerprint, link builder of the agent feedback channel (see l2-agent-feedback-rust.md)
├── journal.rs     agent feedback journal and report builder (see l2-agent-feedback-rust.md)
├── issues.rs      GitHub client runner for feedback submission (see l2-agent-feedback-rust.md)
├── error.rs       McpError: BridgeUnavailable, Bridge, Process, RunEnded, Protocol, ToolExecution, CodedToolExecution, Validation, Io, Json
└── util.rs        poison-tolerant mutex lock
```

### 5.2 Godot Binary Resolution

1. `GODOT_PATH` / `--godot-path` when set and not empty, always used as given: a path to a missing file is logged as a warning at start and fails the tools that run the engine, naming the path, so another installed engine version is never substituted silently. A bare command name is left to the operating system's `PATH` lookup.
2. When unset or empty — platform scan: Windows — `Godot*.exe` (not `*console*`) up to two levels under Program Files, Program Files (x86) and `%LOCALAPPDATA%\Programs`, lexicographically last wins; macOS — `/Applications/Godot.app` and `Godot_mono.app`; Linux — `/usr/bin/godot`, `/usr/local/bin/godot`, the system Flatpak export.
3. `godot` on `PATH`.

### 5.3 Error Taxonomy

| Variant | Raised when | Typical recovery hint |
| --- | --- | --- |
| `BridgeUnavailable` | Connect/handshake to the editor fails | Launch the editor, enable the plugin, check the port |
| `Bridge` | Connection closed or reply timed out | Editor busy or restarting; retry; check Output panel |
| `ToolExecution` | Editor replied with `status: error` | Depends on message (unauthorized, no active scene, not found) |
| `CodedToolExecution` | Editor replied with `status: error` and a `code` | Chosen by the code |
| `Process` | Engine binary failed, timed out or could not spawn | Check `GODOT_PATH` |
| `Validation` | Script check reported problems | Fix the reported lines |
| `Protocol`, `Io`, `Json` | Framing or I/O failures | — |

## 6. Implementation Notes

- `GODOT_CONSOLE_PATH` is parsed but intentionally unused by the server; it is documented as reserved for log capture (see [l1-runtime-observability.md](l1-runtime-observability.md)).

## 7. Drawbacks & Alternatives

- Migrating to the `rmcp` SDK remains the main alternative (see the parent's section 7).
- An unbounded response channel is used for simplicity; responses are small and produced at the rate of client requests, so back-pressure has not been needed.

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[ENTRY]` | `src/main.rs` | Logging setup and start-up |
| `[LIB]` | `src/lib.rs` | Public module surface for tests |
| `[SESSION]` | `src/server.rs` | Session loop and cancellation |
| `[FRAMES]` | `src/protocol.rs` | Frame and result types |
| `[CONFIG]` | `src/config.rs` | Configuration, binary auto-detection, bridge port resolution |
| `[PORT]` | `src/bridge_port.rs` | Port derived from the project path |
| `[ERRORS]` | `src/error.rs` | Error taxonomy |
| `[UTIL]` | `src/util.rs` | Poison-tolerant lock |
| `[ENVEX]` | `.env.example` | Documented configuration template |
| `[MANIFEST]` | `Cargo.toml` | Dependencies and toolchain floor |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-10-16 | Agent (magic.analyze first-time) | Reverse-engineered from the code at 94e4540. |
| 1.1.0 | 2026-10-16 | Agent (magic.spec) | [ADDED] Two modules and two settings of the feedback channel in the module map and the configuration row; link to its implementation. |
| 1.2.0 | 2026-10-20 | Agent (magic.spec) | [MODIFIED] A configured engine path is used as given even when the file is missing (was: silently replaced by the platform scan). Reason: with one release line per engine version, running a different installed version is a silent wrong result. |
| 1.3.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] Plain diagnostics when standard error is not a terminal; an unknown feedback mode selects `draft`. Source: simulation QA of 2026-10-21 (Q11, Q23). Stable → RFC → Stable after Post-Update Review. |
| 1.4.0 | 2026-11-02 | Agent (magic.spec) | [MODIFIED] MCP-7 and the module map: an unset port is derived from the project path (pull request 75), 9333 only without a project; `bridge_port.rs` added. Found by ventilation. Stable → RFC → Stable after Post-Update Review. |
| 1.4.1 | 2026-11-02 | Agent (magic.spec) | Minimum toolchain 1.87 after the ruzstd and libc updates. No requirement changed. |
| 1.4.2 | 2026-11-02 | Agent (magic.run) | [ADDED] `version.rs` in the module map; the initialize answer reports the build's version. No other requirement changed. |
| 1.4.3 | 2026-11-05 | Agent (magic.spec) | Removed the `[ADDED]` and `[MODIFIED]` markers from the body: the history rows carry what changed. No requirement changed. |
| 1.5.0 | 2026-11-05 | Agent (magic.spec) | The module map gains `progress.rs`, and MCP-1 names notifications among the frames the one writer owns: a call with a progress token gets `notifications/progress` while a script runs. Source: pull request 128. Stable → RFC → Stable after Post-Update Review. |
| 1.5.1 | 2026-11-19 | Agent (magic.spec) | Minimum toolchain 1.89 after the uuid update. No requirement changed. |
| 1.6.0 | 2026-11-19 | Agent (magic.spec) | [MODIFIED] `config.rs` also reads the folder for Movie Maker recordings (`--movie-dir`, `GODOT_MCP_MOVIE_DIR`). Source: pull request 160. Stable → RFC → Stable after Post-Update Review. |
| 1.7.0 | 2026-11-27 | Agent (magic.spec) | [MODIFIED] MCP-5: `structuredContent.error`. Source: pull request 190. Stable → RFC → Stable after Post-Update Review. |
| 1.8.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] MCP-7 and the entry point: where settings may come from, which variables each file may set, the order, and the warning for a refused key. Source: pull request 208. Stable → RFC → Stable after Post-Update Review. |
