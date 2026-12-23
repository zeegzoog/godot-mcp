# Feature parity

A comparison of this Rust server with the three Godot MCP servers it was measured against.
The Rust column describes `master`, from which every release is made, and which serves
Godot 4.5 to 4.8. The other columns describe the commits named below, so they
can be out of date.

A cell is **implemented** only when the behavior exists in this tree and a test or a
run on a real Godot checked it. **Partial** means the code is in the tree but the
check was narrower than the feature. **Documented-only** means a reference describes
it and this server does not do it. **Unsupported** means it was left out on purpose.

## The four implementations

| | Rust (this repo) | shin2344234/godot-mcp | Coding-Solo/godot-mcp | Vollkorn-Games/godot-mcp |
| --- | --- | --- | --- | --- |
| Path / remote | `github.com/zeegzoog/godot-mcp` | `github.com/shin2344234/godot-mcp` `@shin2344234/godot-mcp` 0.1.2, commit `7116e47` | commit `1209744` | commit `6325306` |
| Runtime | Native binary. No Node.js. | Node.js 22, TypeScript | Node.js, TypeScript | Node.js, TypeScript (fork of Coding-Solo plus a large interactive layer) |
| Godot | One build for every Godot minor from 4.5 to 4.8, each tested by CI. The plugin refuses an older editor (`MIN_MINOR` in `plugin.gd`). | 4.7+ (docs say 4.7.2) | Godot 4 CLI | Godot 4 CLI, same operations script family as Coding-Solo |
| Editor transport | WebSocket on `127.0.0.1`, port derived from the project path, shared token | WebSocket editor bridge | None. Each tool spawns `godot --headless --script` | TCP client to a long-lived Godot process, plus one-shot CLI |
| Game transport | Godot remote debugger (`--remote-debug tcp://127.0.0.1:<port>`), `mcp:` messages. Editor Play is relayed by `EditorDebuggerPlugin` | Same debugger protocol. This is the architecture this server follows | stdout of the CLI process | Custom input receiver script inside the played scene, not `EngineDebugger` |
| Edits | `EditorUndoRedoManager` while the editor is connected. Headless fallback writes `.tscn` / `.tres` / `project.godot` text for a few tools | Undoable editor ops, headless Godot for the rest | CLI script mutates files, no undo | CLI script, undo only where Godot's editor is actually open |

`godot-mcp-js` is shin2344234/godot-mcp. `package.json` name `@shin2344234/godot-mcp`,
`mcpName` `io.github.shin2344234/godot-mcp`, remote `git@github.com:shin2344234/godot-mcp.git`.
It is not a checkout of Coding-Solo or Vollkorn.

## Capability matrix

Columns: Rust, JS (shin2344234), Solo (Coding-Solo), Vollkorn.
Tool names are the MCP names. Solo and Vollkorn do not use a `godot_` prefix.

