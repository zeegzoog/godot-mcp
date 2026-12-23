# Godot Editor Addon

**Version:** 1.20.0
**Status:** Stable
**Layer:** implementation
**Implements:** l1-editor-bridge.md

## Overview

The editor side of the live bridge, written in GDScript and shipped as `addons/godot_mcp`: an `EditorPlugin` that gates on the engine version and starts the bridge node, the bridge node itself (listener, secret, parameter validation, command handlers), and an export plugin that keeps the addon out of exported games.

## Related Specifications

- [l1-editor-bridge.md](l1-editor-bridge.md) - Parent concept.
- [l1-content-authoring.md](l1-content-authoring.md) - CA-7 to CA-10: reading and editing scripts (§5.3); CA-4, CA-14 to CA-17: settings, shaders, import parameters, InputMap actions and file deletion (§5.2, §5.4).
- [l2-bridge-client-rust.md](l2-bridge-client-rust.md) - The server-side peer.
- [l1-distribution.md](l1-distribution.md) - DS-5: shipped as a separate archive.
- [l1-release-lines.md](l1-release-lines.md) - RL-4: the addon gates on the supported range of Godot versions.
- [l2-release-branches.md](l2-release-branches.md) - The range constants in the addon and the list of version-dependent forms.

## 1. Motivation

GDScript fails differently from Rust: assigning a wrongly typed value to a typed variable, or calling a method the running engine lacks, raises a script error that aborts the handler without a reply, and the caller only sees a timeout. The conventions below exist to prevent exactly that.

## 2. Constraints & Assumptions

- Target: one build for every supported Godot minor version, 4.5 to 4.8 on 2026-11-20. `MIN_MAJOR`/`MIN_MINOR` (the oldest supported version) and `TESTED_MINOR` (the newest tested) in `plugin.gd` declare the range; `config/features` in the development `project.godot` is the oldest supported version; `tests/version_sync_test.rs` keeps them equal to `.github/godot-version` and the CI matrix.
- Observed conventions:
  - Strict static typing for locals, members and return types.
  - No `class_name` in any addon script: a global class would be listed in every exported game's class list while its script is left out. Scripts are loaded by path.
  - Command parameters are read untyped and validated against `PARAM_TYPES` before a handler runs.
  - APIs missing from the first release of the oldest supported version (4.5.0) are called through `has_method()` + `call()`; APIs present there are called directly; an answer field that only newer versions can fill is optional. Example: `EditorFileSystem.is_importing` exists from 4.7, so it is guarded in every build.
  - No third-party dependencies; standard Godot API only.
  - Log lines are prefixed `[Godot MCP]`; connect/disconnect logs only when the project setting `godot_mcp/verbose` is true.
- The repository root is a minimal Godot project (`project.godot`) so the addon can be enabled and syntax-checked in isolation.

## 4. Invariant Compliance

