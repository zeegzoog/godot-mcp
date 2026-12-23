# Live Editor Bridge

**Version:** 1.6.0
**Status:** Stable
**Layer:** concept

## Overview

Defines the channel between the MCP server and a running Godot editor: who may connect, how commands and replies are framed and matched, what an editor-side mutation must guarantee to the human working in the same editor, and how the server tells "no editor" apart from "the editor said no".

## Related Specifications

- [l1-mcp-server.md](l1-mcp-server.md) - The client-facing session that issues bridge commands.
- [l1-tool-catalog.md](l1-tool-catalog.md) - Which tools need the bridge and how they fall back without it.
- [l2-bridge-client-rust.md](l2-bridge-client-rust.md) - Server-side implementation.
- [l2-godot-editor-addon.md](l2-godot-editor-addon.md) - Editor-side implementation.
- [l1-content-authoring.md](l1-content-authoring.md) - What the authoring commands of §5.2 guarantee.
- [l1-runtime-observability.md](l1-runtime-observability.md) - The relay to a game started by Play (`game_send`, `game_status`).

## 1. Motivation

The editor is a live, stateful environment shared with a human. Anything an AI agent does there must be visible and reversible with the editor's own undo, must stay inside the scene being edited, and must not be reachable by other machines or by web pages open in the developer's browser. The 2026-10-14 simulation QA found the first bridge reachable from the LAN and from cross-origin browser pages, able to escape the edited scene, and able to silently drop property updates; this specification records the guarantees that closed those holes.

## 2. Constraints & Assumptions

- Transport: WebSocket over TCP on one port per editor (BR-13).
- Minimum editor version: Godot 4.5. Older editors refuse to start the bridge.
- The server and the editor normally run as the same OS user and share the user data directory. Containers, sandboxed packages and multi-user setups use an explicit shared secret instead.
- The editor processes commands on its main thread; a long command (re-import, viewport capture) delays the next one.
- Port selection, first match wins. Editor side: the project setting `godot_mcp/bridge_port`, the editor's `GODOT_DEBUG_PORT` environment variable, the port derived from its project path (BR-13). Server side: the `--debug-port` option, `GODOT_DEBUG_PORT`, the port derived from the project found from the server's working directory, and the legacy port `9333` when no project is found. An editor the server launches gets the server's port as `GODOT_DEBUG_PORT`.

## 3. Core Invariants

