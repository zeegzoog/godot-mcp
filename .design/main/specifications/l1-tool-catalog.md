# Tool Catalog

**Version:** 1.25.0
**Status:** Stable
**Layer:** concept

## Overview

Defines the set of MCP tools godot-mcp offers, how each one chooses between the live editor and the headless engine, how a project directory is found when the caller does not name one, and the safety rules every tool that touches files or launches the engine must follow.

## Related Specifications

- [l1-mcp-server.md](l1-mcp-server.md) - Session, error contract and cancellation the tools run under.
- [l1-editor-bridge.md](l1-editor-bridge.md) - Commands behind the editor-backed tools.
- [l1-agent-feedback.md](l1-agent-feedback.md) - The feedback tools of this catalog and the rules specific to them (FB-1 to FB-11).
- [l2-tool-handlers.md](l2-tool-handlers.md) - Implementation of this concept.
- [l1-content-authoring.md](l1-content-authoring.md) - Tools for creating scenes and resources, attaching scripts, connecting signals and changing project settings.
- [l1-runtime-observability.md](l1-runtime-observability.md) - Tools for observing and driving a running game, and debugging a managed one.
- [l1-code-intelligence.md](l1-code-intelligence.md) - GDScript queries answered by Godot's language server.
- [l1-project-adapter.md](l1-project-adapter.md) - The project's own states and commands in a running game (PA-1 to PA-10).
- [l1-project-export.md](l1-project-export.md) - Export presets, headless exports and pack checks (EX-1 to EX-8).

## 1. Motivation

Agents call tools without seeing the implementation; a tool's contract has to be predictable from its schema and description alone. Tools that write files or start processes are where an agent can do real damage — overwrite a user's script, write outside the project, inject an engine option, or start a game that dies with the agent's terminal. This specification fixes those boundaries for every current and future tool.

## 2. Constraints & Assumptions

- A tool is "editor-backed" when it needs a running editor with the bridge enabled, "host-side" when it runs without one, and "live-first" when it prefers the editor and falls back to the engine binary.
- The engine binary is started only for: version lookup, script and shader checks, editor launch (including the private editor of the language server), running the project, a caller's one-off script (TL-13), the headless import, exports, a smoke run of an exported pack, and the fixed scripts of the host-side paths (class and setting-type checks, the load check of a new resource, import parameters, export presets).
- Tool names are stable public API (`godot_*`); renaming one is a breaking change.
- [DR] Node names are not held to the identifier pattern. The pattern protects generated source and command lines, and a node name never goes into either; the editor tools already accepted `שלום` and `with space`, and rejecting them would break scenes named in any non-Latin script. Rejected: tightening the tools to the pattern (a regression for those users) and a separate stricter pattern (no threat it would stop). Override: `/magic.spec amend l1-tool-catalog.md "strict node names"`.
- [DR] A stop without a run id ends every running game, not only the newest: the agent asked to stop "the project", and a game left running (a window, a held game that never advances) is the harm the tool exists to prevent. Rejected: stopping only the newest run (leaves the others), and refusing when several run (a stall). Override: pass `run_id`.
- The three feedback tools are host tools that follow, besides the rules below, those of [l1-agent-feedback.md](l1-agent-feedback.md). The human can switch them off or reduce them to two by configuration, so which feedback tools `tools/list` shows is fixed at start-up by that setting.

## 3. Core Invariants