| L1 Invariant | Implementation |
| --- | --- |
| BR-1 Loopback only | `TCPServer.listen(port, "127.0.0.1")`. |
| BR-2 Shared secret | `prepare_token`: `GODOT_MCP_TOKEN` if set, else 24 random bytes hex-encoded, written to `OS.get_data_dir()/godot-mcp/bridge-{port}.token` with owner-only permissions (and to `bridge-9333.token` as well while the legacy listener of BR-13 runs ) and deleted in `stop_server`. `handle_message` rejects any message whose `token` is not a string equal to the secret (compared in constant time), before reading anything else. A peer is authenticated by its first command with the valid secret, and `broadcast_event` sends only to authenticated peers; a wrong or missing secret, or invalid JSON before authentication, gets the Unauthorized reply and then a close, and a peer that has not authenticated within 5 s is closed. At most 8 peers are kept: room is made by dropping a peer that is already closing, then the oldest unauthenticated peer past a 1 s grace period, and otherwise the new connection is refused before any buffer is allocated. The secret's folder is restricted to its owner before the secret is written. |
| BR-3 Exactly one reply | Malformed JSON and non-object payloads get an error reply; `type`/`params` are type-checked by hand; `validate_params` checks each declared parameter (JSON null treated as absent, int accepted for float); unknown types get "Unknown command type"; `PARAM_TYPES` has an entry for every command and a parameter it does not list is refused with the accepted names (BR-14); `send_json` falls back to a short error reply when the full reply cannot be sent. WebSocket buffers are 4 MiB inbound and 32 MiB outbound. An error whose kind is known carries `code` (`send_error`). |
| BR-4 Correlated commands | Every reply echoes `commandId` (non-string ids are stringified). |
| BR-5 Undoable mutations | `add_node`, `remove_node` and `set_node_properties` each create one `EditorUndoRedoManager` action in the scene's history; remove records the child index and every owned descendant so undo restores order and ownership; the new or removed node is kept alive by an undo/do reference. A new `name` goes through `editor/node_rename.gd`, which collects the `NodePath` values and animation tracks of the scene that lead to the node and changes them in the same action (`updated_paths`, `stale_paths`; `renaming_a_node_updates_the_paths_that_lead_to_it`). `reparent_node`, `duplicate_node` and `disconnect_signal` (`editor/node_ops.gd`) are one action each; a move writes the crossing paths anew with the same class and restores the place of the node before the paths, because a `RemoteTransform` moves its target as soon as its path leads there (`moving_a_node_to_another_parent_keeps_its_place_and_the_paths`, `duplicating_a_node_copies_what_the_scene_saves`, `disconnecting_a_signal_is_undone_with_its_bound_values`). |
| BR-6 Scene confinement | `find_scene_node` accepts a result only if it is the edited root or a descendant of it; `.`/empty means the root; removing the root is refused; reported paths are `root.get_path_to(node)`. |
| BR-7 All-or-nothing updates | `set_node_properties` converts every value first (`convert_property_value`: numbers, vectors/rects/colors from arrays or objects, colors from strings, `res://` resources, packed arrays, Godot literals via `str_to_var`), rejects the whole call on any unknown property or conversion error, then applies all values in one action and replies with values read back. Every text a caller gives to `str_to_var` (a Godot literal, a typed array or dictionary, a game argument) first goes through `text_builds_no_object` of `core/property_values.gd`: text that would build an `Object(…)` or load a `Resource(…)`, also inside an array or a dictionary, and a `;` outside a string (Godot reads it as a comment to the end of the line) are refused; the running game, which cannot load the addon's core files, and the headless settings script keep copies, and a test holds the three equal. A `res://` path for an Object property or element is refused when it has a `..` segment. A `metadata/<name>` key the node does not have yet is the one unknown key that is created instead of rejected, as the inspector's Add Metadata does: `set_meta` inside the same action (undo calls `remove_meta`, and the property list is refreshed on both sides). The name must be a valid identifier and the value must not be `null`; a whole number becomes an `int`; any other value keeps its JSON type; a violation rejects the whole call. An existing entry keeps its type. A name with `:` steps through the node's own resources with the running game's resolver (`game.set`), so a path means the same in the editor and in the game; the last segment is a property of the last resource, converted like any other, and the change joins the same action. A resource saved outside the edited scene (a `.tres` file or another scene's sub-resource) is refused with the file named. `get_node_properties` takes an optional `properties` list with the same paths and reports a name it cannot read in `property_errors`. Every value is read back after it is set: `set_node_properties` tries the values, puts them back, and refuses the whole call when a setter kept another value, naming the property and both values (floats and float-based types compare approximately; `name` is not compared); an unknown audio bus lists the editor's buses and points to the bus layout file and an editor restart. `add_node` checks its `properties` the same way and lists them in `applied`. An exported node reference (`PROPERTY_HINT_NODE_TYPE`) takes a node path relative to the node (in `add_node`, `../` starts at the new parent) naming a node of the edited scene and of the property's native or script class; `null` clears it, anything else rejects the call, and answers show such a value with its path. Numbers go through the exact conversions of `core/property_values.gd`, packed arrays element by element; whole numbers JSON cannot carry arrive as text (`a_number_that_does_not_fit_is_refused_and_packed_arrays_keep_their_elements`). `owner`, `scene_file_path` and the identity of a resource are refused (`a_property_that_would_drop_a_node_from_the_saved_scene_is_refused`). |
| BR-8 Fast, classified failures | Errors are replied as `status: error` with a human-readable message; the server classifies them. |
| BR-9 Version gate | `plugin.gd` compares `Engine.get_version_info()` with `MIN_MAJOR`.`MIN_MINOR` and `TESTED_MINOR`: an older version prints an error saying the addon needs that Godot version or newer and the bridge does not start; a newer version (a later minor version than `TESTED_MINOR`, or a later major version) prints a warning that names the tested range ("tested with Godot 4.5 to 4.8; it should work") and the bridge starts (RL-4). |
| BR-10 Editor-only | `export_plugin.gd` (registered before the bridge so it works even if the bridge fails) skips every file under its own directory; its name sorts before the built-in "GDScript" export plugin, which would otherwise remap `.gd` files first and end the chain. |
| BR-11 Project-confined paths | `to_res_path` normalizes separators, localizes absolute paths, and rejects anything outside `res://` or containing a `..` segment; used by `open_scene`, `get_scene_tree`, `run_project`, `resave_resources`, `read_script` and `edit_script`, and by `script_tab`, the shader commands, `import_params` (the file and `copy_from`) and `delete_files` (each path), and by every path the move commands name, which must already be written as `res://`. |
| BR-12 Saved edits only | `set_node_properties`, `add_node` (the parent), `attach_script` and `connect_signal` (the source) walk the node's owner chain up to the edited root (`locked_instances`); an instance on it whose children are not editable (`is_editable_instance`) means Godot would save nothing about the node, so the command is refused with the instance and its scene named, unless `make_editable` is true: then `set_editable_instance(…, true)` joins the same undo action and the answer lists the instances in `made_editable`. `remove_node` refuses a node owned by an instance, which Godot cannot delete, and `reparent_node` one that an instanced or inherited scene brings, for which Godot saves no other parent (`a_move_that_cannot_be_saved_is_refused`). `get_scene_tree` reports `instance` and `editable_children` on instance nodes. |
| BR-13 One port per project | `read_configuration`: `godot_mcp/bridge_port`, else `GODOT_DEBUG_PORT` when it is an integer, else `core/bridge_port.gd` (`project_path()` resolves symlinks by opening the directory and reading back its current path; `port_for` is the server's formula, with 64-bit integer arithmetic masked to 32 bits). `port_origin` names the source in the start-up line and in a failure. With a derived port other than 9333, `start_server` also listens on 9333 through a second loopback `TCPServer` when it is free, and writes the token for it; a busy legacy port is skipped silently. |
| BR-14 Nothing silently ignored | `PROTOCOL` is 2; `get_version` answers it with `commands`, every command and its parameter names. |
| BR-15 Bounded, readable replies | The 32 MiB outbound buffer above; the server repairs what `JSON.stringify` leaves raw. |

## 5. Detailed Design

### 5.1 Files

```plaintext
addons/godot_mcp/
├── plugin.cfg          name, version (must equal the server's), entry script
├── plugin.gd           EditorPlugin: version gate, export plugin, bridge node lifecycle
├── bridge_server.gd    bridge node: listener, secret, validation, handlers, replies
├── export_plugin.gd    EditorExportPlugin: skip the addon folder on export
├── editor/script_ops.gd       read and edit a script through the script editor (see §5.3)
├── editor/shader_ops.gd       create, read and edit a text shader through the shader editor (see §5.4)
├── editor/import_ops.gd       a file's import parameters by ConfigFile; also run by the server's headless path (see §5.4)
├── editor/file_ops.gd         delete files the way the FileSystem dock does (see §5.4)
├── editor/node_rename.gd      the node paths and animation tracks that follow a renamed or moved node (BR-5)
├── editor/node_ops.gd         move and duplicate a node, disconnect a signal (BR-5)
├── editor/resource_ops.gd     create a resource file of an engine or a script class (CA-21)
├── core/bridge_port.gd        the port derived from the project path (BR-13)
├── core/runtime_override.gd   override.cfg for editor Play, restored afterwards
├── core/property_values.gd    value conversion and the changes to a saved resource file, shared with the headless runner
├── editor/game_relay.gd       EditorDebuggerPlugin relaying mcp:* messages of a played game
├── runtime/            in-game component loaded only while a debugger is attached (see l2-game-runtime.md)
└── *.gd.uid            Godot UID sidecars (committed)
```

### 5.2 Handler Notes

- `capture_viewport`: refuses headless editors; switches the main screen to 2D or 3D (`auto` picks 3D for a `Node3D` root), waits two frames, forces a draw (an idle editor in low-processor mode would otherwise never redraw), rejects images under 16 px, downscales to `max_dimension` (default 1568) with Lanczos, returns base64 PNG with width, height and view.
- `resave_resources`: refuses while an import is running (`is_import_running`: guarded call before 4.7, direct call from 4.7); with no paths starts a background `scan()`; otherwise re-imports importable files synchronously and calls `update_file` for others; reports reimported, refreshed, missing and invalid paths. A resource the editor has loaded is reloaded in place, and a loaded script without a tab gets its new source, listed in `reloaded_resources`, so a material sees a rewritten shader's new uniforms.
- `get_project_info`: also answers `addon_version`, the `version` of `res://addons/godot_mcp/plugin.cfg`, and `addon_build`, an MD5 over the addon's scripts in path order (`addon_build_of`), both read once when the bridge starts. The files on disk can change under a running editor, so the server compares these values, not the files, with its own (TL-14). `pid` is the editor's process id.
- **Startup gate** (`bridge_server.gd`): while the editor's first scan of the project's files runs, only `ping`, `get_version` and `get_project_info` are answered (`ping` says `starting`); any other command gets an error that says why and what to do, because the editor opens its scenes in the call that ends the scan and a scene opened before that would lose its tab. The flag is set once `EditorFileSystem.is_scanning()` is false and never cleared.
- `open_scene`: after reloading an open background tab from disk it switches to that tab and names it in `active_scene`; when the editor did not switch, the command fails with the fix. The file is loaded once before the editor is asked, with the engine's messages collected, so a scene that does not load is `LOAD_FAILED` and the active tab stays (`a_scene_that_does_not_open_says_why_and_leaves_the_active_tab`).
- `add_node`: native classes must derive from `Node` and be instantiable; global script classes are looked up in the project's class list, and a script that is not `@tool` is made as the Create Node dialog does, its native base with the script attached; non-Node script instances are freed.
- `get_node_properties`: only properties with editor usage; values in Godot text form, truncated at 2000 characters. A property that holds no object (an unset `material`) is read as `null`, not as a freed object.
- `list_signals`: for each signal, `connections` is a list of `{target, method}` for the connections whose target is a node of the edited scene (`target` is the scene-relative path); connections the editor made to its own panels are left out.
- `create_scene`, `create_resource`: create the missing folders of the path first (`make_dir_recursive_absolute`); a failure to create one is reported with the folder; refuse an existing file; the scene is packed and opened, the resource of an engine class saved with `ResourceSaver`, one of a global script class written as text that names the script (`editor/resource_ops.gd`: the class and its native base come from the project's class list, so the script is neither loaded nor run), and registered with the file system. A virtual resource class is refused: it has methods of its own flagged `METHOD_FLAG_VIRTUAL_REQUIRED`, or is `AudioStream` or `VideoStream`, which Godot 4.5 does not flag. `attach_script`, `connect_signal`: one undo action each (without `target_path` a connection leads to the node that emits); the script must exist in the project, the target must have the method, a connection that exists is refused. `set_project_setting`: the key is a plain `section/path` without an empty, `.` or `..` segment, the value a string, number, boolean, array or object; the setting's type is the stored one, else the engine's (`_defined_setting_key`; a feature override such as `name.mobile` has the type of `name`), and a value of that type is kept: a whole number becomes an `int`, an HTML color or color name a `Color`, a name a `StringName` or `NodePath`, and for any other type the `project.godot` text, accepted only when it starts with the type's name and parses to it (`_setting_from_text`, never an Object), the same rules as the server's file fallback (CA-4, CA-11); the old value is restored if saving fails. It also takes `value_text` (built-in constructors only), `remove` and `replace_type`, with the rules of the tool handlers §5.5.
- `set_resource_properties` (`core/property_values.gd`, shared with the headless runner): the values are tried on a copy in rounds, each applying the names the copy has now and then looking again, so a count adds its entries before they are set; a name no round adds refuses the call and the loaded resource is untouched; when the change adds or removes properties, the undo values hold every property in load order.
- `script_tab` (`script_path`, `reload`): reports whether the script has an open tab and whether it holds unsaved changes or cannot be matched to the file; with `reload`, an unchanged tab that shows an older text gets the file's text. The server asks it before it overwrites a script, and refuses the overwrite when typing could be lost.
- `get_input_map`, `edit_input_action`: events are built from `type` `key` (key name, `physical` by default, modifiers), `mouse_button`, `joypad_button` or `joypad_motion`; the change of one action is one `EditorUndoRedoManager` action and `ProjectSettings.save()` writes it (CA-16).
- `game_send`, `game_status`: the relay of `editor/game_relay.gd` to a game started by Play; `game_send` refuses when the relay is not active. `game_errors`: the grouped Errors-tab list the relay keeps for the game, also after it ended (RO-13).
- `bridge_server.gd` start-up: when the port is taken (`Already in use`, typically a second editor), the failure message says that probably another editor uses the port and that a server connected to it talks to that editor, and names the two settings that change the port. It is printed to the Output and, when the editor has a toaster (`has_method` guard, not measured in a window), shown as an error toast.
- `plugin.gd`: with the environment variable `GODOT_MCP_NO_BRIDGE=1` the plugin still registers the export exclusion but opens no bridge and says so in the log; the server sets it for the private editor of the language server.
- `game_status`, relay: the plugin lists the played games and their `hello`; the host waits for it before it sends anything to a game started by Play.
- `move_files_check`, `move_files_apply` (`editor/file_ops.gd`, CA-20): both commands refuse a path that is not a `res://` path inside the project; the check refuses a scene, GDScript or shader tab with unsaved changes that the move would touch (and shader tabs that cannot be matched to their file); after the server moved the files, the apply step updates the uid table and cached resource paths, the paths of open scenes (reloaded), script tabs and the project settings in memory (saved), saves again the binary files that named an old path (`resaved`), sends the dock's moved signals and rescans. A rewritten shader the editor holds, and its saved tab, get the file's text (`follow_file`); one whose tab gained typing or can no longer be matched since the check, or whose file is over 1 MiB or not valid UTF-8, is left alone and the answer carries a warning.
- `close_editor` (`discard`): lists unsaved scenes (`EditorInterface.get_unsaved_scenes` and the bridge's own undo-version check) and script tabs with unsaved typing; with any and no `discard` it answers `closing: false` with the lists and stays open. Otherwise it answers `closing: true` with `OS.get_process_id()` and what it discarded, stops Play, and calls `get_tree().quit()` three frames later, after the reply has left.

### 5.3 Script Commands

`read_script` and `edit_script` realize CA-7 to CA-10 of [l1-content-authoring.md](l1-content-authoring.md). Their logic lives in `editor/script_ops.gd` (loaded by path, no `class_name`); the two handlers in `bridge_server.gd` only validate the parameters, turn the path into a `res://` path with `to_res_path` and send the reply. The version label and the line-ending and size rules are the ones of [l2-tool-handlers.md](l2-tool-handlers.md) §5.4, with the same test vectors.

Facts the design rests on, measured on Godot 4.8-beta1 in the headless editor (`script_editor_facts_for_reading_and_editing`):

- A script opened with `EditorInterface.edit_script` has a code editor even without a window: `ScriptEditor.get_open_script_editors()` lists it and `get_base_editor()` returns its `CodeEdit`.
- A script has unsaved changes when the `CodeEdit`'s `get_version()` differs from `get_saved_version()`. The unsaved text is the `CodeEdit`'s `text`; the loaded script resource keeps the saved text (`source_code` does not follow the buffer).
- A replacement made between `begin_complex_operation()` and `end_complex_operation()` is reversed by one `undo()`, which also returns the version to the saved one.
- `script.source_code = text`, `ResourceSaver.save`, `tag_saved_version()`, `EditorInterface.get_resource_filesystem().update_file` and `script.reload(true)` write the file, clear the unsaved state and give a running `@tool` node the new code.
- `ScriptEditorBase` has no `get_edited_resource()` and `get_current_editor()` is null in the headless editor, so an editor is matched to a path through the two lists: `get_open_scripts()` and `get_open_script_editors()` have the same order.

Pairing rule: an editor is paired with a path only when both lists have the same length and, where the editor names its tab (the `_tab_name` metadata, present in Godot 4.8-beta1 and absent in 4.5.2, as the runs on the older Godot versions showed), that name starts with the file name. Where the metadata is absent the equal lengths are the only check. Other tabs (a help page, a text file) can make the lists differ in a real window; that case was not measured headless, so it is handled by refusing: the answer says the editor state cannot be matched and names the fix (close the extra tabs, or save the script, then read again).

`read_script` (`script_path`): the path must end in `.gd`, name an existing file and be at most 1 MiB; a leading UTF-8 byte order mark is removed before the text is checked, so the file is not refused as invalid UTF-8. The answer is `{path, text, source, dirty, version}`: `source` is `editor` and `dirty` is true when the paired editor has unsaved changes (the text is the `CodeEdit`'s, line endings as `\n`); otherwise `source` is `file`, `dirty` is false and the text is the file's. `version` is the label of the returned text. An unpaired or unmatched editor is read as the file; the answer does not claim `dirty: false` for a script whose editor state is unknown, it carries `editor_state: "unknown"` and the reason.

`edit_script` (`script_path`, `old_text`, `new_text`, optional `version`):

1. Validate as for `read_script`; `old_text` is not empty and differs from `new_text`.
2. Pair the editor. Unknown editor state → refuse (pairing rule). A paired editor with unsaved changes → refuse with the path and the fix (save in the editor or discard, then read again) and change nothing (CA-9). A paired saved editor whose text differs from the file (the file changed on disk and the editor has not reloaded it) → refuse with the same kind of fix.
3. The text to edit is the paired editor's, else the file's, with `\r\n` read as `\n`. If `version` is given it must equal the label of that text, otherwise refuse (CA-8). Count the occurrences of `old_text`: zero or more than one → refuse with the count.
4. Apply: open the script in the editor when it is not open (`edit_script`; this adds a tab, which is visible to the person and acceptable), replace the fragment on its `CodeEdit` as one complex operation (one undo step), then save as in the facts above so the editor, the file and the loaded script agree (CA-10). A failure after the change started (the save) undoes the operation before replying.
5. The answer is `{path, replaced: 1, version, source: "editor"}` with the label of the new text.

A file that started with a byte order mark is saved the way Godot saves a script, and the answer says whether the mark is gone (`bom_removed`), by looking at the first bytes of the file after the save; the mark is not written back. Measured on Godot 4.8-beta1: `ResourceSaver` writes no mark, so `bom_removed` is true. Godot writes none itself, so restoring it would make the editor and the file disagree on the next save.

The editor writes the file with its own line-ending setting, so a script edited through the editor ends up with the editor's endings; the file fallback keeps the file's.

Every reply path sends exactly one answer (BR-3); the parameters are read untyped and validated (`PARAM_TYPES`: `script_path`, `old_text`, `new_text`, `version` are strings).

### 5.4 Shader, Import and File Commands

Each lives in its own file under `editor/`, loaded by path with no `class_name`; the handler in `bridge_server.gd` validates the parameters, confines the path with `to_res_path` and sends the one reply. Each operation returns a Dictionary that is either `{"error": …}` or the answer.

- **Shaders** (`shader_ops.gd`, CA-14): `create_shader` (`shader_path`, `code`, `overwrite`), `read_shader` (`shader_path`), `edit_shader` (`shader_path`, `old_text`, `new_text`, `version`). They follow the script commands of §5.3 through the shader editor: the version label is the same 64-bit FNV-1a label, an edit is one undo step in the shader's tab, a tab with unsaved changes refuses an overwrite or an edit, and the shader resource the editor holds gets the new code, so every material using it follows. A new file gets a `.uid` file; an existing one keeps its uid.
- **Import parameters** (`import_ops.gd`, CA-15): `import_params` (`path`, `action` `get` or `set`, `params`, `copy_from`, `reimport`, `importer`). Only `ConfigFile` work and no editor class, so the server's headless path copies the same file into its throw-away project. A string value is parsed with `str_to_var` only into types whose text holds numbers or strings, so parsing never creates an object. A refusal writes nothing. The editor handler reimports through the editor's file system and reports the importer the reimport used. A missing importer puts the former settings back and imports them again (CA-15).
- **Deletion** (`file_ops.gd`, CA-17): a reference found in a `.gd` file that only writes the path (a generator saving its output, followed through constants and variables, conservative: anything else counts as used) has `kind: written` and becomes a warning instead of a refusal; every other reference has `kind: used` and refuses unless `force`. `delete_files` (`paths`, `force`, `allow_empty_dir`, `dry_run`, `trash`). A shader or include with unsaved or unmatched shader editor tabs refuses the call. Text files are searched for a path or uid of each file being deleted and binary resources are asked for their dependencies; the reference count per file is always complete. Protected paths and aliases are refused first; then scene and script tabs are closed (a tab with unsaved changes refuses the call), the files leave the resource cache and the editor file system, and they are moved to the system trash unless `trash` is false. Nothing is deleted while any path is refused. A use of a script's `class_name` is a reference of kind `used` with `class_name` in it.

## 6. Implementation Notes

- Known limitation: the owner-only permission on the token file is set through `FileAccess.set_unix_permissions` and has not been verified on a multi-user Linux host.
- Known limitation: the bridge processes commands on the editor's main thread; a synchronous re-import blocks other commands until it finishes.
- When `undo_redo` is not injected (only possible outside the plugin) mutations apply directly; the plugin always injects it.

## 7. Drawbacks & Alternatives

- **A GDExtension in Rust** for the editor side: shared types with the server, but a compiled artifact per platform and engine version; GDScript keeps the addon portable and dependency-free.

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[PLUGIN]` | `addons/godot_mcp/plugin.gd` | Version gate and lifecycle |
| `[BRIDGE]` | `addons/godot_mcp/bridge_server.gd` | Listener and command handlers |
| `[EXPORT]` | `addons/godot_mcp/export_plugin.gd` | Export exclusion |
| `[CFG]` | `addons/godot_mcp/plugin.cfg` | Addon metadata and version |
| `[SCRIPTS]` | `addons/godot_mcp/editor/script_ops.gd` | Reading and editing a script through the script editor |
| `[DEVPROJ]` | `project.godot` | Development project enabling the addon |
| `[OVERRIDE]` | `addons/godot_mcp/core/runtime_override.gd` | override.cfg for editor Play, restored afterwards |
| `[PORT]` | `addons/godot_mcp/core/bridge_port.gd` | Port derived from the project path |
| `[VALUES]` | `addons/godot_mcp/core/property_values.gd` | Property value conversion and the changes to a saved resource file, shared with the headless path |
| `[SHADERS]` | `addons/godot_mcp/editor/shader_ops.gd` | Shader commands |
| `[IMPORT]` | `addons/godot_mcp/editor/import_ops.gd` | Import parameter edits, shared with the headless path |
| `[FILES]` | `addons/godot_mcp/editor/file_ops.gd` | File deletion |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-10-16 | Agent (magic.analyze first-time) | Reverse-engineered from the addon at 94e4540; known limitations carried over from the 2026-10-14 QA report's open items. |
| 1.1.0 | 2026-10-20 | Agent (magic.spec) | [MODIFIED] Target, guard convention and BR-9 per release line; newer-minor warning. Stable → RFC → Stable after Post-Update Review. |
| 1.2.0 | 2026-10-21 | Agent (magic.spec) | [ADDED] The runtime, relay and override files, and the handler notes of the authoring commands. |
| 1.3.0 | 2026-10-21 | Agent (magic.spec) | [ADDED] The `GODOT_MCP_NO_BRIDGE` switch of the plugin. |
| 1.3.1 | 2026-10-21 | Agent (magic.spec) | Added the Play override script to Canonical References. No requirement changed. |
| 1.4.0 | 2026-10-21 | Agent (magic.run) | [ADDED] §5.3: the `read_script` and `edit_script` commands, the measured script-editor facts they rest on, the pairing rule between an editor and a path, the refusal while unsaved changes exist, and the new file `editor/script_ops.gd`. Stable → RFC → Stable after Post-Update Review. The canonical reference for the new file is added with the file. |
| 1.4.1 | 2026-10-21 | Agent (magic.run) | Added the script operations file to Canonical References now that it exists. No requirement changed. |
| 1.4.2 | 2026-10-21 | Agent (magic.run) | The tab-name check of the pairing rule applies only where the editor names its tab: the carry to the 4.5, 4.6 and 4.7 lines failed because those editors have no `_tab_name` metadata. No other requirement changed. |
| 1.5.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] Handler notes: unset object properties, scene-only signal connections, missing folders created, settings key segments, a port clash shown as an editor notification, byte order mark on read, and the open measurement of the byte order mark on save. Source: simulation QA of 2026-10-21 (Q7, Q8, Q13, Q15, Q17, Q28). The line-ending difference of §5.3 stays as written. Stable → RFC → Stable after Post-Update Review. |
| 1.5.1 | 2026-10-21 | Agent (magic.spec) | §5.3: the byte order mark is reported when a save drops it and is not restored; the answer measures it instead of the specification guessing. No other requirement changed. |
| 1.6.0 | 2026-10-22 | Agent (magic.run) | [MODIFIED] `list_signals` answers objects with `target` and `method`; the byte order mark note records the measurement; the port clash message and toast as built. Stable → RFC → Stable after Post-Update Review. |
| 1.7.0 | 2026-10-29 | Agent (magic.spec) | [MODIFIED] BR-7: a missing `metadata/<name>` entry is created by `set_node_properties` inside the same undo action, with the identifier and non-null checks; the all-or-nothing rule is unchanged. Source: pull request 63. Stable → RFC → Stable after Post-Update Review. |
| 1.8.0 | 2026-10-29 | Agent (magic.spec) | [MODIFIED] BR-7: `:` resource steps in `set_node_properties` and `get_node_properties`, shared resources refused, the optional `properties` list of the read. Source: pull request 68. Stable → RFC → Stable after Post-Update Review. |
| 1.9.0 | 2026-10-29 | Agent (magic.spec) | [ADDED] the `close_editor` command: the unsaved check, the `discard` option, the process id in the answer and the quit after the reply. |
| 1.10.0 | 2026-10-31 | Agent (magic.spec) | [ADDED] BR-12: edits Godot would not save (inside an instance without editable children) are refused, or `make_editable` turns Editable Children on in the same action; removing a node an instance brings is refused. |
| 1.11.0 | 2026-11-02 | Agent (magic.spec) | Reality sync after ventilation. [ADDED] BR-13 (derived port and legacy listener, pull request 75), §5.4 (shader, import and file commands, pull requests 91, 100, 101, 60), the handler notes of `script_tab`, the InputMap commands (58), the relay and `open_scene` (94), four files and their references, the open gap of the settings command against CA-4. [MODIFIED] BR-2 (token for the legacy port), BR-7 (read-back refusal, pull request 88), BR-11 (more commands confine paths), `resave_resources` reloads loaded resources (87). Stable → RFC → Stable after Post-Update Review. |
| 1.11.1 | 2026-11-02 | Agent (magic.run) | [MODIFIED] The `set_project_setting` note describes the conversion as built and the open gap against CA-4 is closed: the editor path converts the text forms the file fallback converts. Source: phase 11. No other requirement changed. |
| 1.12.0 | 2026-11-02 | Agent (magic.spec) | [ADDED] `addon_version` in the `get_project_info` handler note: the `version` of `plugin.cfg` read when the bridge starts, the version the editor runs (TL-14). Source: pull request 102. Stable → RFC → Stable after Post-Update Review. |
| 1.13.0 | 2026-11-04 | Agent (magic.spec) | [ADDED] The startup gate of the bridge; [MODIFIED] the deletion note: written and used references. Source: pull requests 115 and 113. Stable → RFC → Stable after Post-Update Review. |
| 1.13.1 | 2026-11-05 | Agent (magic.spec) | Removed the `[ADDED]` and `[MODIFIED]` markers from the body: the history rows carry what changed. No requirement changed. |
| 1.14.0 | 2026-11-19 | Agent (magic.spec) | [ADDED] `core/property_values.gd`: the value conversion of the editor bridge, now shared with the server's headless runner, and the `set_resource_properties` command. Source: pull request 158. Stable → RFC → Stable after Post-Update Review. |
| 1.15.0 | 2026-11-20 | Agent (magic.spec) | Modified for one build serving every supported Godot version: the target is the range `MIN_MINOR` to `TESTED_MINOR` (5 to 8), BR-9 refuses an editor older than `MIN_MINOR` and warns with the tested range for a newer one (was: a warning naming the release to install), the guard convention is against 4.5.0 and `is_importing` is guarded in every build. Source: the single-build change of 2026-11-20. Stable → RFC → Stable after Post-Update Review. |
| 1.16.0 | 2026-11-27 | Agent (magic.spec) | [ADDED] The BR-14 and BR-15 rows, the move commands, the `set_resource_properties` note. [MODIFIED] Parameter validation and error codes, node-reference exports, non-tool script classes in `add_node`, the setting inputs and the addon build in `get_project_info`. Source: pull requests 149, 152, 155 to 157, 189, 190 and 195. Stable → RFC → Stable after Post-Update Review. |
| 1.17.0 | 2026-11-27 | Agent (magic.spec) | [MODIFIED] The move and deletion notes and the BR-11 row: shader tabs are checked and follow a rewritten file, and the move commands confine their paths. Source: pull request 203. Stable → RFC → Stable after Post-Update Review. |
| 1.18.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] The BR-2 row (authenticated peers, events to them only, close on a wrong or missing secret, the peer limit, the private secret folder) and the BR-7 row (no Object or Resource is built from caller text). Source: pull request 208. Stable → RFC → Stable after Post-Update Review. |
| 1.19.0 | 2026-12-23 | Agent (magic.spec) | [ADDED] `editor/node_rename.gd`. [MODIFIED] The rows of BR-5 and BR-7 and the notes on `open_scene`, `get_project_info`, import parameters and deletion. Source: the simulation QA of 2026-12-22. Stable → RFC → Stable after Post-Update Review. |
| 1.20.0 | 2026-12-23 | Agent (magic.spec) | [ADDED] `editor/node_ops.gd` and `editor/resource_ops.gd`. [MODIFIED] The rows of BR-5 and BR-12 and the notes on `create_resource` and `connect_signal`. Source: the maintainer's decisions of 2026-12-23. Stable → RFC → Stable after Post-Update Review. |