- **BR-1 Loopback only.** The editor side listens on the loopback interface exclusively; no configuration exposes it to other hosts.
- **BR-2 Shared secret on every command.** Each command carries a secret that the editor generates per session and port and publishes in a per-user location readable only by its owner. An explicit override value, set identically for both processes, replaces the published secret. A missing or wrong secret yields an explicit "unauthorized" error naming the recovery steps; no code path skips the check. A connection is trusted only after its first command carried the secret: events (a running game's replies and output, its start and stop) go to trusted connections only, a connection that sends a wrong secret, or none within a few seconds, is closed, and the number of connections is bounded without dropping a client that has just connected to make room for another. The secret is compared in constant time, and the folder that holds the published secret is restricted to its owner before the secret is written, so neither a web page open in the browser nor another local program can drive the editor or read the running game's data.
- **BR-3 Exactly one reply per command.** Every command — including malformed JSON, wrongly typed parameters, unknown command types, and replies too large to send — receives one reply, success or error. Parameters are validated before a handler runs so a type mismatch can never abort the handler without a reply.
- **BR-4 Correlated, multiplexed commands.** Each command carries a unique id; replies are matched by id, so many commands can be in flight on one connection and a late reply can never be delivered to the wrong caller.
- **BR-5 Undoable mutations.** Every editor mutation (add, remove, set properties) is recorded as a single action in the editor's undo history, and undo restores the previous state exactly — including node order and ownership of the removed subtree. The same holds for script and shader edits and InputMap changes. File operations — saving, reimporting, deleting, moving — are not undo actions; a deletion moves the files to the system trash unless the caller declines (CA-17 of [l1-content-authoring.md](l1-content-authoring.md)). Renaming a node is one such action together with everything that follows from it: the node paths and animation tracks of the scene that lead to the node get the new name, and what the editor side cannot change is listed.
- **BR-6 Scene confinement.** Node paths are relative to the edited scene root and resolve only to nodes inside that scene; a path that leaves it is "not found". The scene root cannot be removed.
- **BR-7 All-or-nothing property updates.** A property update either applies every requested value or none. Values are converted to the target property's type; unknown properties and unconvertible values reject the whole call. The reply reports the values read back after applying. A value the property does not keep (its setter stored another one, as an audio bus the editor does not know reads back as `Master`) also rejects the whole call, naming the property and both values, and leaves nothing changed; floating-point values compare approximately, and a node name, which Godot adjusts on purpose, is not compared. A number that would be stored as another one (out of the range of the property's type, a fraction for a whole number, a whole number beyond what JSON carries exactly) is refused, at any depth of an array. Properties that decide whether and how a node is saved (its owner, its scene file, a resource's path) are refused.
- **BR-8 Fast, classified failures.** An unreachable editor is detected in well under a second and reported as "bridge unavailable"; a broken or stalled connection is reported as a connection error; an editor that answered with an error is reported with its own message. These three classes are never conflated. After an editor restart the next command reconnects without operator action.
- **BR-9 Version gate.** On an editor older than the minimum supported version the bridge does not start and says why.
- **BR-10 Editor-only.** The bridge and everything shipped with it are excluded from exported games, in debug and release builds.
- **BR-11 Project-confined paths.** File paths accepted by editor-side commands resolve to `res://` paths inside the project; absolute paths inside the project are converted, anything else (including parent segments) is rejected.
- **BR-12 Saved edits only.** An edit Godot would not save — a change to a node inside an instanced scene whose children are not editable — is refused with the instance and its scene named, unless the caller asks to make that instance's children editable, which then joins the same undoable action. A node an instanced scene brings cannot be removed. It cannot be renamed there either, because Godot does not save the name.
- **BR-13 One port per project.** Without a configured port, the editor and the server derive the port from the project's canonical path with the same function, into a range below the ephemeral ports of every supported system that does not contain the legacy port. Editors of different projects (git worktrees of one repository included) therefore never compete for one port, and a server started in a project's directory reaches that project's editor. Both implementations are checked against one shared set of path-to-port cases. While the legacy port is free, an editor on a derived port also listens there, with a secret published for that port, for servers set up before ports were derived. A configured value that is no port is reported and skipped on both sides.
- **BR-14 Nothing silently ignored.** The channel is versioned: the editor side says which protocol it speaks and which parameters each of its commands takes. A parameter a command does not take is refused, never dropped, so a newer server talking to an older editor side learns that it must be updated instead of being told a call succeeded. An editor side from before the list is sent everything, as before.
- **BR-15 Bounded, readable replies.** Both sides hold a reply to the same stated size. A reply that cannot be read fails its own command at once, with a recovery step, and not at the command's timeout; text the engine encodes loosely (raw control characters) is still read.

## 5. Detailed Design

### 5.1 Envelope

| Direction | Fields |
| --- | --- |
| Server → editor | `commandId` (unique string), `type` (command name), `params` (object), `token` (shared secret) |
| Editor → server | `commandId` (echoed), `status` (`success` or `error`), `result` (object, on success), `error` (text, on error), `code` (stable name of the failure's kind, on errors whose kind is known) |

### 5.2 Command Set

| Command | Mutates | Notes |
| --- | --- | --- |
| `ping` | no | Liveness check |
| `get_version` | no | Engine version components, the bridge protocol number and every command with the parameters it takes |
| `get_project_info` | no | Name, main scene, features, absolute project directory, and the version and build of the addon the editor loaded (an addon replaced on disk shows only after the plugin loads again) |
| `get_open_scenes` | no | Open scene tabs and the active one |
| `get_scene_tree` | no | Active scene, or another open tab by `scene_path` |
| `get_node_properties` | no | Editor-visible properties as type + Godot text value (long values truncated) |
| `open_scene` | editor state | Opens a scene tab and makes it the active one, also when it reloads an open tab from disk |
| `save_scene` | disk | Saves the active scene through the editor |
| `add_node` | scene (undoable) | Native classes and global script classes deriving from Node |
| `remove_node` | scene (undoable) | Restores order and ownership on undo |
| `reparent_node`, `duplicate_node` | scene (undoable) | A node moved with the paths that lead to it; a copy of what the scene saves of a node |
| `set_node_properties` | scene (undoable) | All-or-nothing, typed conversion, read-back |
| `capture_viewport` | editor state | Switches the main screen to 2D/3D, forces a draw, returns PNG; refuses headless editors and tiny viewports |
| `run_project` / `stop_project` / `get_run_status` | play state | Editor Play mode |
| `resave_resources` | editor file system | Importable assets re-imported synchronously, other files refreshed, a loaded resource or script reloaded in place ; no paths means a background full rescan |
| `create_scene`, `create_resource` | disk | A new scene or resource file; never replaces one |
| `attach_script`, `connect_signal`, `disconnect_signal` | scene (undoable) | Attach or detach a script; a persistent signal connection made or removed |
| `list_signals`, `get_project_settings` | no | Signals of a node and their connections; project settings |
| `set_project_setting`, `set_resource_properties` | disk (resource properties undoable) | One setting set or removed (CA-4); properties of a saved resource file (CA-19) |
| `read_script`, `edit_script` | no / disk (undoable) | A script as the editor would save it; one fragment replaced |
| `script_tab` | editor state | Whether a script has a tab with unsaved changes; reloads an unchanged tab that shows an older text |
| `create_shader`, `read_shader`, `edit_shader` | disk (an edit is undoable) | Text shaders through the shader editor and the shader in memory |
| `get_input_map`, `edit_input_action` | no / disk (undoable) | InputMap actions and their events |
| `delete_files` | disk, editor file system | Project files with their companions, as the FileSystem dock deletes them |
| `move_files_check`, `move_files_apply` | no / disk, editor file system | The editor's part of a move: refuse unsaved tabs, then follow the new paths (CA-20) |
| `import_params` | disk, editor file system | A file's import parameters or importer, then a reimport |
| `game_send`, `game_status`, `game_errors` | running game | Relay to a game started by Play, the games it relays to, and the list the debugger's Errors tab kept for it (RO-13) |
| `close_editor` | process | Quits the editor after the reply; refused while scenes or scripts are unsaved unless discarded |

### 5.3 Connection Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Connecting: command issued
    Connecting --> Open: TCP + WebSocket handshake within limits
    Connecting --> CoolingDown: refused or timed out
    CoolingDown --> Disconnected: short retry window elapsed
    CoolingDown --> CoolingDown: command issued (fails immediately)
    Open --> Open: commands multiplexed by id
    Open --> Disconnected: close, error, or editor restart (pending commands fail)
```

### 5.4 Secret Distribution

```mermaid
graph LR
    E[Editor starts bridge] -->|override set?| O{GODOT_MCP_TOKEN}
    O -->|yes| U[Use override]
    O -->|no| G[Generate random secret]
    G --> F[Write user-data/godot-mcp/bridge-PORT.token, owner-only]
    S[Server connects] -->|override set?| O2{GODOT_MCP_TOKEN}
    O2 -->|yes| U2[Send override]
    O2 -->|no| R[Read token file for PORT]
    F -.removed on bridge stop.-> X[(gone)]
```

## 7. Drawbacks & Alternatives

- **Origin header checks** instead of a secret: browsers set `Origin`, but other local processes can forge it; a secret covers both.
- **One connection per command**: simpler, but cost a connect per call and flooded the editor's Output panel; replaced by one persistent multiplexed connection.
- **Chunked messages for large replies**: unnecessary once the editor's WebSocket buffers were raised; a reply that still cannot be sent is converted into a short error reply.

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[CLIENT]` | `src/bridge.rs` | Server-side connection, multiplexing, secret lookup |
| `[PROTOCOL]` | `src/bridge_protocol.rs` | Protocol numbers and the parameter list (BR-14) |
| `[EDITOR]` | `addons/godot_mcp/bridge_server.gd` | Editor-side listener, secret check, command handlers |
| `[GATE]` | `addons/godot_mcp/plugin.gd` | Version gate and bridge start-up |
| `[EXPORT]` | `addons/godot_mcp/export_plugin.gd` | Exclusion from game exports |
| `[PORT]` | `addons/godot_mcp/core/bridge_port.gd` | Editor-side port derivation (BR-13) |
| `[PORT-HOST]` | `src/bridge_port.rs` | Server-side port derivation (BR-13) |
| `[PORT-CASES]` | `tests/bridge-port-vectors.json` | Path-to-port cases both sides check |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-10-16 | Agent (magic.analyze first-time) | Reverse-engineered from the code at 94e4540; rationale from the 2026-10-14 simulation QA report (LAN/browser exposure, buffer limits, scene escape, silent property no-ops, undo fidelity, 4.5 API guard). |
| 1.1.0 | 2026-11-02 | Agent (magic.spec) | Reality sync after ventilation. [MODIFIED] Port selection: without a configured port both sides derive it from the project path, the legacy port only outside a project (pull request 75; the specification still said `9333`); BR-7 refuses a value the property does not keep (pull request 88); `open_scene` activates a reloaded tab (pull request 94); `resave_resources` reloads loaded resources (pull request 87); BR-5 says which commands are undo actions and which file operations are not. [ADDED] BR-12, which the implementation specification already carried (pull request 86); BR-13 (one port per project); the command set completed with the authoring, script, shader, input, file, import, relay and close commands. Stable → RFC → Stable after Post-Update Review. |
| 1.2.0 | 2026-11-02 | Agent (magic.spec) | [MODIFIED] `get_project_info` also answers the addon version the editor loaded, so the server can tell an addon replaced on disk from the one that runs (the update tool is in the tool catalog, TL-14). Source: pull request 102. Stable → RFC → Stable after Post-Update Review. |
| 1.2.1 | 2026-11-05 | Agent (magic.spec) | Removed the `[ADDED]` and `[MODIFIED]` markers from the body: the history rows carry what changed. No requirement changed. |
| 1.3.0 | 2026-11-27 | Agent (magic.spec) | [ADDED] BR-14 (a versioned channel that refuses unknown parameters), BR-15 (bounded and readable replies), the `code` of an error reply and the move commands. [MODIFIED] `get_version`, `get_project_info` and the setting row. Source: pull requests 149, 152, 156, 157, 181, 182, 189 and 190. Stable → RFC → Stable after Post-Update Review. |
| 1.4.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] BR-2: a connection is trusted after its first command carried the secret, only trusted connections get events, a wrong or silent connection is closed, the number of connections is bounded without pushing a new client out, the comparison takes constant time and the secret's folder is private before the secret is written. [MODIFIED] The relay row names `game_errors`. Source: pull requests 208 and 210. Stable → RFC → Stable after Post-Update Review. |
| 1.5.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] BR-5 (a rename takes the paths along), BR-7 (numbers that do not fit, properties that decide how a node is saved), BR-12 (names a scene brings) and BR-13 (a wrong port). Source: the simulation QA of 2026-12-22. Stable → RFC → Stable after Post-Update Review. |
| 1.6.0 | 2026-12-23 | Agent (magic.spec) | [ADDED] The commands `reparent_node`, `duplicate_node` and `disconnect_signal`. Source: the maintainer's decisions of 2026-12-23. Stable → RFC → Stable after Post-Update Review. |