- **TL-1 Schema-first validation.** Every tool publishes an input schema. Required parameters, primitive types, array item types, enumerations and the numeric ranges the tool documents (a line, a column, a tick count) are checked before the editor or the engine is contacted; a violation names the parameter, the expected type and the received type. A parameter that is an object or a list of objects whose fields the caller must get right (`steps`, `until`, `roi`) describes those fields in its schema, so the caller does not have to guess them.
- **TL-2 Live-first, fall back only on absence.** A live-first tool uses the engine binary only when the editor is unreachable. An editor that answered with an error is reported as such and never masked by a fallback.
- **TL-3 Project resolution order.** When a tool needs a project directory: an explicit `project_path` wins; otherwise the project open in the connected editor (for tools that may use the editor); otherwise the nearest directory at or above the server's working directory that contains `project.godot`; otherwise the single direct subdirectory that contains one. Several candidates are an error that lists them and asks for `project_path`. A given `project_path` must contain `project.godot`.
- **TL-4 Confined, non-destructive writes.** Host-side writes resolve inside the project only: parent-directory segments are rejected, absolute paths must land inside the project, and no part of the path may leave the project through a link, whether or not the link's target exists (a dangling link that a cloned project carries is followed to its target); a path on a network share the project does not lie on is refused by its spelling before anything at it is touched, and every file a tool writes is held to this, the second file beside a picture included. An existing file is never replaced unless the caller explicitly asks for it. A write is flushed before success is reported. The one exception is the output file of an export, a build product that is replaced as EX-4 of [l1-project-export.md](l1-project-export.md) says and that can never be a project file.
- **TL-5 No injection.** No caller-supplied string reaches the engine command line where it could be read as an option, and none is interpolated into generated source code. Class identifiers must match `^[A-Za-z_][A-Za-z0-9_]*$`; a node name is data, not an identifier: it reaches the engine only as a value, never inside generated source or a command line, and any name Godot accepts is accepted (Godot replaces the characters it forbids and the answer reports the real name); every file argument that names a project file (a scene, a script, a resource, the file of a breakpoint) must be a `res://` path without parent segments.
- **TL-6 Detached launches.** Processes started for the caller (editor, game) are detached: they receive no handle to the server's standard streams, do not inherit the server's console or process group, and keep running when the server or the client terminal is interrupted. The one exception is a managed process run (`godot_run_project` with `mode: "process"`, or without an editor), which the caller asked the server to observe and drive: it too gets no handle to the server's streams and has its own process group, but it belongs to the server, is stopped with `godot_stop_project` and ends with the server.
- **TL-7 Hints by failure class.** A failure whose kind is known carries a stable machine-readable code (MCP-5 of [l1-mcp-server.md](l1-mcp-server.md)), and the hints are chosen by that code; the words of a message decide only when a failure carries no code (an addon older than the codes, or a failure whose kind has none). Every tool error carries recovery steps matched to what failed: editor unreachable, connection broken or busy, editor-reported failure (unauthorized, no active scene, not found, unsaved changes in the editor), failure reported by the running game (denied, unsupported, not found, bad parameters), invalid arguments, engine binary failure (a missing or non-running Godot executable names `GODOT_PATH`). A generic instruction that fits every failure ("correct the arguments and retry") is not a recovery step. Project files in messages are named by their `res://` path.
- **TL-8 Bounded engine calls.** Every engine invocation expected to finish (version lookup, script and shader checks, one-off scripts, imports, exports, pack runs, the fixed scripts of the host-side paths) has a time limit and reports it when exceeded; their output is stripped of the engine banner.
- **TL-9 Editor stays in sync.** After a host-side write into the project the connected editor has open, the editor is asked to refresh that file so it is picked up (and assigned a UID) without a manual rescan.
- **TL-10 The named project wins over the editor.** A tool given `project_path` acts on that project. When a connected editor has a different project open, the editor is not used for the call: the tool takes its host-side path when it has one (reading and editing a script or a shader, creating a scene, a resource or a shader, project settings, import parameters, resource properties, deleting and moving files), and otherwise refuses with both directories and the fix. An answer that changed a file or a setting names the project directory it acted on.
- **TL-11 Stopping and asking about runs are honest.** `godot_stop_project` without a run id stops everything that runs: the editor's Play mode when it plays, and every managed run that is still running; the answer lists each one it stopped, or says that nothing was running and how the run that ended last ended, and names how each earlier run ended. A stop never claims to have ended a run that had already exited by itself. `godot_get_run_status` and `godot_run_output` answer that nothing runs when that is so (the status adds how the last run ended, and the output of a call without a run id is the run that ended last), and do not report an absent editor as a failure when no editor is needed.
- **TL-12 Closing an editor loses nothing unasked.** `godot_close_editor` closes only the editor of the named project (else the server's project, else the connected editor's own): an editor that reports another project is never asked to quit. It saves nothing; unsaved scenes and scripts keep the editor open and are listed, unless the caller passes `discard`, and the answer then names what was lost. It answers once the process has exited, or says that it still runs. An editor the server cannot reach through the bridge is stopped only when the server launched it for that project and the caller passes `discard`.
- **TL-13 A headless script leaves references intact.** A caller's script that the engine runs headless saves scenes and resources without the editor's file system, which drops their uids and writes every shader parameter it never set as null. After the run the server writes back the uid each rewritten scene or resource had, text or binary (for a file whose header had none, the uid the project already knows for its path, unless another file carries that uid; a new one for a file left with neither), removes those null parameter lines, and asks an editor that has the project open to refresh every file the script wrote and reload what it holds; the answer counts the repairs, lists the first twenty of them and names what could not be repaired, so that a script that saves a whole kit still gets an answer a client can read. Data a headless engine cannot save at all (the instances of a `MultiMesh`, which live only in the rendering server) is named in a warning with what to do instead, never reported as a clean save. Before the engine starts, the script is checked to be one the engine can run as its main loop; a script the engine could not load is an error even though the engine exits with code 0. The run is bounded and its process tree is killed at the limit.
- **TL-14 An addon older than the server is named, and can be updated.** A command the editor's addon does not know is never reported as a bare "unknown command": the error names the addon version the editor runs, the server's version and the tool that updates it, and a tool that has a file fallback (reading and editing a shader) works on the file and says so. `godot_update_addon` installs the addon of the server's own build into a project, replaces the addon folder as a whole, keeps the plugin enabled, and writes nothing when the files already are this build's. An editor that runs another build of the same version number is named as such when a call fails, and counts as not current. A parameter that an addon which lists its parameters does not take is refused, never ignored (BR-14 of [l1-editor-bridge.md](l1-editor-bridge.md)). It never replaces the addon of the server's own source tree. With an editor connected to that project it is refused unless the caller passes `restart_editor`, which closes the editor under the rules of TL-12, installs, and opens it again.
- **TL-15 Calls in one project keep apart.** Tool calls may overlap, and engine processes started for one project never damage each other's files: work that rewrites what another process may be writing (the repair of a headless script, an import, an export) runs alone in the project, runs that overlap keep their own output logs and say in the answer that they had company, and projects never wait for each other.
- **TL-16 The catalog is cheap and complete.** Every client loads the whole tool list at the start of a session, so its size stays within a stated budget; each description still says what the tool does, what it refuses, its limits and the key result fields, and longer explanation lives in the user documentation. Every listed tool declares its behaviour hints and has exactly one handler.

