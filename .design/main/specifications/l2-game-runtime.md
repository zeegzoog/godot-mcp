# Game Runtime Channel

**Version:** 1.19.0
**Status:** Stable
**Layer:** implementation
**Implements:** l1-runtime-observability.md

## Overview

How the Rust server and the GDScript addon reach a running game: managed process runs and their debugger session, the temporary in-game component, the editor Play relay, the tools built on them, and the limits that keep them safe.

## Related Specifications

- [l1-runtime-observability.md](l1-runtime-observability.md) - Parent concept.
- [l2-tool-handlers.md](l2-tool-handlers.md) - How the tools are routed.
- [l2-godot-editor-addon.md](l2-godot-editor-addon.md) - The addon this channel adds files to.
- [l1-tool-catalog.md](l1-tool-catalog.md) - TL-6: a managed process run is the one launch the server owns.
- [l2-held-stepping.md](l2-held-stepping.md) - The held mode of the physics step, built on this channel.
- [l2-project-adapter.md](l2-project-adapter.md) - The project adapter's loading and its two methods, built on this channel.

## 1. Motivation

Godot already has a debugger protocol that every editor-launched game speaks. Speaking it from the server gives logs, stack traces, breakpoints and stepping without a debugger of our own; a small component inside the game adds what the protocol does not carry: the live tree, input and pictures.

## 2. Constraints & Assumptions

- Godot connects out to the address in `--remote-debug`, so the server is the listener.
- Messages between server and game use the debugger's own framing: a little-endian length and one Variant. The runtime's own requests ride in `mcp:request` / `mcp:reply` messages as JSON text.
- The managed game's output is read by the server (piped) and kept in a bounded log; it never reaches the server's own standard streams.

## 4. Invariant Compliance