| Capability | Rust | JS | Solo | Vollkorn | Godot API / transport | Rust decision |
| --- | --- | --- | --- | --- | --- | --- |
| Editor version and project info | implemented `godot_get_version`, `godot_get_project_info` | implemented `godot_status`, `godot_project_info` | implemented `get_godot_version`, `get_project_info`, `list_projects` | same names as Solo | `Engine.get_version_info`, `ProjectSettings` | Keep the existing names |
| Close editor | implemented `godot_close_editor`: quits through the bridge after checking for unsaved scenes and scripts (`discard` to lose them), waits for the process to exit; without a bridge, stops only an editor the server launched, by its PID, with `discard` | missing | missing | missing | `SceneTree.quit()` in the editor, `EditorInterface.get_unsaved_scenes` | New. Never closes an editor of another project |
| Launch editor | implemented `godot_launch_editor` | implemented `godot_editor_launch` (waits for the plugin) | implemented `launch_editor` | implemented `launch_editor` | `godot --editor` | Existing. Does not wait for the bridge |
| Run / stop / status | implemented. `mode: "process"` attaches the debugger; `user_args` (process only) reach the game after `--`, and editor Play and `mode: "auto"` refuse them. `godot_stop_project` stops editor Play and every process run and lists what it stopped; `godot_get_run_status` shows each run's `user_args`, exit code and who ended it | implemented `godot_run_start`, `godot_run_stop` | partial `run_project`, `stop_project` (process kill, no live protocol) | partial, same plus interactive session | `--remote-debug`, `EditorInterface.play_*` | Reuse `CliRunner` only for validate/launch. Games go through `GameHub` |
| Run logs, errors, stacks | partial `godot_run_output`. Debugger `error` frames and stdout/stderr; `debugger_errors` groups every debugger `error` frame (engine warnings, analyzer warnings) for process runs and editor Play. Verified the probe's `push_error` text, analyzer warnings, early engine errors and grouped counts | implemented `godot_run_output` | partial `get_debug_output` (stdout) | partial `get_debug_output`, `get_runtime_errors` | `DebuggerMarshalls::OutputError` | JS layout. Errors do not pause the game unless `break_on_errors` |
| Live scene tree | implemented `godot_game_tree`. Verified on a headless process run | implemented | unsupported | partial `find_nodes`, `game_state` via the input-receiver script | `EngineDebugger` `mcp:request` | JS runtime, not Vollkorn's receiver |
| Live properties read | implemented `godot_game_get`. Verified script vars after input. `/` reads a Dictionary key or an Object property with the same resolver as a property wait. A requested private name is returned inside a resource path; a `/` path refuses it. A requested `script` is omitted. `:` steps through a Resource; a non-resource is an error that names `/` | implemented | unsupported | partial `get_node_properties` is the editor/CLI scene, `game_state` is runtime | `Node.get` | Same |
| Live property write | partial `godot_game_set`. `/` writes an Object field or a Dictionary key and an unknown name is an error; the value is read back. Refuses `script` and `_` names, including a segment of a resource path, and a Node in the middle of a `/` path. A `:` steps through a Resource (`material:shader_parameter/caustics`, verified headless). Not saved | implemented `godot_game_edit` op `set` | unsupported | partial `set_property` | `Node.set` and `Resource.set`. Not saved | No eval. No method calls. A path cannot walk from one node to another |
| Live method call | implemented `godot_game_call`. Caller must pass `permit`. Denylist: quit, set_script, call, callv, call_deferred, call_thread_safe, call_deferred_thread_group, call_group, call_group_flags, propagate_call, rpc, rpc_id, rpc_config, set, set_deferred, set_thread_safe, set_deferred_thread_group, set_indexed, emit_signal, notification, propagate_notification, notify_thread_safe, notify_deferred_thread_group, free, queue_free, replace_by, create_instance, and any name that starts with `_`. The game also refuses any other engine method with a `method`, `property`, `property_path` or `what` argument unless it only reads (`get…`, `has_…`, `property_…`), `set_meta` and `remove_meta` on a name that starts with `_`, and the runtime's own node. A JSON string is passed as a `StringName` or a `NodePath` where the method asks for one. Verified `poke` returned 4 | implemented inside `godot_game_edit`. `godot_game_eval` is opt-in | unsupported | partial `call_method`, `evaluate_expression` (unrestricted) | `Node.callv` | Permit list. No `godot_game_eval` |
| Signals | partial. Editor: `godot_list_signals`, `godot_connect_signal` (CONNECT_PERSIST, undo; the editor e2e test connects, lists, and refuses an unknown signal, a missing method and a second connection), `godot_disconnect_signal` (undo restores the flags and bound values). Runtime: `godot_game_signals`, `godot_game_observe` (connects, waits frames, disconnects). Observe returned without error; a signal fired during the watch window was not asserted | implemented `godot_signal_*` and runtime observe | unsupported | partial `connect_signal`, `subscribe_signals`, `wait_for_signal` | `Node.connect` | Editor connections are undoable. Runtime observation is temporary |
| Snapshot | implemented `godot_game_snapshot`: scene, frame, paused, children, monotonic `scene_generation`, `scene_instance_id`, and the SHA-256 of the root script source loaded when that instance became current. A reload of the same path changes the generation and the instance id. The hash is not a later disk read | implemented as part of tree/time | unsupported | partial `game_state` | `SceneTree` plus `HashingContext` of `script.source_code` | The basis is `loaded_source_at_scene_enter` or `unavailable` |
| Keyboard, mouse, touch, gamepad, wait | implemented `godot_game_input`. Verified on a headless process run: key `A`, left click, touch, joy button A, left stick X, one-frame wait, `click`, mouse and touch `swipe`, `path`, `circle`, `click_node` on a Button and a Node2D. More than 20 steps return `ok_count` and `failed` unless `verbose` is true. A failing step releases what is held. The OS cursor stays put unless `warp_mouse` is set. Pointer coordinates are the root viewport's visible rectangle; a touch is multiplied by the content-scale transform before `parse_input_event`, so the game sees the given pixel. With `emulate_mouse_from_touch` on, the engine emits the emulated mouse event first at that same position (`emulate_mouse: false` restores the previous value). Events hit the game's `_input`, not the editor | implemented, richer (actions, drag, click-on-node) | unsupported | implemented `send_key`, `send_mouse_*`, `send_joypad_*`, `send_input` through `input_receiver.gd` | `Input.parse_input_event` + `Input.flush_buffered_events` inside the game | JS path. Vollkorn's receiver never sees the editor's input map the same way and is easier to leave stuck |
| Release stuck input | implemented `godot_game_input_release`. Verified held counts return to 0. The runtime also releases on `_exit_tree` | implemented (release steps; recording layer is separate) | unsupported | partial; no single release-all in the tool list | same `Input` events with `pressed = false`, axes to 0 | Required. No tool leaves a button down without a matching release path |
| Physics step | implemented `godot_game_physics`. `hold` stops a game at the start of a physics tick; while held, `step` runs an exact number of ticks (or until a condition holds, read like a `godot_game_wait` property wait), input is applied by tick, and `resume` lets the game run. A game started with `godot_run_project` `held: true` is exact (`deterministic` in the answers). Without a hold, `step` advances N engine physics iterations at the normal physics delta (`max_physics_steps_per_frame = 1` while it runs), then pauses; `resume` continues. The setting is restored, including when the step fails or the runtime exits mid-step. Does not call node `_physics_process`. Idle `_process`, `PROCESS_MODE_ALWAYS`, custom threads and GPU compute are outside the step, and the result says so. Not a determinism guarantee | implemented inside `godot_game_time` | unsupported | partial `pause_game` sets `SceneTree.paused` | `Engine.get_physics_frames` after the main loop's own physics iteration | `SceneTree._physics_process` is not callable from GDScript. The engine frame counter still moves while paused |
| Frame wait | implemented `godot_game_wait` and a `wait` input step: frames or game seconds, a node to exist, or a signal, with a timeout in frames or game seconds; `time_scale` 0 to 8, restored when the game exits. Also a public property (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `exists`, nested Dictionary or Object, no method calls) and a newer `scene_generation` | implemented `godot_game_time` (also pause, speed, physics ticks, wait for node/signal) | unsupported | partial `wait_for_node`, `wait_for_signal` | `_process` on the autoload (`PROCESS_MODE_ALWAYS`) | No eval. Private names, `script`, and Array indexing are refused. A signal wait is not combined with a property |
| Game screenshot | implemented `godot_game_screenshot`. PNG magic, IHDR size, and non-empty buffer required before an MCP image. The text names the `godot_game_input` viewport size and the scale from returned image pixels to that space (per frame for a sheet; a different viewport is named). Headless returns an error and no image (verified). A windowed capture returns a PNG, a sheet of up to 8 frames, and a count and rectangle of changed pixels against the previous capture of the same size (`windowed_screenshot_returns_a_sheet_and_a_diff`). Named baselines (`save_baseline` / `baseline`) compare the returned image, with an `roi` in that image's pixels and a per-channel `tolerance`. At most 8 images, each at most 512×512. `exact` is true only when every pixel in the region was visited. The text names the engine's drawn-frame count and process frame; when the window drew no new frame within 4 process frames (covered or minimized on macOS, where the engine draws nothing) the capture draws one frame of the rendering server itself with `RenderingServer.force_draw` without presenting it, reads that, and says `path forced_draw` (`render.path`, `render.forced_frames`; `windowed_screenshot_draws_a_window_that_stopped_drawing`, `windowed_screenshot_captures_a_minimized_window`). A held game whose window did not draw the held tick is drawn the same way (`held_windowed_game_captures_the_last_drawn_frame`). STALE remains only for a frame the forced draw could not produce; low-processor mode is not checked Longer motion is `godot_game_record`: up to 240 PNG files on disk (not base64), optional gif/mp4 when ffmpeg is on PATH | implemented, including editor viewports and image diff | unsupported | implemented `game_screenshot`, `capture_screenshot` (writes a file) | `Viewport.get_texture().get_image().save_png` | Image content only for real PNG bytes. A baseline is not a file. A recording is files, and the reply does not embed them |
| Editor screenshot | partial `godot_capture_viewport` (pre-existing). Needs a window | `godot_game_screenshot` can target the editor view | unsupported | `capture_screenshot` | editor viewport | Left as the existing tool |
| Breakpoints, pause, step, stack, variables | partial. Process runs only. Verified pause (`reason: pause`, no script stack, which matches `core:break`) and a line breakpoint whose stack contained `_process`. Step into/over/out and variable decode are implemented (`src/godot/debug_ctl.rs`) and not driven by the e2e | implemented `godot_debug_*`, plus evaluate | unsupported | unsupported as a real debugger. `pause_game` sets `SceneTree.paused` | `core:breakpoint`, `core:break`, `step`/`next`/`out`/`continue`, `get_stack_dump`, `get_stack_frame_vars` | Client of Godot's debugger. Editor Play stays on the editor's debugger; the relay does not receive `debug_enter` |
| GDScript LSP | partial. `godot_code_diagnostics` and `godot_code_symbols` verified against a real script (headless `--lsp-port`; the same script is queried repeatedly). `godot_validate_script` returns those diagnostics when the language server is already running, and otherwise says the headless check did not look at warnings. Definition and references are checked against a real script too, positions counted from 1 (`code_tools_answer_positions_counted_from_one`). Complete is implemented (`src/lsp/`) and not in the e2e | implemented `godot_code_diagnostics`, `godot_code_symbols`, `godot_code_lookup`, `godot_code_rename` | unsupported | unsupported | Godot's GDScript language server, TCP, `Content-Length` only | Client. No language server of our own. Rename is not ported |
| Create / open / save scene | implemented. `godot_create_scene` (editor pack, or text if the editor is closed; both refuse to replace a scene, and both paths are tested). `godot_open_scene` reloads an already-open scene when the file bytes differ (editor e2e: node `Before` replaced by `FromDisk`). `godot_save_scene` pre-existing. Absolute paths inside the project are accepted; on macOS `/var` and `/private/var` are treated as the same directory | implemented, plus inherit, save-as, close, batch | implemented `create_scene`, `save_scene` via CLI | implemented, plus more node ops | `PackedScene.pack`, `EditorInterface.reload_scene_from_path` | Reload compares a content hash, not mtime, so a same-second edit counts. Unsaved editor changes, made by hand or by a tool, need `discard: true` |
| Nodes add / remove / properties | implemented (pre-existing), undoable | implemented, plus rename, reparent, duplicate, instance, groups | partial `add_node` | implemented, plus those extras | `EditorUndoRedoManager` | Kept. `godot_set_node_properties` with `name` renames, and the paths that lead to the node follow. `godot_reparent_node` moves a node (paths follow, the place in the world is kept) and `godot_duplicate_node` copies one; both are one undo step |
| Script attach | implemented `godot_attach_script` (undoable in the editor; the editor e2e test attaches, detaches, and refuses a missing script. Without the editor it changes a text `.tscn` named by `scene_path`, tested in `tools_test.rs`) | implemented `godot_script_attach` | unsupported | implemented `attach_script` | `Node.script` via undo | Text fallback for nodes a `.tscn` declares. Creating the file stays `godot_create_script` |
| Script read / edit | implemented `godot_read_script` and `godot_edit_script`. Verified in the editor e2e test on a real editor: the unsaved editor text is read, one fragment is replaced as one undo step and saved, a stale label, zero and several matches and unsaved typing are refused, a running tool script gets the new code. Without an editor the file is changed through a temporary file (host tests: line endings, byte order mark, refusals) | not compared | not compared | not compared | `ScriptEditor` code editor, `ResourceSaver` | Fragment replacement only, refused over unsaved editor changes. No full-file overwrite |
| Resources | partial `godot_create_resource` (editor `ResourceSaver`, or a text `.tres` if the editor is closed or the class is a script's `class_name`). Never replaces an existing file. `godot_resave_resources` reimports. No property editor for an existing `.tres` | implemented read/create/set/deps | unsupported | implemented `create_resource` | `ClassDB.instantiate` + `ResourceSaver` | Class must extend `Resource` and not be virtual or abstract |
| Import | implemented `godot_get_import_params` and `godot_set_import_params` (the `[params]` of a `.import` sidecar and the importer, as the Import dock stores them, for one file or for every file `paths` or a pattern names, with one reimport: through the editor's file system, or Godot's `ConfigFile` plus a headless reimport; checked on a real editor and a real engine), and `godot_resave_resources` (reimport). `godot_run_project` reimports a source newer than its `.godot/imported` cache when the editor has the project open, and otherwise warns and names `godot_resave_resources` | implemented `godot_import_get`, `godot_import_set` | unsupported | partial asset search/install | `EditorFileSystem.reimport_files` | Import options are changed through `godot_set_import_params` |
| Project settings | partial `godot_get_project_settings`, `godot_set_project_setting`. Editor uses `ProjectSettings.save`. Offline path rewrites `project.godot` (tested: escaping, the key check, that a setting keeps its type, and that a new entry keeps the section layout). The type of a setting not stored yet comes from the editor, or without one from the engine, asked headless; with and without the editor a Color takes an HTML color or a name, a Dictionary or an Array a JSON object or array (`importer_defaults/<importer>` is a Dictionary), other types their `project.godot` text. A value stored over several lines, as Godot writes a Dictionary, is replaced whole. A value of another type than the setting is refused. `value_text` takes a value as `project.godot` stores it (a Dictionary holding a Vector4 for `shader_globals/<name>`), parsed with `str_to_var` and built-in constructors only; `replace_type` lets a setting the engine does not define change type, and `remove` removes a setting (tested with and without the editor). Input map: `godot_get_input_map` and `godot_edit_input_action` (editor only, one undo step, saved with `ProjectSettings.save`; the editor e2e test adds key, mouse and joypad events, refuses a missing event and an unknown key, undoes, creates and deletes). Autoloads are not tools | implemented, plus input map, autoloads, plugins | unsupported | implemented `edit_project_settings`, `manage_autoloads` | `ProjectSettings` | One key at a time |
| Delete files | implemented `godot_delete_file`. With the editor: tabs closed, cached copy detached, `EditorFileSystem.update_file`, the dock's `file_removed`, system trash by default. Without it: deleted on disk, `rescan_needed`. Companions `.uid`, `.import`, `.godot/imported` data and `.md5`. References by `res://` path, `uid://` or the script's `class_name` in text files (the editor also asks `.scn`/`.res` for their dependencies) refuse the call unless `force`; all or nothing. A reference from a `.gd` script that only writes the file (`ResourceSaver.save`, `FileAccess.open` for writing, `DirAccess` removal, `Image.save_png`, through constants and variables) is `written` and does not refuse it; any other is `used` (`tests/script-reference-vectors.json`). Verified by `files_are_deleted_on_disk_with_their_companions_unless_still_referenced`, `a_file_only_written_by_a_generator_script_is_deleted_without_force`, `the_addon_classifies_script_references_like_the_server` and the editor e2e `files_are_deleted_through_the_editor_with_companions_and_tabs`. Move and rename: implemented `godot_move_file` (see the next row) | implemented files tools | unsupported | partial | `OS.move_to_trash`, `EditorFileSystem.update_file` | References by a path built at run time are not found |
| Move and rename files | implemented `godot_move_file`: files and whole folders with their `.uid` and `.import` files; the imported data in `.godot/imported` is renamed to the name Godot derives from the new path, so nothing is imported again. Every `res://` mention of an old path in text files is rewritten in one left-to-right pass (a whole path, or every path under a moved folder); `uid://` references need nothing. With the editor: unsaved scene and script tabs refuse the move; afterwards `ResourceUID.set_id`, `Resource.take_over_path`, the open scene roots' `scene_file_path` (then a reload), `ProjectSettings` in memory, binary `.scn`/`.res` loaded and saved again, the dock's `files_moved`/`folder_moved`, a scan. Without it: `.godot/uid_cache.bin` and `global_script_class_cache.cfg` updated, binary files that still name an old path listed, `rescan_needed`. A destination name `String.is_valid_filename()` refuses, or one with a control character, is refused before anything moves, so no quote or line break reaches a rewritten text file. Verified by `files_and_folders_are_moved_on_disk_with_their_references_rewritten`, `a_destination_name_godot_cannot_store_is_refused`, the editor e2e `files_and_folders_are_moved_through_the_editor_with_references_and_tabs` and `the_editor_refuses_the_destination_names_the_server_refuses` | implemented files tools | unsupported | partial | `EditorFileSystem`, `ResourceUID`, `ResourceSaver` | Relative paths (`preload("x.gd")`) and paths built at run time are not rewritten; without the editor binary `.scn`/`.res` keep the old path (they load through the uid) |
| UID rewrite, sprite, mesh library | unsupported | files tools cover moves; uid is implicit | implemented `get_uid`, `update_project_uids`, `load_sprite`, `export_mesh_library` | same plus tile helpers | CLI | Not the reliable path for an AI loop. Left unsupported |
| Export | implemented `godot_list_export_presets`, `godot_set_export_preset`, `godot_export_project`, `godot_run_pack`. Presets are read and written by Godot's `ConfigFile` in a throw-away project (no project code runs), refused while the editor has the project open. Exports run `godot --headless --import`, then `--export-pack` / `--export-release` / `--export-debug`, with a bounded log, the exit code and the output size. Verified by `tests/export_e2e_test.rs` (a preset created, changed and used for a `.pck`; a `resources` filter with `export_files` that leaves unlisted files out of the pack; a trimmed pack run with `godot --main-pack` names the file the game loads by a built path; a release with an unusable template is an error) and the stand-in engine tests in `tests/tools_test.rs` | not compared | unsupported | not compared | `ConfigFile`, `godot --export-*`, `godot --main-pack` | Output inside the project only. `godot_path` exports with another editor executable (a custom engine build). No patch export, no preset deletion or rename. Option names are not checked against the platform; `new_options` lists the names that were new |
| Animation, tilemap, navigation, audio, visual shader, class reference, GUT/GdUnit4 | unsupported | implemented as their own groups | unsupported | partial: animation, tiles, `run_tests`, asset install | various editor APIs | Documented-only. Porting them as one-shot CLI scripts would skip undo and the debugger. Add them on the editor bridge when a workflow needs them |
| Unrestricted eval | unsupported | `godot_game_eval` only with `--allow-eval` | unsupported | `evaluate_expression`, `execute_script` | `Expression` / `GDScript` | Not implemented |

## Capabilities added after the comparison

The tools below were added after the other columns were measured, so this table does not compare them. A row is **implemented** under the same rule as above.

| Capability | Rust |
| --- | --- |
| Shaders | implemented `godot_create_shader`, `godot_read_shader`, `godot_edit_shader` (the script tools' rules for `.gdshader` and `.gdshaderinc`, through the shader editor when it is open) and `godot_validate_shader` (Godot's own shader compiler, headless) |
| InputMap actions | implemented `godot_get_input_map` and `godot_edit_input_action` (one undo step, saved to `project.godot`; editor only) |
| New project | implemented `godot_create_project`: a minimal Godot 4 project without an engine or editor; never replaces `project.godot` |
| Update the addon | implemented `godot_update_addon`: installs the addon built into the server, optionally restarting the editor |
| Project adapter | implemented `godot_game_state` and `godot_game_command`: the game's own states and commands, registered by one adapter script the project names (`godot_mcp/adapter`), in a managed run, in editor Play and in a held game |
| Scenario | implemented `godot_game_scenario`: one input sequence in a held game with a known number of ticks per step ([game-checks.md](game-checks.md)) |
| Scripts in a running game | implemented `godot_game_run_script`: one function of a project `.gd` file run inside the running game against the live scene, with awaits, its value and its output, compiled again on each call, in a managed run, in editor Play and in a held game |
| Probing the level | implemented `godot_game_probe`: raycasts and ground-height grids in the game's 3D physics world without moving a node, and an aimed `godot_game_screenshot` |
| Asset review | implemented `godot_review_assets`: scenes rendered together in one picture with their bounds and rendering cost, in a temporary Godot process (needs a window) |
| World map | implemented `godot_world_map`: a top-down map of a world split into many scene files, with the scenes that lack collision or geometry named (needs a window) |

## Source map (Rust)

| Area | Files |
| --- | --- |
| Tool catalog and handlers | `src/tools.rs`, `src/tools/game.rs`, `src/tools/game/*.rs`, `src/tools/code.rs`, `src/tools/authoring.rs`, `src/tools/scripts.rs`, `src/tools/files.rs`, `src/tools/run.rs`, `src/tools/headless.rs`, `src/tools/project.rs`, `src/tools/scenario.rs`, `src/tools/export.rs`, `src/tools/shaders.rs`, `src/tools/import_params.rs`, `src/tools/input_map.rs`, `src/tools/addon_update.rs`, `src/tools/review.rs`, `src/tools/world_map.rs`, `src/tools/main_loop.rs`, `src/tools/exit_leaks.rs`, `src/tools/reference_kind.rs` |
| Remote debugger session, variant codec | `src/godot/debug_session.rs`, `src/godot/variant.rs` |
| Binary resources, resource audit, import cache, uid cache | `src/godot/binary_resource.rs`, `src/godot/resource_audit.rs`, `src/godot/imports.rs`, `src/godot/uid_cache.rs` |
| Breakpoints, pause, step, stack | `src/godot/debug_ctl.rs` |
| Process runs, `override.cfg` autoload, logs | `src/godot/runs.rs` |
| GDScript LSP client | `src/lsp/client.rs`, `src/lsp/framing.rs` |
| Editor bridge commands, stale-scene reload, file deletion | `addons/godot_mcp/bridge_server.gd`, `addons/godot_mcp/editor/file_ops.gd` |
| In-game runtime | `addons/godot_mcp/runtime/mcp_runtime.gd`, `addons/godot_mcp/runtime/ops/rt_*.gd` |
| Editor Play relay | `addons/godot_mcp/editor/game_relay.gd`, `addons/godot_mcp/core/runtime_override.gd` |
| Behavior tests | `src/godot/variant.rs`, `src/godot/debug_session.rs`, `src/lsp/framing.rs`, `src/tools/game.rs`, `src/tools/game/*.rs`, `src/tools/authoring.rs`, `tests/tools_test.rs`, `tests/runtime_e2e_test.rs`, `tests/editor_e2e_test.rs`, `tests/addon_export_test.rs`, `tests/export_e2e_test.rs`, `tests/scenario_e2e_test.rs` |

## Errors and limits

- A disconnected editor is `BridgeUnavailable`. Scene create, resource create, and project
  settings then use the text fallback. Attach, signals, and live editor tools return the
  bridge error and say how to launch the editor.
- A game that ends fails the runtime call waiting for it within a moment, and every later one,
  with the run's id, exit code or signal, who ended it and the last stderr lines; it does not
  point at the editor bridge. A timeout ends no run: the answer says whether the function was
  ended and that the game is still alive. `godot_stop_project` and dropping the server kill
  the child and restore `override.cfg`. The autoload is injected only through `override.cfg`,
  never `project.godot`. Runs of one project share that file, from this server or another one
  on the same machine: each holds a lease in `.godot/godot_mcp/override-leases/` while it runs,
  and only the last run to end gives the person's own file back, so a run that ends never
  removes the autoload under a game that is still starting. A stale marker or lease from a
  crash is removed on the next run.
- Script errors are logged and, by default, do not freeze the game
  (`core:set_ignore_error_breaks`). `break_on_errors: true` on `godot_run_project` keeps
  Godot's default stop.
- `scene:runtime_node_select_set_type 0` is sent on connect so SceneDebugger's default
  2D node-select mode does not swallow injected input after a pause.
- Screenshots: headless display server, empty viewport, or a buffer that is not a PNG with
  a non-zero IHDR is an error. No placeholder image is returned.
- Input: unknown key, button, axis, or phase is `BAD_PARAMS` before anything is held.
  `godot_game_input_release` releases keys, mouse buttons, joy buttons, axes, and touches
  this server still holds.
- Debugger stepping works on process runs this server launched. Editor Play uses Godot's
  own debugger; the plugin only relays `mcp:*`.
- LSP frames are `Content-Length` only. Godot rejects a `Content-Type` header.
- The plugin requires Godot 4.5 or newer (`MIN_MINOR` in `plugin.gd`) and is tested with
  every minor version up to `TESTED_MINOR` (`.github/godot-version` and the CI matrix).
- `get_method_argument_type` is not a Node method in 4.7. Argument types come from
  `get_method_list()`.

## Tests

Unit and integration tests need no Godot: variant round trip, framed packets split across
reads, an oversized packet rejected, the debugger session's start-up messages, LSP framing
with no `Content-Type`, tool schema validation, `godot_game_call` refusing a method that is
not permitted and refusing `quit`, the PNG dimension check, and the text fallbacks of the
authoring tools (a scene, a resource, and project settings, including what they refuse).

The tests that need a real Godot are ignored by default. Run them with `GODOT_PATH` set to the
build named in `.github/godot-version` (see CONTRIBUTING.md):

- `runtime_e2e_test`: a process run with a live tree, keyboard, mouse, touch, joypad button
  and axis, a wait step, property readback, a permitted call, signal observation, headless
  screenshot rejection, release-all, gestures (`click`, `swipe`, `click_node`), the time
  scale, waits for a signal, for a missing node, for a property value and for a newer scene
  generation, a failed click releasing a held key, the error log, pause, a line breakpoint
  with its stack, resume, and stop with `override.cfg` restored; a windowed screenshot with a
  frame sheet, a pixel diff and a named baseline (skipped on a Linux machine without a
  display); a windowed recording written as PNG files; a shader parameter read and written
  through a resource path, with the refused writes; held stepping; and the language server on
  a broken script and on a script queried again.
- `editor_e2e_test`: the loopback-only, token-checked bridge; the scene and property tools,
  including the reload of an open scene whose file changed; undo and resource refresh; the
  authoring tools, including reading and editing scripts; and a game tool called right after
  editor Play (skipped on a Linux machine without a display).
- `addon_export_test`: the addon stays out of exported games.
- `export_e2e_test`: export presets created and changed through Godot, a `.pck` export, a failing release export, and import parameters read and changed without the editor.
- `scenario_e2e_test`: a scenario that moves, jumps, pauses and releases input in a held game, a second scenario refused while the first plays, and a resumed game given back its own pause.

No end-to-end test drives: step into/over/out, or language-server completion, definition and
references. `godot_game_signals` is only checked to answer in a held game. A GUT / GdUnit4
runner was not added: it needs those addons in a fixture project, and `godot --headless --check-only` plus
the end-to-end tests already compile the scripts.

## Remaining gaps

- LSP rename, hover, and the offline class reference (`godot_docs_*`).
- Autoload and plugin editors.
- Animation, tilemaps, navigation, audio buses, visual shaders.
- Export patches, deleting or renaming a preset, and checking option names against the platform.
- Scene inherit, batch undo.
- GUT / GdUnit4 runner.
- `godot_game_eval` and any arbitrary-method trampoline. Left unsupported.