## 5. Detailed Design

### 5.1 Catalog

| Tool | Mode | Mutates | Summary |
| --- | --- | --- | --- |
| `godot_get_version` | live-first | no | Engine version from the editor, else the binary |
| `godot_get_project_info` | editor | no | Name, main scene, features, directory |
| `godot_launch_editor` | host | process | Starts the editor for the resolved project; the server keeps the process handle |
| `godot_close_editor` | live-first | process | Quits the project's editor without saving and waits for its process to exit; unsaved scenes or scripts refuse unless `discard`; never an editor of another project; without a bridge, stops only an editor the server launched, with `discard` |
| `godot_update_addon` | host (asks the editor for its project and addon version) | disk (`addons/godot_mcp`, `project.godot`); process with `restart_editor` | Installs the addon built into the server, keeps the plugin enabled, and with `restart_editor` closes and reopens a connected editor (TL-14) |
| `godot_run_project` | live-first | process / play state | Editor Play mode; without an editor (or with `mode: "process"`) a managed game with the remote debugger attached; `user_args` (managed run only) go to the game after `--`; `movie` (managed run only, not held or headless) records the run with Godot's Movie Maker, inside the project or the folder the person allows, and the run status reports the file |
| `godot_stop_project` | live-first | play state | Stops editor Play mode and managed runs, and says which, each run listed briefly (how it ended and its last error output) |
| `godot_get_run_status` | live-first | no | Whether a scene plays, and the managed runs |
| `godot_get_open_scenes` | editor | no | Open tabs, active tab |
| `godot_open_scene` | editor | editor state | Opens a scene tab |
| `godot_save_scene` | editor | disk | Saves the active scene |
| `godot_get_scene_tree` | editor | no | Node hierarchy, scene-relative paths |
| `godot_add_node` | editor | scene (undoable) | Any instantiable Node class or global script class |
| `godot_remove_node` | editor | scene (undoable) | Root is protected |
| `godot_get_node_properties` | editor | no | `{type, value}` per editor-visible property |
| `godot_set_node_properties` | editor | scene (undoable) | All-or-nothing, read-back; an exported node reference takes the path of a node in the edited scene |
| `godot_capture_viewport` | editor (windowed) | editor state | PNG of the 2D/3D viewport with dimensions |
| `godot_review_assets` | engine (windowed) | no (engine caches under `.godot/` only) | Lays out, lights and frames a set of the project's scenes in a temporary rendering process built in memory, and answers one PNG with each asset's bounds, mesh counts and rendered primitives and draw calls, and the totals |
| `godot_world_map` | engine (windowed) | no (engine caches under `.godot/` only) | A top-down orthographic map of a world split into many scene files, placed at the transforms saved in them, with each scene's bounds, the scenes without collision or geometry and the ones that fail to load, answered as one PNG and compact JSON |
| `godot_create_script` | host | disk | `.gd` from the caller's `content`, validated after writing, or from a fixed template; no overwrite by default |
| `godot_validate_script` | host | no | Headless syntax check of a script inside the project; a reference to one of the project's own autoloads is not a failure of the check, which says it was not compiled |
| `godot_run_script` | engine | what the script does; uid and parameter repairs (TL-13) | A caller's `SceneTree` script headless, bounded, with its output, its script errors and the resource repairs |
| `godot_resave_resources` | editor | editor file system | Re-import / refresh after external edits |
| `godot_get_import_params` | live-first | no | A file's import parameters, importer and imported type |
| `godot_set_import_params` | live-first | disk, editor file system | Changes import parameters or the importer, then reimports (CA-15); one call may change many files (`paths`, folders or patterns) with one reimport, refused whole before anything is written, answered with counts and not per-file dumps |
| `godot_create_scene` | live-first | disk, editor state | Scene with one root node; never replaces a scene; without an editor a global `class_name` is accepted as the root and its script attached |
| `godot_attach_script` | live-first | scene (undoable), or the scene file | Attaches or detaches a script; with `scene_path` it works without an editor too, by changing the scene's text |
| `godot_read_script` | live-first | no | Text of a script as the editor would save it, with whether the editor holds unsaved changes and a version label |
| `godot_edit_script` | live-first | disk, editor state (undoable) | Replaces one fragment of an existing script; refused while the editor holds unsaved changes to it |
| `godot_create_shader` | live-first | disk, editor state | `.gdshader` or `.gdshaderinc` from the caller's code; no overwrite by default (CA-14) |
| `godot_read_shader` | live-first | no | Shader text as the editor would save it, with whether it holds unsaved changes and a version label |
| `godot_edit_shader` | live-first | disk, editor state (undoable) | Replaces one fragment of an existing shader; refused while the editor holds unsaved changes to it |
| `godot_validate_shader` | engine | no | Headless compile with Godot's shader compiler; each error as `file:line: message` |
| `godot_connect_signal` | editor | scene (undoable) | Persistent connection inside the edited scene |
| `godot_list_signals` | editor | no | Signals of a node and their connections |
| `godot_create_resource` | live-first | disk | `.tres` of a built-in Resource class; never replaces a file; without an editor the new file is loaded once to prove it |
| `godot_set_resource_properties` | live-first | disk, editor state (undoable) | Properties of a resource saved in its own `.tres` or `.res` file; all or nothing, each value before and after (CA-19) |
| `godot_get_project_settings` | live-first | no | Settings from the editor, else from `project.godot` |
| `godot_set_project_setting` | live-first | disk | One setting: a value, a value written as `project.godot` stores it, or its removal; type-checked and escaped (CA-4); an addon older than the server is named as the reason when it cannot take the call, and nothing is written under an editor the server launched that has not connected yet |
| `godot_get_input_map` | editor | no | InputMap actions with their deadzone and events; Godot's built-in `ui_` actions on request |
| `godot_edit_input_action` | editor | disk (undoable) | Adds or removes events of one action, sets its deadzone, creates or deletes it; all or nothing (CA-16) |
| `godot_create_project` | host | disk | Minimal Godot 4 `project.godot` in a new or existing directory; never replaces a project and installs nothing else |
| `godot_delete_file` | live-first | disk, editor file system | Up to 64 project files with their companions; refused while another file uses one (a script that only writes it does not count) unless `force`; all or nothing (CA-17) |
| `godot_move_file` | live-first | disk, editor file system | Moves or renames up to 64 project files or folders with their companions and rewrites the `res://` references; all or nothing; `dry_run` (CA-20) |
| `godot_run_output` | host | no | Bounded logs, warnings and errors with stacks of a run and the list the editor's Errors tab counts for the run (RO-13) |
| `godot_game_tree`, `godot_game_get`, `godot_game_signals`, `godot_game_snapshot` | game | no | Live tree, properties, signals, summary of the running game |
| `godot_game_set`, `godot_game_call`, `godot_game_observe` | game | running game only | Property writes, including a `/` Object or Dictionary path (an unknown property is an error), permitted method calls, short signal observation; an array of numbers sets integer vectors and rects |
| `godot_game_input`, `godot_game_input_release`, `godot_game_wait`, `godot_game_physics` | game | running game only | Key, Input Map action, mouse, touch and gamepad input, gestures, drags along a path or a circle, waits for frames or game seconds, a node, a signal, a property value or a newer scene, time scale, a step of N physics ticks, mouse wheel notches |
| `godot_game_state` | game | no | Values of the state the project's adapter registered, the adapter's status and its commands with their help |
| `godot_game_command` | game | what the project's command does | Runs one command the project's adapter registered, by name, with a dictionary of arguments |
| `godot_game_scenario` | game | managed process run only | One held play-through: Input Map actions and pointers, a known number of physics ticks per step, body and property snapshots, logs; one scenario per run; releases all input when it ends |
| `godot_game_run_script` | game | what the script does | One function of a project `.gd` file run inside the running game against the live scene, compiled again on each call, with awaits, its value and its output; a held game runs ticks until it returns and holds again |
| `godot_game_probe` | game | none | Raycasts in the running game's 3D physics world, moving no node: rays between two points or straight down, or a grid of down rays answered as ground heights (at most 1024 rays or 4096 points), with mask, exclude and areas; served while held |
| `godot_game_screenshot` | game (windowed) | session memory of the run | PNG of the game, an optional frame sheet, pixel diff against the previous capture, named baselines with a region and a tolerance ; `aim`: a capture or a frame sheet from a temporary copy of the game camera centred on a world point or placed with a look-at, leaving the game's cameras unmoved; an aim without `up` takes it from the world's gravity, and a nearly one-colour capture is flagged |
| `godot_game_record` | game (windowed) | PNG files below the system temporary directory | Up to 240 frames of the game window written after the last grab; optional gif or mp4 through `ffmpeg`; refused while held |
| `godot_debug_breakpoints`, `godot_debug_control`, `godot_debug_state` | managed run | running game only | Breakpoints, pause, resume and step, stack and variables |
| `godot_code_diagnostics`, `godot_code_symbols`, `godot_code_complete`, `godot_code_definition`, `godot_code_references` | engine | no | GDScript queries from Godot's language server |
| `godot_list_export_presets` | engine | no | Export presets and every option they store |
| `godot_set_export_preset` | engine | disk | Creates or changes a preset through Godot, the exported resources included; refused while the editor has the project open; an option name may hold `@` and a Color option takes `Color(r, g, b, a)` or an HTML colour |
| `godot_export_project` | engine | disk (a build file inside the project) | Headless pack, release or debug export with a preset, after an import (EX-1 to EX-7); a macOS `.app` bundle or an Xcode project counts as the output |
| `godot_run_pack` | engine | process | Runs an exported pack for a bounded time and names the resources it could not load (EX-8) |
| `godot_note_feedback` | host | session memory | Records one observation for the maintainers |
| `godot_draft_feedback` | host (asks the editor or engine for its version) | session memory | Assembles a report from notes; no network |
| `godot_submit_feedback` | host | public issue | Publishes a draft after the human's approval; only when feedback mode is `full` |