| L1 Invariant | Implementation |
| --- | --- |
| RO-1 Observation does not change the game | Read operations (`game.tree`, `game.get`, `game.signals`, `game.snapshot`, `game.screenshot`, `game.probe`, log reads) mutate nothing; `game.observe` connects to signals for a few frames and disconnects again. `game.set`, `game.call`, input and the time scale are separate calls. |
| RO-2 Bounded output | `Run` keeps at most `MAX_LOGS` (2000) entries, oldest first dropped; a line is read with at most 8000 bytes held and stored with at most 2000 characters, marked ` [truncated]` when it lost text; errors are kept with their stack triples; reads page by sequence number (`since`) and `level`. |
| RO-3 Hints and reasons | `ready_editor_session` and `select` fail with how to start a game; `Run::runtime` looks at the process and the debugger connection every 250 ms while it waits and reads an arrived reply first; when the game is gone it answers `McpError::RunEnded` with `Run::ended_report` (run id, PID, how it ended, the request that got no answer, the last 20 stderr lines), after a short grace for the process to exit and its pipes to drain. `Run::record_end` stores an `Ended` record once, the first writer winning: `ended_by` (`game` or `server`), `ended_at` (seconds since the Unix epoch), `exit_code` (-1 for a process ended by a signal) and `signal`; the watcher records a game that quit by itself, and `kill` checks first whether the process had already exited (then `game`) before it records a stop (`server`). `summary()` reports them with `how_ended` and `last_stderr`; a stop answer lists each run with only `run_id`, `scene`, `exit_code`, `signal`, `ended_by`, `ended_at`, `how_ended`, `last_stderr` (and `movie`), and an ended run's adapter report keeps its configuration and errors but not its commands and states; `GameHub::stop_all` stops every live run and returns their summaries, and `GameHub::ended_runs` and `last_ended` give the runs that ended, newest first. When no live run is left, a game tool without a `run_id` reports the run that ended last instead of the editor bridge (`or_ended_run`), and `godot_run_output` without a `run_id` reads that run. The pipe readers read bytes and decode them lossily, so a line that is not UTF-8 cannot close the read end and kill the game with SIGPIPE. A timeout names what it ended: the game's own timeout ends the function and the answer carries `timeout_ended: function` and `game_running: true`; the server's wait ends nothing, and its error says the run is still alive and was not stopped. A request in `ANSWERED_WHILE_STOPPED` is sent to a stopped game, because the debugger's loop serves it; any other is refused after `STOP_GRACE` (1 s), and a call that itself stops at a script error ends its wait after the same time (`a_silent_game_is_described_by_what_it_is_doing`). `rt_live.gd` counts a call's arguments first and reads the errors the engine logged during it (`a_game_call_that_did_not_run_or_raised_is_an_error`); `game.get` puts an unknown name in `property_errors` and leaves out the engine's own groups. |
| RO-4 The component never ships | `ensure_runtime` uses the project's own addon when it has every runtime file; otherwise it writes a private copy under `.godot/godot_mcp/run-<id>/` (not scanned by the editor, ignored by version control) and never touches the project's `addons` folder; copies older than a day (a crashed run's) are swept. `inject_override` writes `res://override.cfg` with a marker line, and `restore_override` removes the run's private copy and the folders it emptied on exit, on drop and, after a crash, on the next run. Every run of a project, from this server or another one on the same machine, shares that one file: each holds a lease (`.godot/godot_mcp/override-leases/run-<id>`, which names its server's process id) while it may need the file, changes to the file are serialized between servers by a lock file (`.godot/godot_mcp/override.lock`, stale after 10 s, skipped after 3 s of waiting so a run is never stuck), and when a run ends while others still hold a lease, its private copy is removed and, if `override.cfg` is ours and its autoload script no longer exists, the file is pointed at the runtime of the newest live run (its private copy, found from the lease name `run-<id>`, or the project's addon when that has every runtime file) with the user's settings kept from the backup, so the autoload never dangles under a game that is still running; a lease whose run has no runtime does not keep the file; only the last live lease puts the user's file back (from the backup the first run took, so a run never backs up another run's injected file) or removes ours when there was none. A lease whose server process is gone is dropped, so a crash cannot keep the autoload, and a marker file left by a crash is replaced on the next run. A run that ends therefore never removes the autoload under a game that is still starting. The runtime does nothing unless `EngineDebugger.is_active()`. `export_plugin.gd` excludes the whole addon folder from exports. |
| RO-5 Local access | `DebugSession::listen` binds `127.0.0.1` on a free port, accepts one connection and stops listening. |
| RO-6 No caller code | `game_call` requires `permit` to name the method and rejects, by name, `quit`, `set_script`, `call`, `callv`, `call_deferred`, `call_group`, `call_group_flags`, `propagate_call`, `rpc`, `rpc_id`, `set`, `set_deferred`, `set_indexed`, `emit_signal`, `notification`, `propagate_notification`, `free`, `queue_free`, `replace_by`, `rpc_config` and `create_instance`, with the thread-safe and thread-group variants of the by-name methods (`call_thread_safe`, `set_thread_safe`, `set_deferred_thread_group`, `notify_thread_safe`, …); the runtime also refuses, by signature, any other engine method that names a method, a property or a notification to act on unless it only reads (`get*`, `has_*`, `property_*`), so a method a later Godot adds is covered, and `set_meta` and `remove_meta` stay allowed except on names that start with `_`; `game.set` and `game.call` refuse the runtime's own node, since a write or call there could stop it answering; a wrongly typed runtime parameter or input step field is answered with `BAD_PARAMS` and a request with malformed JSON is answered when its id can be read; changing the tree by adding, removing or reparenting a node stays allowed, because it changes only the running game (RO-1); the runtime repeats that list (`rt_live.gd`), and one test per name keeps the two lists equal and the list effective. Before the call the runtime reads the method's declared argument types and converts a JSON string to `StringName` or `NodePath` where the method asks for it; any other mismatch stays `BAD_PARAMS`; `game.set` refuses `script`, names starting with `_`, a `:` step that is not a Resource, and a `/` step into another Node; the runtime has no evaluator. |
| RO-7 Held input released | `rt_input.gd` remembers every press, including an Input Map action and a touch (also one dragged by `move`); `input.release_all`, a failing step and `_exit_tree` release them all. |
| RO-8 Real pictures | `screenshot` checks the PNG magic and the IHDR size before returning an image; a headless game returns an error; the runtime compares a capture with the previous one only when both have the same size: it compares the buffers and rows natively, counts every pixel of the differing rows while they hold at most 65 536, else samples a grid (`exact: false`), and, when a sample at zero tolerance misses a change, answers the number of differing rows as a lower bound (still `exact: false`). The runtime answers a reply larger than the debugger's 8 MiB message buffer with an error that names its size. |
| RO-9 Bounded waits | A runtime call has 20 s on the server; a wait in game seconds is at most 60, gives up after 120 real seconds and is waited for 135 s by the server; a physics step waits in time (2 s plus four times the ticks' own duration, at most 15 s); debugger waits are capped at `MAX_WAIT_SECONDS` (300 s); frame waits are capped at 600 frames, a swipe at 60, a sheet at 8 frames with at most 240 process frames between them; a wait for a node or signal has a frame timeout and reports when it ran out. |
| RO-10 Debugging only where the server is the debugger | `debug_ctl.rs` talks only to a `Run`'s own session; editor Play is reached through `game_relay.gd`, which forwards `mcp:*` messages and leaves every other prefix to the editor's debugger. `src/tools/game/debug.rs` reads the script to warn about a line that cannot stop (`a_run_started_with_a_breakpoint_that_cannot_stop_it_says_so`). |
| RO-11 Delivered or warned | Pointer events go through `Input.parse_input_event` as for every step. `rt_input.gd` `_done` adds `warning` to the result of a `mouse_button`, `mouse_move`, `touch` or `swipe` step (a `click` and a `click_node` are mouse buttons by then) whose point, or either end of a swipe, lies outside `root.get_visible_rect()`; the text names the point and the viewport size and, for a game without a window, the 64 × 64 fact. A step that cannot be delivered answers `UNSUPPORTED`. |
| RO-12 No stall | The output lines are a fixed ring in the runtime that shares each scene stamp by reference; recorded frames are saved by worker-thread tasks and answered when all are written; the comparison above works row by row. |
| RO-13 Errors tab list | `src/godot/error_tab.rs` reads the Errors list from the server's own debugger connection for a process run; for editor Play `game_relay.gd` listens to the debugger's `debug_data` signal (it checks `has_signal` and warns when it is missing) and serves the grouped list through the `game_errors` command, keeping it after the game ended. `godot_run_output` returns it as `debugger_errors`: each entry has `level`, `text` (an analyzer warning reads `NAME: message`), `file`, `line`, `function` and `stack`; entries with the same level, text, file and line are one group with a `count`, `error_count` and `warning_count` count every single one, at most 200 groups come back oldest first with `omitted_groups` and `ungrouped` for the rest, and with `since` above 0 only the counts come back. An addon older than the server makes `debugger_errors.unavailable` say to run `godot_update_addon`. | `run_output_lists_what_the_debugger_errors_tab_counts`; `editor_play_output_lists_what_the_debugger_errors_tab_counts`; `run_output_answers_the_editors_kept_debugger_errors_after_its_game_ended` |

## 5. Detailed Design

### 5.1 Files

```plaintext
src/
├── godot/
│   ├── runs.rs           GameHub, Run: start, stop, status, logs, override and runtime files
│   ├── debug_session.rs  loopback listener, framing, message queue
│   ├── debug_ctl.rs      breakpoints, pause, continue, step, stack, frame variables
│   └── variant.rs        encode and decode of Godot's binary Variant (bounded)
└── tools/game.rs         routing and the log and method-call tools of the godot_run_output, godot_game_* and godot_debug_* tools
    tools/game/           catalog.rs (definitions), input.rs, screenshot.rs, record.rs, debug.rs, session.rs (a managed run or the editor's Play session, and the waits)
addons/godot_mcp/
├── core/runtime_override.gd   override.cfg for editor Play, restored afterwards
├── editor/game_relay.gd       EditorDebuggerPlugin relaying mcp:* messages
└── runtime/
    ├── mcp_runtime.gd         autoload: registers the "mcp" capture, sends hello, dispatches requests
    └── ops/rt_*.gd            rt_result (result helpers), rt_live (live tree and properties), rt_input (input and gestures), rt_view (pictures), rt_record (frame series saved as PNG files for godot_game_record), rt_output (output), rt_script (running a function of a project script), rt_hold, rt_registry, rt_project, rt_probe (raycasts for godot_game_probe)
```

### 5.2 Managed Process Run

1. `start` picks the runtime source (the addon, or a private copy under `.godot/`), writes the override, binds the debugger listener, and spawns Godot with `--path`, `--remote-debug tcp://127.0.0.1:<port>`, optional `--scene` and `--breakpoints`, in its own process group, with the server's stdin closed and output piped.
2. The game connects; the runtime sends `mcp:hello` when its main scene is ready; calls wait for it.
3. A watcher task records the exit code; `stop`, a drop of the hub or the end of the process ends the run's lease on the override, restores it when no other run holds a lease, and removes the private copy.
4. At most eight runs are kept; finished ones are dropped first.

Replies: `replies.rs` keeps one waiting slot per request id (the same router serves editor Play, keyed by session and id). The reader parses an `mcp:reply` once, through `godot/json_text.rs`, and moves it to its caller; a reply nobody waits for is dropped. Other debugger messages are shared, not copied. A packet that is too large or cannot be decoded is logged and skipped, and the session goes on. An `mcp:hello` whose `protocol` is not `RUNTIME_PROTOCOL` (1) makes game tools fail with how to update; a hello without a number is accepted. Waiting for the override lock of another server yields the async worker.

### 5.3 Editor Play

`plugin.gd` writes the override through `runtime_override.gd` before Play unless the project setting `godot_mcp/runtime_on_play` is `false`, and `game_relay.gd` carries `mcp:*` messages between the played game and the bridge. A game tool called right after Play waits for the newest session to say hello before sending anything (`ready_editor_session`), so input is never sent to a game that has not registered yet.

### 5.4 Runtime Operations

| Method | Tools |
| --- | --- |
| `game.tree`, `game.get`, `game.set`, `game.signals`, `game.observe`, `game.snapshot` | `godot_game_tree`, `godot_game_get`, `godot_game_set`, `godot_game_signals`, `godot_game_observe`, `godot_game_snapshot` |
| `input.run`, `input.release_all`, `input.wait` | `godot_game_input`, `godot_game_input_release`, `godot_game_wait` (a `mouse_button`, `click` or `click_node` step also takes `wheel_up`, `wheel_down`, `wheel_left` and `wheel_right`: one step is one notch, a pressed and then a released `InputEventMouseButton` with factor 1 at the position; a wheel button only taps, so `phase`, `swipe` and `path` refuse it and say how to turn the wheel) |
| `game.physics`, `game.pause`, `game.body` | `godot_game_physics`; `godot_game_scenario` (pause and CharacterBody reads) |
| `game.screenshot` | `godot_game_screenshot` (a window that stopped drawing is drawn by the capture itself without presenting it, and the answer says `path`; with `aim`, optionally `size` or `fov` for the copy only: a temporary camera (its physics interpolation is off, so with `physics/common/physics_interpolation` on it is drawn from the place it was given and not from the origin until the next tick) in a temporary viewport sharing the game's world, drawn twice under Compatibility before the readback; without `up` an aim with `position` or `look_at` takes the direction against the world's gravity, the gravity of the world's physics space or else `physics/3d/default_gravity_vector`, and the answer's `aim` reports `up` and `up_from` (`given`, `gravity` or `default`); a capture whose last frame is nearly one colour, one 16-level colour bucket over at least 98% of a 64 × 64 grid of samples, carries `uniform` (`share`, `colour`, `samples`) and the tool text says so and what to check, so a blank picture is not taken for an answer) |
| `game.probe` | `godot_game_probe` |
| `game.run_script` | `godot_game_run_script` |
| `game.record` | `godot_game_record` |
| `project.state`, `project.command` | `godot_game_state`, `godot_game_command`; see [l2-project-adapter.md](l2-project-adapter.md) |
| output and errors | `godot_run_output` (with `debugger_errors`, RO-13) |
| (debugger commands, not runtime methods) | `godot_debug_breakpoints`, `godot_debug_control`, `godot_debug_state` |

A wait takes `frames`, or `seconds` of game time (the sum of process deltas, so the time scale counts and a paused tree adds nothing), which is also the timeout of a conditional wait; it is refused with a zero time scale, and a runtime that ignores it is reported with the addon update. An aimed capture with `frames` above 1 is a sheet taken from the temporary camera while the game runs; a held game refuses the sheet, as every sheet, and takes one aimed picture at a time.

Gestures (`click`, `click_node`, `swipe`, `path`, `circle`) go through `Input.parse_input_event` like every other step; mouse steps leave the operating system's cursor alone unless `warp_mouse` is set. A wait can also read a public property (`property`, `op`, `value`) or wait for a newer `scene_generation`: the read is a plain `get` on public names, never an expression or a method call, with strict types. The runtime stamps every scene instance with a generation, an instance id and the SHA-256 of the root script source Godot had loaded at that moment, and copies the stamp onto each log line when it is written. A screenshot can save the returned image as one of eight named baselines (each at most 512 x 512 pixels) and compare a later one with it, over a region and with a tolerance. `godot_game_physics` lets exactly N physics iterations run with the game's normal physics delta: it allows one iteration per frame while it runs, counts them and pauses the tree after the Nth; the tick rate and the time scale are never changed.

`input.run` plays a `path` step (a `circle` is turned into one by the server) in at most 600 frames, and a held game refuses it as it refuses a swipe. `game.get` reads a `/` path with the resolver of a property wait (get only, private names refused) and a property whose own name has a `/` whole. `godot_run_project` reimports an imported source that is newer than its `.godot/imported` cache through the editor that has the project open, and otherwise names it in the answer.

A property path of `game.get` and `game.set` is a node property followed by resource properties separated by `:`. `game.set` converts a JSON array of numbers to `Vector2i`, `Vector3i`, `Vector4i`, `Rect2i`, `Vector4`, `Quaternion` and `Rect2` (`[x, y, width, height]` for the rects) with the exact item count, as `property_values.gd` builds them in the editor; an integer type takes whole numbers only and a wrong count or a non-number is refused with nothing changed. Text given for a value goes through the copy of `text_builds_no_object` first (RO-6). `:` steps only through a `Resource`, so that form never walks to another node. `/` on `game.set` is the same walk as a read: an Object property or a Dictionary key, get only, and a property whose own name contains `/` (a shader uniform) stays one name. A missing leaf is an error that names the segment, a new Dictionary key is not created, and the written value is read back — a value that did not stick is an error, not success with null. The one exception is the `size` and `position` of a `Window`: its own limits and the window system have the last word on them, so what the window settled on is kept, read again after every write of the call, and the value asked for is listed in `adjusted`. A call locates, converts and type-checks every value before it writes the first, and a refused value or a write the engine does not keep puts back what the call already changed. `Basis`, `Transform3D` and `Transform2D` also read the vector-axes form GDScript constructs. A text written to a property declared as an Object is the `res://` path of a saved resource, loaded in the game and assigned when its class is one the property takes (the hint's classes, else the declared class name); a missing file, a path with `..`, another class or text that is not a `res://` path is refused before any write, and `null` clears the property. A `/` step stays inside the object it starts from: a Node along the way is an error that names the `path` parameter. Writing still refuses `script`, a segment that starts with `_` and an empty segment. `game.record` grabs up to 240 images of the root viewport and writes the PNG files after the last grab, so the game keeps its frame rate and `msec` is the capture instant; the server confines `directory` to the system temporary directory, refuses one that already holds frames or a recording, and calls `ffmpeg` (fixed arguments, null stdin) only for `gif` or `mp4`. `godot_run_project` places `user_args` after `--` for a managed run and refuses them for editor Play.

A scene stamp carries `script_sha256` with its basis and path; what it means is in the tool description, not in each answer. A baseline comparison without `max_dimension` is captured at the baseline's own size, so a baseline saved at 256 pixels can be compared without repeating the option.

`game.probe` casts `PhysicsRayQueryParameters3D` rays through the direct space state of the main window's 3D world (or the world of the node `world` names) and moves no node; a grid answers a table of heights instead of one object per ray. An aimed `game.screenshot` copies the current `Camera3D` into a `SubViewport` that shares the game's `World3D`, so the game's own current camera is never switched; the viewport and camera are added under the runtime node, drawn with `RenderingServer.force_draw` for one picture (no tick passes) or with every engine frame for a sheet, and freed after the last shot, before the answer is sent. Only the 3D world is in that picture.

`game.run_script` reads and compiles the named `res://` file on every call (`CACHE_MODE_IGNORE`), refuses a script that does not extend Node before anything runs, and adds the instance as a child of the runtime for the length of the call; the instance is freed afterwards, which also ends a function still suspended at an await. A function that awaits keeps the request open: the runtime polls it each frame, or, while held, it runs as a held step (`l2-held-stepping.md`). A script error fails the call only when the function's script is in the error's stack.

A click on a node uses the node's transform with its canvas, so a scrolling camera or a CanvasLayer does not misplace it. The time scale set by a step or a wait is restored when the game exits.

## 6. Implementation Notes

- Accepted risk: the debugger port accepts the first local connection without authentication. The port is random, bound to loopback and closed to further connections once the game connects; a web page cannot use it (a browser's request is not a Variant frame and is refused as oversized). Another process of the same user could connect first, but such a process can already read the bridge token and the project. Another user on a shared machine could, in theory, connect first and feed the agent false state; checking the peer's process would need a different mechanism on each operating system, and the game's own handshake carries nothing to check, so this is left as it is.
- The runtime uses only the engine API of the first release of the oldest supported Godot version, and the editor tests run it on every supported Godot build in CI.

## 7. Drawbacks & Alternatives

- **Screenshots through the editor's viewport**: cannot show a running game; kept as `godot_capture_viewport` for the editor.
- **Reading the game's stdout only**: no stack traces, no breakpoints, no state.

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[RUNS]` | `src/godot/runs.rs` | Managed runs |
| `[SESSION]` | `src/godot/debug_session.rs` | Debugger session |
| `[CTL]` | `src/godot/debug_ctl.rs` | Breakpoints and stepping |
| `[VARIANT]` | `src/godot/variant.rs` | Variant codec |
| `[GAME]` | `src/tools/game.rs` | Tools |
| `[GAME-TOOLS]` | `src/tools/game/` | Tools (the modules under the router) |
| `[SCENARIO]` | `src/tools/scenario.rs` | The scenario tool; see [l2-held-stepping.md](l2-held-stepping.md) §5.8 |
| `[RUNTIME]` | `addons/godot_mcp/runtime/` | In-game component |
| `[RELAY]` | `addons/godot_mcp/editor/game_relay.gd` | Editor Play relay |
| `[E2E]` | `tests/runtime_e2e_test.rs` | Process run tests |
| `[PLAY]` | `tests/editor_e2e_test.rs` | Editor Play tests |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-10-21 | Agent (magic.spec) | Written after pull requests 3 to 5, 9 and 13 merged, with the review changes (bounded variant decoding, capped waits, Play wait for the runtime, canvas-aware clicks, same-size picture comparison). |
| 1.1.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] The runtime copy moved out of the addons folder (RO-4, 5.2); the debugger port limitation recorded as an accepted risk with its reasoning; a capture retries for an undrawn window. |
| 1.2.0 | 2026-10-21 | Agent (magic.spec) | [ADDED] Property and scene-generation waits, scene stamps, baselines and the physics step (pull request 18); the physics step keeps the normal physics delta. |
| 1.2.1 | 2026-10-21 | Agent (magic.spec) | Linked the held-stepping specification built on this channel. No requirement changed. |
| 1.2.2 | 2026-10-21 | Agent (magic.spec) | Document History rows put in version order. No requirement changed. |
| 1.3.0 | 2026-10-21 | Agent (magic.spec) | [MODIFIED] RO-3, RO-6 (the extended refusal list with one test per name, argument type conversion) and the answer details; [ADDED] RO-11 (delivered or failed, with the headless pointer cause left open). Cancellation is documented, not required: a cancelled call aborts the server task only, and a held step already sent to the game finishes (at most 3600 ticks) and holds again. Source: simulation QA of 2026-10-21 (Q2, Q5, Q6, Q19, Q27, R28). Stable → RFC → Stable after Post-Update Review. |
| 1.4.0 | 2026-10-22 | Agent (magic.run) | [MODIFIED] RO-3 (the run record as built: `ended_by`, `ended_at`, `exit_code`, `stop_all`) and RO-11 (a viewport warning; the open cause is isolated and its TBD removed). Output answers carry the scene-hash note once, as 1.3.0 said. Stable → RFC → Stable after Post-Update Review. |
| 1.5.0 | 2026-10-26 | Agent (magic.spec) | [ADDED] The runtime operations `game.pause` and `game.body`, the `action` input step with its release (RO-7) and the touch `move` phase, used by the scenario tool. Stable → RFC → Stable after Post-Update Review. The file map and references name the `tools/game/` modules. |
| 1.6.0 | 2026-10-29 | Agent (magic.spec) | [ADDED] The runtime methods `project.state` and `project.command` in the operations table, realized in [l2-project-adapter.md](l2-project-adapter.md). Stable → RFC → Stable after Post-Update Review. |
| 1.7.0 | 2026-10-29 | Agent (magic.spec) | [MODIFIED] `game.set`: every value checked before the first write, the vector-axes forms, and the `res://` path of a saved resource for an Object property. Source: pull requests 69 and 74. Stable → RFC → Stable after Post-Update Review. |
| 1.7.1 | 2026-11-02 | Agent (magic.spec) | The file map names each runtime operation file, including `rt_record.gd` and `rt_result.gd`, which ventilation found unnamed. No requirement changed. |
| 1.8.0 | 2026-11-02 | Agent (magic.spec) | [ADDED] `game.probe` (raycasts that move no node, served while held) and the file `rt_probe.gd`; [MODIFIED] `game.screenshot` takes `aim`, drawn from a temporary camera in a viewport that shares the game's world. Stable → RFC → Stable after Post-Update Review. |
| 1.9.0 | 2026-11-04 | Agent (magic.spec) | [MODIFIED] `game.screenshot` with `aim`: the temporary viewport is drawn once more under Compatibility before it is read, because the renderer can omit instance-shaded meshes on a fresh viewport's first draw; the scene does not advance. Source: pull request 117. Stable → RFC → Stable after Post-Update Review. |
| 1.10.0 | 2026-11-04 | Agent (magic.spec) | [MODIFIED] `game.screenshot`: a covered or minimized window is captured by drawing one frame of the rendering server, the answer names the path (`window`, `forced_draw`, `mixed`, `held`), and `aim` takes `size` or `fov` for its copy of the camera. Source: pull requests 116 and 119. Stable → RFC → Stable after Post-Update Review. |
| 1.10.1 | 2026-11-05 | Agent (magic.spec) | Canonical References: the two paths of `[GAME]` are two rows, so each is read as a path. No requirement changed. Removed the `[ADDED]` and `[MODIFIED]` markers from the body: the history rows carry what changed. No requirement changed. |
| 1.11.0 | 2026-11-05 | Agent (magic.spec) | [ADDED] `game.run_script` and `rt_script`. Stable → RFC → Stable after Post-Update Review. |
| 1.12.0 | 2026-11-09 | Agent (magic.spec) | [MODIFIED] RO-3: the ended-run record (`signal`, `how_ended`, `last_stderr`), the watch while a call waits, the report of an ended run in place of the bridge error, the byte-wise pipe readers and what a timeout ended. Source: pull requests 130 and 131. Stable → RFC → Stable after Post-Update Review. |
| 1.13.0 | 2026-11-12 | Agent (magic.spec) | RO-4: runs of one project share `override.cfg` through leases and a cross-process lock, and only the last live lease puts the user's file back; a lease of a dead server is dropped; a crash's marker file is still replaced on the next run. Source: pull request 146. Stable → RFC → Stable after Post-Update Review. |
| 1.14.0 | 2026-11-19 | Agent (magic.spec) | [ADDED] Movie Maker recordings of a managed run: `src/godot/movie.rs` builds the engine options before `--` (`--write-movie`, `--fixed-fps`, `--quit-after`) from a path checked by `resolve_in_project` or inside `GODOT_MCP_MOVIE_DIR`, and reports the file in the run status; a stop asks the game to quit through the runtime's `run.end` (waiting up to 20 s) before it kills, so an `.avi` gets its frame count; an earlier recording is replaced only with `overwrite`. Not with `held` or `headless`. Source: pull request 160. Stable → RFC → Stable after Post-Update Review. |
| 1.14.1 | 2026-11-20 | Agent (magic.spec) | The API floor is the first release of the oldest supported Godot version and the tests run on every supported build (one build serves 4.5 to 4.8). No requirement changed. |
| 1.15.0 | 2026-11-27 | Agent (magic.spec) | [ADDED] The reply router, packet skipping, the runtime protocol check, waits in game seconds, aimed sheets and the RO-12 row. [MODIFIED] Line bounds, short stop answers, the sampled comparison, the oversized-reply error and the scene stamp without its note. Source: pull requests 181, 182, 186, 187, 189 and 196 to 198. Stable → RFC → Stable after Post-Update Review. |
| 1.16.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] RO-6 (the by-name variants, the signature rule, the runtime's own node and `BAD_PARAMS` answers), the input row (wheel notches), the screenshot row (`up` from gravity and the one-colour flag), the property path note (integer vectors and rects from arrays) and the output row. [ADDED] RO-13 (the Errors tab list). Source: pull requests 208, 210, 215, 216 and 227. Stable → RFC → Stable after Post-Update Review. |
| 1.17.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] The aimed screenshot's camera takes no part in physics interpolation; RO-4: a run that ends while others live keeps `override.cfg` pointing at a live run's runtime. Source: pull requests 224 and 225. Stable → RFC → Stable after Post-Update Review. |
| 1.18.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] The rows of RO-3 and RO-10. Source: the simulation QA of 2026-12-22. Stable → RFC → Stable after Post-Update Review. |
| 1.19.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] `game.set`: the size or position a `Window` settles on is kept and listed in `adjusted`. Source: pull request 254. Stable → RFC → Stable after Post-Update Review. |
