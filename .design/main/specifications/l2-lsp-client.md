# GDScript Language Server Client

**Version:** 1.5.0
**Status:** Stable
**Layer:** implementation
**Implements:** l1-code-intelligence.md

## Overview

The Rust client that asks Godot's GDScript language server for diagnostics, symbols, completion, definitions and references: how it finds or starts a server, how frames are written and read, how a document URI is matched with what the server publishes, and how long it waits.

## Related Specifications

- [l1-code-intelligence.md](l1-code-intelligence.md) - Parent concept.
- [l2-tool-handlers.md](l2-tool-handlers.md) - How tool calls reach these functions.

## 1. Motivation

Godot's language server has two quirks that decide the design: it rejects a `Content-Type` header, and on Windows it publishes URIs (`file:///C%3A/My%20Game/a.gd`) that do not look like the ones a client builds from a canonical path. A client that ignores either never gets an answer.

## 2. Constraints & Assumptions

- Godot executable known to the server (`GODOT_PATH`); the language server lives in an editor.
- `GODOT_MCP_LSP_PORT` (default `6005`) names the port of an editor that may already be running with its server.

## 4. Invariant Compliance

| L1 Invariant | Implementation |
| --- | --- |
| CI-1 Godot's answers | `LspHub` forwards the server's replies and published diagnostics; positions are shifted from 0-based to 1-based in every answer (`count_from_one`), and `compact_completion` in `tools/code.rs` reduces a suggestion to its label, kind, inserted text and detail, at most 200 of them. |
| CI-2 Silence is not success | `diagnostics` clears the stored list, opens the document, and polls up to 8 s for the published list; no answer is a timeout error, not an empty result. |
| CI-3 Project paths | `tools/code.rs` resolves `script_path` through `resolve_in_project` before the client sees it; line and column must be at least 1 and fit in 32 bits (`position_arg`, the range rule of TL-1). |
| CI-4 Private child | `connect_or_start` tries the configured port first (400 ms) and keeps that server only when it serves the call's project (CI-7). If nothing answers it starts the command of `private_editor_command`: `godot --headless --editor --lsp-port <port> --path <project>` with null standard streams and `GODOT_MCP_NO_BRIDGE=1` (the addon, if the project has it enabled, then opens no bridge in that editor), waits up to 60 s for the port, and holds the editor as a `TiedChild` (`tied_child.rs`, [l2-tool-handlers.md](l2-tool-handlers.md) §5.18): it is killed with everything it started when the hub is dropped, and when the server is gone, however it ends. An editor found on the configured port is not tied. Starting is serialized (`starting`), so concurrent first calls share one editor; a client the server closed (`closed`) or whose writer is gone is replaced by the next call. A private editor never learns about scripts written after it started (`didSave` and `workspace/didChangeWatchedFiles` change nothing in a headless editor), so the hub keeps the modification time and size of every `.gd` file and of `project.godot` from its start (`script_stamp`, skipping hidden directories and `.gdignore`) and starts it again when they differ, not counting the file asked about, which is sent with its text. `diagnostics_if_reachable` restarts such a stale editor instead of falling back to the headless check. |
| CI-5 No state left behind | After symbols, completion, definition and references the document is closed again (`close_quiet`); diagnostics already did. `language_server_answers_the_same_script_again` asks three times. |
| CI-6 Bounded frames | `framing.rs` refuses a header over 8 KiB and a body over 4 MiB. |
| CI-7 Right project | `tools/code.rs` decides `external_ok` for the project of a call: true when the project came from the editor itself, else `ToolManager::editor_may_serve` asks the bridge for its `project_dir` and answers false only when it names another directory (no bridge, or an editor that cannot say, shows no mismatch). `LspHub` methods take `external_ok`; with false, `connect_or_start` does not connect to the configured port and a live client is reused only when the hub started it itself, so a server of another project that was used earlier is replaced by a private editor for this one. The language server itself is checked as well, since the editor on the configured port need not be the bridge's (with several editors open the first one holds 6005): Godot answers an `initialize` whose root is not its project with a `gdscript_client/changeWorkspace` notification naming its own, before the result, and `connect_client` refuses that server unless the named directory is the call's project (`same_directory`). `diagnostics_come_from_the_scripts_own_project` runs an editor of another project on the port and checks that a class just created in the caller's project resolves. The diagnostics timeout names the project. Verified with a named project the editor did not have: the call took 4.8 s (a private editor start) instead of answering from the editor's server. |

## 5. Detailed Design

### 5.1 Framing

A frame is `Content-Length: N`, a blank line, and the JSON body, nothing else. Reading accepts frames split across any number of reads.

### 5.2 Document URIs

The URI sent is built from the canonical path without the Windows verbatim prefix (`\\?\`), with every character other than letters, digits and `-._~/:` percent-encoded. Diagnostics are stored and looked up by a normalized key (`uri_key`): percent escapes decoded, a leading slash before a drive letter dropped, backslashes turned into slashes, and the case folded on Windows. Two spellings of one file therefore meet.

### 5.3 Timeouts

| Step | Limit |
| --- | --- |
| Editor start (port opens) | 60 s |
| `initialize` | 20 s |
| Diagnostics after opening | 8 s |
| Symbols, completion, definition, references | 15 s |

## 6. Implementation Notes

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[CLIENT]` | `src/lsp/client.rs` | Hub, requests, URIs |
| `[FRAMING]` | `src/lsp/framing.rs` | Frame reader and writer |
| `[TIE]` | `src/tied_child.rs` | The private editor ends with the server |
| `[TOOLS]` | `src/tools/code.rs` | Catalog and argument checks |
| `[E2E]` | `tests/runtime_e2e_test.rs` | Real-script tests |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-10-21 | Agent (magic.spec) | Written after pull request 6 merged, including the Windows URI repair and the document close fixed in review. |
| 1.1.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] CI-4: one editor start at a time, dead clients replaced, the private editor opens no bridge; both known limitations removed. |
| 1.1.1 | 2026-10-21 | Agent (magic.spec) | Document History rows put in version order. No requirement changed. |
| 1.2.0 | 2026-10-21 | Agent (magic.spec) | [ADDED] CI-7 row (a language server that the bridge shows to serve another project is not used); [MODIFIED] CI-3 (positions below 1 are refused). Source: simulation QA of 2026-10-21 (Q9, Q22). Stable → RFC → Stable after Post-Update Review. |
| 1.2.1 | 2026-10-22 | Agent (magic.run) | CI-7 row as built (`external_ok`, `editor_may_serve`) with the evidence of the check. No requirement changed. |
| 1.3.0 | 2026-10-29 | Agent | [MODIFIED] CI-7: a language server that reports another project (`gdscript_client/changeWorkspace`) is refused. [MODIFIED] CI-4: a private editor is started again when the project's scripts changed. Source: Frog World, diagnostics from the editor of another project on 6005. |
| 1.3.1 | 2026-11-05 | Agent (magic.spec) | Removed the `[ADDED]` and `[MODIFIED]` markers from the body: the history rows carry what changed. No requirement changed. |
| 1.4.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] CI-1: the shift covers every answer, and completions are compact. Source: the simulation QA of 2026-12-22. Stable → RFC → Stable after Post-Update Review. |
| 1.5.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] CI-4: the private editor ends with the server, also a server that is killed. Source: pull request 252. Stable → RFC → Stable after Post-Update Review. |