### 5.2 Live-First Decision

```mermaid
graph TD
    A[Tool call] --> B{Arguments valid?}
    B -->|no| E1[Error: parameter + expected type]
    B -->|yes| C[Send to editor]
    C -->|success| R1[Return editor result]
    C -->|editor reported error| E2[Return editor error + class hints]
    C -->|connection broken / timeout| E3[Return connection error + retry hints]
    C -->|unreachable| D{Tool has a headless path?}
    D -->|no| E4[Error: launch editor / enable plugin / check port]
    D -->|yes| F[Resolve project, run engine binary]
```

## 7. Drawbacks & Alternatives

- **Headless `--headless` for the fallback game run**: rejected — a visible game window is what a caller of "run project" expects.
- **Free-form script content in `godot_create_script`**: accepted as the optional `content` parameter. It was rejected to keep generated code free of caller text, but `content` is not interpolated into generated code: it is the whole file, written as given, the way `godot_edit_script` already writes caller text. Callers passed it anyway and, before unknown keys were refused, got the template back with a success answer. `content` replaces the template, so it cannot be combined with `extends_class` or `class_name`; it is limited to 1 MiB like the other script tools; after writing, the script goes through the `godot_validate_script` check, and a failing check is an error answer while the file stays written for `godot_edit_script`. An engine that cannot run leaves the script unchecked, which the answer says.

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[TOOLS]` | `src/tools.rs` | Catalog, dispatch, fallback and hint logic |
| `[SCHEMA]` | `src/validation.rs` | Argument checks against the input schema |
| `[PATHS]` | `src/paths.rs` | Project discovery, confinement, identifier pattern |
| `[ENGINE]` | `src/cli_runner.rs` | Engine invocations and detached launches |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-10-16 | Agent (magic.analyze first-time) | Reverse-engineered from the code at 94e4540; rationale from the 2026-10-14 simulation QA report (script writes outside the project, engine option injection, fallback masking editor errors, Ctrl+C killing launched editors, inherited stdio handles on Windows). |
| 1.1.0 | 2026-10-16 | Agent (magic.spec) | [ADDED] Three feedback tools in the catalog table, a constraint on their configuration-dependent presence, and the link to the feedback concept. |
| 1.2.0 | 2026-10-21 | Agent (magic.spec) | [ADDED] The authoring, running-game, debugger and language-server tools in the catalog; [MODIFIED] the run, stop and status rows and TL-6 for managed process runs; links to the three concepts that are now Stable. |
| 1.3.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] The wait, screenshot and physics rows after pull request 18. |
| 1.3.1 | 2026-10-21 | Agent (magic.spec) | Document History rows put in version order. No requirement changed. |
| 1.4.0 | 2026-10-21 | Agent (magic.run) | [ADDED] The `godot_read_script` and `godot_edit_script` rows; the alternative about script content now points to them. Stable → RFC → Stable after Post-Update Review. |
| 1.5.0 | 2026-10-21 | Agent (magic.spec) | [ADDED] TL-10 (the named project wins over a connected editor) and TL-11 (honest stop and status answers); [MODIFIED] TL-1 (ranges, object schemas), TL-5 (every project file argument; node-name question left open), TL-7 (hint classes, no generic hint, `res://` spelling). Source: simulation QA of 2026-10-21 (Q1, Q4, Q12, Q20, Q21, Q22, Q24, Q25, Q26, Q28). Stable → RFC → Stable after Post-Update Review. |
| 1.6.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] TL-5: node names are data and any name Godot accepts is accepted; the identifier pattern stays for class identifiers. Resolves the open question of 1.5.0. `AGENTS.md` ("Identifier Sanitization") must follow. Stable → RFC → Stable after Post-Update Review. |
| 1.7.0 | 2026-10-26 | Agent (magic.spec) | [ADDED] `godot_create_project`, `godot_game_scenario` and `godot_check_voxel_model` in the catalog; [MODIFIED] the input row (Input Map actions) and TL-6 (a helper program the server waits for). Stable → RFC → Stable after Post-Update Review. |
| 1.8.0 | 2026-10-29 | Agent (magic.spec) | [ADDED] `godot_game_state` and `godot_game_command` in the catalog and the link to the project adapter concept. Stable → RFC → Stable after Post-Update Review. |
| 1.9.0 | 2026-10-29 | Agent (magic.spec) | [MODIFIED] `godot_create_script` takes optional `content`, validated after writing; the drawback that rejected free-form content is reversed with the reason. Stable → RFC → Stable after Post-Update Review. |
| 1.10.0 | 2026-10-29 | Agent (magic.spec) | [ADDED] `godot_close_editor` in the catalog and TL-12 (closing an editor loses nothing unasked and never touches another project's editor); [MODIFIED] the `godot_launch_editor` row: the server keeps the launched process. |
| 1.11.0 | 2026-11-02 | Agent (magic.spec) | Reality sync after ventilation: thirteen merged tools no specification named. [ADDED] The catalog rows of `godot_run_script` (pull requests 31, 87, 99), the InputMap tools (58), `godot_delete_file` (60), the export tools (89), the shader tools (91) and the import parameter tools (100, 101); TL-13 (a headless script leaves references intact); the link to the export concept. [MODIFIED] TL-4 names the export output as its one exception; the list of engine invocations, TL-8 (every finite engine call is bounded) and TL-10 (the new host-side paths); the settings row (the type now also comes from the engine, CA-4). Stable → RFC → Stable after Post-Update Review. |
| 1.12.0 | 2026-11-02 | Agent (magic.spec) | [ADDED] `godot_update_addon` in the catalog and TL-14 (an addon older than the server is named with both versions and the update call; the update installs the server's own addon, refuses the server's source tree and an editor that stays open unless `restart_editor`). Source: pull request 102. Stable → RFC → Stable after Post-Update Review. |
| 1.13.0 | 2026-11-02 | Agent (magic.spec) | [MODIFIED] TL-13: the answer of a one-off script counts the repairs and lists the first twenty instead of every one. Source: pull request 103. Stable → RFC → Stable after Post-Update Review. |
| 1.14.0 | 2026-11-02 | Agent (magic.spec) | [REMOVED] `godot_check_voxel_model` from the catalog, and the sentence of TL-6 about a helper program that a tool waits for. Stable → RFC → Stable after Post-Update Review. |
| 1.15.0 | 2026-11-02 | Agent (magic.spec) | [ADDED] `godot_game_probe` in the catalog (raycasts and ground-height grids that move no node); [MODIFIED] the `godot_game_screenshot` row: `aim`. Stable → RFC → Stable after Post-Update Review. |
| 1.16.0 | 2026-11-03 | Agent (magic.spec) | [ADDED] `godot_review_assets` in the catalog (an asset review rendered in a temporary process, nothing written to the project). Stable → RFC → Stable after Post-Update Review. |
| 1.17.0 | 2026-11-04 | Agent (magic.spec) | [ADDED] `godot_world_map` in the catalog. Source: pull request 121. Stable → RFC → Stable after Post-Update Review. |
| 1.18.0 | 2026-11-05 | Agent (magic.spec) | `godot_delete_file`: a file that a script only writes no longer refuses the deletion (CA-17). Stable → RFC → Stable after Post-Update Review. Removed the `[ADDED]` and `[MODIFIED]` markers from the body: the history rows carry what changed. No requirement changed. |
| 1.19.0 | 2026-11-05 | Agent (magic.spec) | [ADDED] `godot_game_run_script` in the catalog. Stable → RFC → Stable after Post-Update Review. |
| 1.20.0 | 2026-11-09 | Agent (magic.spec) | [MODIFIED] TL-11: the stop and status answers say how ended runs ended, and the output of the run that ended last stays readable. Source: pull requests 130 and 131. Stable → RFC → Stable after Post-Update Review. |
| 1.21.0 | 2026-11-19 | Agent (magic.spec) | [ADDED] `godot_set_resource_properties` in the catalog. Source: pull request 158. Stable → RFC → Stable after Post-Update Review. |
| 1.22.0 | 2026-11-19 | Agent (magic.spec) | [MODIFIED] `godot_run_project`: the `movie` option and the recording in the run status. Source: pull request 160. Stable → RFC → Stable after Post-Update Review. |
| 1.23.0 | 2026-11-27 | Agent (magic.spec) | [ADDED] `godot_move_file` and `godot_run_pack` in the catalog, TL-15 (overlapping calls in one project) and TL-16 (the size and completeness of the tool list). [MODIFIED] TL-7 (error codes), TL-8 (pack runs), TL-13 (data a headless save cannot keep), TL-14 (another build of one version, unknown parameters) and the rows of the stop, node-property, resource, setting, wait, screenshot and preset tools. Source: pull requests 149 to 153, 155 to 157, 178, 189 to 191, 194, 196 to 198. Stable → RFC → Stable after Post-Update Review. |
| 1.24.0 | 2026-11-27 | Agent (magic.spec) | [MODIFIED] TL-13: a file an earlier write left without its uid keeps the uid the project knows for it. Source: pull request 148. Stable → RFC → Stable after Post-Update Review. |
| 1.25.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] TL-4 (links are followed whether or not their target exists, network shares are refused by their spelling) and the rows of `godot_validate_script`, `godot_set_import_params`, `godot_create_scene`, `godot_attach_script`, `godot_set_project_setting`, `godot_run_output`, `godot_game_set`, `godot_game_input`, `godot_game_screenshot`, `godot_set_export_preset` and `godot_export_project`. Source: pull requests 208, 210, 212, 214, 215, 216, 221, 223, 226, 227 and 228. Stable → RFC → Stable after Post-Update Review. |
