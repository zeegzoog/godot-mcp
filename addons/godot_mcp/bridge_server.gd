@tool
extends Node

## WebSocket bridge between the Godot MCP server and this editor.
##
## Deliberately has no class_name: plugin.gd loads it by path, and a global class would be
## listed in every exported game's class list even though the addon's files are left out.
##
## Listens on loopback only and requires the shared token (see prepare_token) on every
## command, so neither other machines nor web pages can drive the editor. A peer is sent events
## (game output, screenshots) only after it has sent the token; a peer that sends a wrong one, or
## none within AUTH_TIMEOUT_MSEC of connecting, is closed.

## Without a configured port the bridge listens on the port derived from the project path
## (core/bridge_port.gd), and also on this one while it is free, for setups made before ports
## were derived (a server outside any project, or one configured with 9333).
const LEGACY_PORT: int = 9333
const BridgePort: GDScript = preload("res://addons/godot_mcp/core/bridge_port.gd")
const LOOPBACK_ADDRESS: String = "127.0.0.1"

## Buffer sizes are powers of two because the engine rounds them up. The defaults (64 KiB)
## are far too small for scene trees and screenshots.
const INBOUND_BUFFER_SIZE: int = 1 << 22
const OUTBOUND_BUFFER_SIZE: int = 1 << 25
## Open connections at most. Each MCP server keeps one, so this leaves room for several servers
## on one editor while bounding the buffers a flood of connections could take.
const MAX_PEERS: int = 8
## A peer that has not sent a command with the token by then is closed. It must also have been
## polled AUTH_TIMEOUT_POLLS times, so a client that connected while the editor was busy (a long
## import blocks every frame) is not closed before its first command could be read.
const AUTH_TIMEOUT_MSEC: int = 5000
const AUTH_TIMEOUT_POLLS: int = 20
## A new peer is never dropped to make room during this long: a real client sends its first
## command right after connecting, and a flood of connections must not push it out before that
## command was read. A connection arriving while every other place is taken is refused instead.
const AUTH_GRACE_MSEC: int = 1000
## WebSocket close code "policy violation".
const CLOSE_POLICY_VIOLATION: int = 1008
## The only debugger message game_send forwards to the running game: the runtime's request channel.
const GAME_SEND_COMMANDS: PackedStringArray = ["mcp:request"]

const MAX_VALUE_CHARS: int = 2000
## Frames godot_open_scene waits for the editor to show a reloaded scene's tab.
const SCENE_SWITCH_FRAMES: int = 30
## A full scan with wait, or the first import of a file the editor has never scanned, blocks
## the call for at most this long. The MCP client waits slightly longer than this.
const RESAVE_WAIT_MSEC: int = 60000
const SCRIPT_OPS_PATH: String = "res://addons/godot_mcp/editor/script_ops.gd"
const FILE_OPS_PATH: String = "res://addons/godot_mcp/editor/file_ops.gd"
## Import parameter edits, shared with the server's headless runner (see the file).
const ImportOps: GDScript = preload("res://addons/godot_mcp/editor/import_ops.gd")
## The running game's property ops. The editor reuses their ':' resource-step resolver, so a
## property path means the same in godot_set_node_properties as in godot_game_set.
const RtLive: GDScript = preload("res://addons/godot_mcp/runtime/ops/rt_live.gd")
## Value conversion and resource file changes, shared with the server's headless runner.
const PropertyValues: GDScript = preload("res://addons/godot_mcp/core/property_values.gd")
const SHADER_OPS_PATH: String = "res://addons/godot_mcp/editor/shader_ops.gd"
const NodeRename: GDScript = preload("res://addons/godot_mcp/editor/node_rename.gd")
const NodeOps: GDScript = preload("res://addons/godot_mcp/editor/node_ops.gd")
const MAX_CAPTURE_DIMENSION: int = 1568
const MIN_CAPTURE_SIZE: int = 16

## Extensions the editor imports (a .import file is generated next to them).
const IMPORTED_EXTENSIONS: PackedStringArray = [
    "png", "jpg", "jpeg", "webp", "svg", "bmp", "tga", "exr", "hdr", "dds", "ktx",
    "wav", "ogg", "mp3", "glb", "gltf", "fbx", "obj", "ttf", "otf", "woff", "woff2",
]

## The version of the commands and parameters this bridge understands, answered by get_version
## with the list of them (commands). The server reads it once per connection. An addon that
## answers no protocol field is protocol 1: it ignored parameters it did not know. Raise it when
## a command or parameter changes meaning; adding one is announced by commands alone.
const PROTOCOL: int = 2

## Every command and the expected JSON type of each of its parameters, checked before a handler
## runs so that a wrongly typed value produces an error response instead of a script error that
## leaves the caller waiting. A parameter not listed is refused: it comes from a newer server,
## and ignoring it would report success for something not done. TYPE_NIL accepts any type.
## src/bridge_protocol.rs checks that the server sends only the parameters listed here.
const PARAM_TYPES: Dictionary = {
    "ping": {},
    "get_version": {},
    "get_project_info": {},
    "get_open_scenes": {},
    "save_scene": {},
    "stop_project": {},
    "get_run_status": {},
    "game_status": {},
    "game_errors": {"level": TYPE_STRING, "groups": TYPE_BOOL},
    "get_scene_tree": {"scene_path": TYPE_STRING},
    "add_node": {"parent_node_path": TYPE_STRING, "node_type": TYPE_STRING, "scene": TYPE_STRING, "node_name": TYPE_STRING, "properties": TYPE_DICTIONARY, "make_editable": TYPE_BOOL},
    "remove_node": {"node_path": TYPE_STRING},
    "reparent_node": {"node_path": TYPE_STRING, "parent_node_path": TYPE_STRING, "index": TYPE_FLOAT, "keep_global_transform": TYPE_BOOL, "make_editable": TYPE_BOOL},
    "duplicate_node": {"node_path": TYPE_STRING, "node_name": TYPE_STRING, "make_editable": TYPE_BOOL},
    "get_node_properties": {"node_path": TYPE_STRING, "properties": TYPE_ARRAY},
    "set_node_properties": {"node_path": TYPE_STRING, "properties": TYPE_DICTIONARY, "make_editable": TYPE_BOOL},
    "capture_viewport": {"view": TYPE_STRING, "max_dimension": TYPE_FLOAT},
    "open_scene": {"scene_path": TYPE_STRING, "reload": TYPE_BOOL, "discard": TYPE_BOOL},
    "run_project": {"scene_path": TYPE_STRING},
    "resave_resources": {"paths": TYPE_ARRAY, "wait": TYPE_BOOL},
    "create_scene": {"scene_path": TYPE_STRING, "root_type": TYPE_STRING, "root_name": TYPE_STRING},
    "attach_script": {"node_path": TYPE_STRING, "script_path": TYPE_STRING, "make_editable": TYPE_BOOL},
    "read_script": {"script_path": TYPE_STRING},
    "script_tab": {"script_path": TYPE_STRING, "reload": TYPE_BOOL},
    "edit_script": {"script_path": TYPE_STRING, "old_text": TYPE_STRING, "new_text": TYPE_STRING, "version": TYPE_STRING},
    "create_shader": {"shader_path": TYPE_STRING, "code": TYPE_STRING, "overwrite": TYPE_BOOL},
    "read_shader": {"shader_path": TYPE_STRING},
    "edit_shader": {"shader_path": TYPE_STRING, "old_text": TYPE_STRING, "new_text": TYPE_STRING, "version": TYPE_STRING},
    "connect_signal": {"node_path": TYPE_STRING, "signal_name": TYPE_STRING, "method": TYPE_STRING, "target_path": TYPE_STRING, "make_editable": TYPE_BOOL},
    "disconnect_signal": {"node_path": TYPE_STRING, "signal_name": TYPE_STRING, "method": TYPE_STRING, "target_path": TYPE_STRING},
    "list_signals": {"node_path": TYPE_STRING},
    "create_resource": {"resource_path": TYPE_STRING, "class_name": TYPE_STRING},
    "set_resource_properties": {"resource_path": TYPE_STRING, "properties": TYPE_DICTIONARY},
    "set_project_setting": {"key": TYPE_STRING, "value": TYPE_NIL, "value_text": TYPE_STRING, "replace_type": TYPE_BOOL, "remove": TYPE_BOOL},
    "get_project_settings": {"prefix": TYPE_STRING},
    "get_input_map": {"action": TYPE_STRING, "include_builtin": TYPE_BOOL},
    "edit_input_action": {"action": TYPE_STRING, "add_events": TYPE_ARRAY, "remove_events": TYPE_ARRAY, "deadzone": TYPE_FLOAT, "create": TYPE_BOOL, "delete": TYPE_BOOL},
    "delete_files": {"paths": TYPE_ARRAY, "force": TYPE_BOOL, "allow_empty_dir": TYPE_BOOL, "dry_run": TYPE_BOOL, "trash": TYPE_BOOL},
    "move_files_check": {"files": TYPE_ARRAY, "rewrite": TYPE_ARRAY, "binary": TYPE_ARRAY},
    "move_files_apply": {"files": TYPE_ARRAY, "folders": TYPE_ARRAY, "rewritten": TYPE_ARRAY, "binary": TYPE_ARRAY, "pairs": TYPE_ARRAY},
    "game_send": {"command": TYPE_STRING, "data": TYPE_ARRAY, "session": TYPE_FLOAT},
    "close_editor": {"discard": TYPE_BOOL},
    "import_params": {"path": TYPE_STRING, "action": TYPE_STRING, "params": TYPE_DICTIONARY, "copy_from": TYPE_STRING, "reimport": TYPE_BOOL, "importer": TYPE_STRING},
}

var server: TCPServer = TCPServer.new()
## Listens on LEGACY_PORT next to the derived port; null when the port is configured or busy.
var legacy_server: TCPServer = null
var peers: Array[WebSocketPeer] = []
## Peers that have sent a command carrying the token (peer -> true). Only they get events.
var _authenticated: Dictionary = {}
## When each peer connected (Time.get_ticks_msec()), for AUTH_TIMEOUT_MSEC.
var _connected_at: Dictionary = {}
## How often each unauthenticated peer was polled since _connected_at, for AUTH_TIMEOUT_POLLS.
var _polls: Dictionary = {}
var undo_redo: EditorUndoRedoManager = null
var game_relay: EditorDebuggerPlugin = null
var port: int = LEGACY_PORT
## Where port came from, for the log and the busy-port error.
var port_origin: String = ""
var verbose: bool = false
var _script_ops_instance: RefCounted = null
var _file_ops_instance: RefCounted = null
var _shader_ops_instance: RefCounted = null
## The nodes the base scenes of an inherited scene bring; see _inherited_nodes.
var _inherited: Dictionary = {}
## scene res:// path -> hash of the file bytes last loaded or saved by this bridge.
## Compared by content, not mtime, so an edit in the same second is still detected.
var _scene_sync_hash: Dictionary = {}
var _open_scene_paths: PackedStringArray = []
## Scenes changed through this bridge since the last save. External disk edits of a dirty
## scene are not reloaded unless the caller passes discard.
var _scene_dirty: Dictionary = {}
## UndoRedo.get_version() captured when the scene last matched disk. Godot does not
## expose EditorUndoRedoManager.is_history_unsaved to GDScript, so a newer version
## means an edit the editor made (or this bridge made) has not been saved.
var _scene_undo_version: Dictionary = {}

var _token: String = ""
## The addon version this editor loaded (plugin.cfg when the bridge started). An update on disk
## shows only after the plugin is enabled again, so the server compares this one with its own.
var _addon_version: String = ""
## Fingerprint of the addon scripts this editor loaded (see addon_build_of), so the server tells an
## older build apart from its own while both carry the same -dev version.
var _addon_build: String = ""
var _token_files: PackedStringArray = []
## The bridge listens while the editor is still starting: plugins are enabled during the first
## scan of the project's files, and only when that scan ends does the editor open its scenes (the
## main scene, or the ones of the last session) and switch to them. A scene opened before that
## would lose its tab to them, so until then only STARTUP_COMMANDS are answered. Set once
## _startup_probe returns true, and never cleared.
var _editor_started: bool = false
## Whether the editor has finished starting. is_scanning() stays true for the whole first scan,
## and the editor opens its scenes in the same call that ends it.
var _startup_probe: Callable = func() -> bool: return not EditorInterface.get_resource_filesystem().is_scanning()
## Commands that only read facts the first scan does not change, answered while the editor starts.
const STARTUP_COMMANDS: PackedStringArray = ["ping", "get_version", "get_project_info"]

func _ready() -> void:
    var manifest: ConfigFile = ConfigFile.new()
    if manifest.load("res://addons/godot_mcp/plugin.cfg") == OK:
        _addon_version = str(manifest.get_value("plugin", "version", ""))
    _addon_build = addon_build_of("res://addons/godot_mcp")
    read_configuration()
    start_server()

## MD5 (hex) over the addon's .gd files sorted by their path inside dir: for each one the path, a
## newline, the MD5 of its bytes in hex and a newline. The server computes the same over the addon
## it embeds (src/addon.rs, build_fingerprint). "" when no script could be read.
func addon_build_of(dir: String) -> String:
    var paths: PackedStringArray = PackedStringArray()
    _collect_scripts(dir, "", paths)
    if paths.is_empty():
        return ""
    paths.sort()
    var context: HashingContext = HashingContext.new()
    context.start(HashingContext.HASH_MD5)
    for relative: String in paths:
        var digest: String = FileAccess.get_md5(dir.path_join(relative))
        if digest.is_empty():
            return ""
        context.update(("%s\n%s\n" % [relative, digest]).to_utf8_buffer())
    return context.finish().hex_encode()

func _collect_scripts(dir: String, prefix: String, paths: PackedStringArray) -> void:
    var access: DirAccess = DirAccess.open(dir.path_join(prefix))
    if access == null:
        return
    access.include_hidden = false
    for file_name: String in access.get_files():
        if file_name.get_extension() == "gd":
            paths.append(prefix.path_join(file_name) if not prefix.is_empty() else file_name)
    for sub: String in access.get_directories():
        _collect_scripts(dir, prefix.path_join(sub) if not prefix.is_empty() else sub, paths)

func read_configuration() -> void:
    verbose = bool(ProjectSettings.get_setting("godot_mcp/verbose", false))
    if ProjectSettings.has_setting("godot_mcp/bridge_port"):
        var setting: Variant = ProjectSettings.get_setting("godot_mcp/bridge_port")
        if _use_port(str(int(setting)) if setting is float else str(setting), "the project setting godot_mcp/bridge_port"):
            return
    var env_port: String = OS.get_environment("GODOT_DEBUG_PORT").strip_edges()
    if not env_port.is_empty() and _use_port(env_port, "the environment variable GODOT_DEBUG_PORT"):
        return
    var project: String = BridgePort.project_path()
    port = BridgePort.port_for(project)
    port_origin = "derived from the project path %s" % project

## Takes the port that origin names, or reports that it is none; the next source counts then, as
## in the server.
func _use_port(value: String, origin: String) -> bool:
    if not value.is_valid_int() or int(value) < 1 or int(value) > 65535:
        push_warning("[Godot MCP] Ignoring %s: '%s' is not a port (a number from 1 to 65535)." % [origin, value])
        return false
    port = int(value)
    port_origin = origin
    return true

## Shows an error in the editor itself, not only in the Output panel, where a person may not look.
func _toast_error(message: String) -> void:
    if not EditorInterface.has_method("get_editor_toaster"):
        return
    var toaster: Object = EditorInterface.call("get_editor_toaster")
    if toaster != null:
        toaster.call("push_toast", message, 2)

func start_server() -> void:
    var err: Error = server.listen(port, LOOPBACK_ADDRESS)
    if err != OK:
        var failure: String = "Failed to start bridge server on port %d (%s): %s." % [port, port_origin, error_string(err)]
        if err == ERR_ALREADY_IN_USE:
            failure += " Probably another editor already uses this port; a godot-mcp server connected to it talks to that editor, not to this one. Set the project setting godot_mcp/bridge_port or the environment variable GODOT_DEBUG_PORT to a free port, and give the godot-mcp server the same one."
        printerr("[Godot MCP] ", failure)
        _toast_error(failure)
        return
    if port_origin.begins_with("derived") and port != LEGACY_PORT:
        legacy_server = TCPServer.new()
        if legacy_server.listen(LEGACY_PORT, LOOPBACK_ADDRESS) == OK:
            print("[Godot MCP] Also listening on the legacy port ", LEGACY_PORT, " while no other editor holds it")
        else:
            legacy_server = null
    prepare_token()
    _index_open_scenes()
    print("[Godot MCP] Bridge server listening on ", LOOPBACK_ADDRESS, ":", port, " (", port_origin, ")")

## The MCP server finds the token in <user data dir>/godot-mcp/bridge-<port>.token (readable
## only by the current user), or in GODOT_MCP_TOKEN if that is set for both processes.
func prepare_token() -> void:
    var env_token: String = OS.get_environment("GODOT_MCP_TOKEN")
    if not env_token.is_empty():
        _token = env_token
        return

    _token = Crypto.new().generate_random_bytes(24).hex_encode()
    _write_token_file(port)
    if legacy_server != null:
        _write_token_file(LEGACY_PORT)

## Writes the token so that no other OS user can read it at any moment. FileAccess writes to a
## temporary file next to the target and renames it into place on close, so the file only exists,
## and can only be restricted, after close: the folder is restricted to its owner first, which
## keeps other users out of the file while it still has the default mode. Windows has no Unix
## permissions; the folder there is in the user's own profile.
func _write_token_file(for_port: int) -> void:
    var token_file: String = OS.get_data_dir().path_join("godot-mcp").path_join("bridge-%d.token" % for_port)
    var folder: String = token_file.get_base_dir()
    DirAccess.make_dir_recursive_absolute(folder)
    var unix: bool = OS.get_name() != "Windows"
    if unix:
        var owner_only_dir: int = FileAccess.UNIX_READ_OWNER | FileAccess.UNIX_WRITE_OWNER | FileAccess.UNIX_EXECUTE_OWNER
        var dir_err: Error = FileAccess.set_unix_permissions(folder, owner_only_dir)
        if dir_err != OK:
            printerr("[Godot MCP] Cannot restrict ", folder, " to its owner: ", error_string(dir_err), ". Other OS users may be able to read the bridge token; set GODOT_MCP_TOKEN for the editor and the MCP server instead.")
    var file: FileAccess = FileAccess.open(token_file, FileAccess.WRITE)
    if file == null:
        printerr("[Godot MCP] Cannot write the bridge token to ", token_file, ": ", error_string(FileAccess.get_open_error()))
        return
    file.store_string(_token)
    file.close()
    if unix:
        var file_err: Error = FileAccess.set_unix_permissions(token_file, FileAccess.UNIX_READ_OWNER | FileAccess.UNIX_WRITE_OWNER)
        if file_err != OK:
            printerr("[Godot MCP] Cannot restrict the bridge token file ", token_file, " to its owner: ", error_string(file_err))
    _token_files.append(token_file)

func stop_server() -> void:
    for peer in peers:
        peer.close()
    peers.clear()
    _authenticated.clear()
    _connected_at.clear()
    _polls.clear()
    server.stop()
    if legacy_server != null:
        legacy_server.stop()
        legacy_server = null
    for token_file: String in _token_files:
        DirAccess.remove_absolute(token_file)
    _token_files.clear()
    print("[Godot MCP] Bridge server stopped")

## Upgrades incoming TCP connections to WebSocket peers. With MAX_PEERS open, a peer that has not
## sent the token makes room (see _drop_unauthenticated); when none can, the new connection is refused.
func _accept_connections(listener: TCPServer) -> void:
    while listener.is_connection_available():
        var tcp_conn: StreamPeerTCP = listener.take_connection()
        if tcp_conn == null:
            continue
        if peers.size() >= MAX_PEERS and not _drop_unauthenticated():
            tcp_conn.disconnect_from_host()
            printerr("[Godot MCP] Refused a bridge connection: %d clients are connected already. Close an MCP server connected to this editor, or restart the editor." % MAX_PEERS)
            continue
        var ws_peer: WebSocketPeer = WebSocketPeer.new()
        ws_peer.inbound_buffer_size = INBOUND_BUFFER_SIZE
        ws_peer.outbound_buffer_size = OUTBOUND_BUFFER_SIZE
        var err: Error = ws_peer.accept_stream(tcp_conn)
        if err == OK:
            peers.append(ws_peer)
            _connected_at[ws_peer] = Time.get_ticks_msec()
            log_verbose("Client connected")
        else:
            printerr("[Godot MCP] Failed to accept WebSocket connection: ", error_string(err))

## Drops one peer that has not authenticated, to make room: one already being closed first, then
## the oldest one past AUTH_GRACE_MSEC. A peer inside its grace period is never dropped. False when
## no peer can be dropped.
func _drop_unauthenticated() -> bool:
    var now: int = Time.get_ticks_msec()
    var chosen: int = -1
    var chosen_closing: bool = false
    for index: int in range(peers.size()):
        var candidate: WebSocketPeer = peers[index]
        if _authenticated.has(candidate):
            continue
        var closing: bool = candidate.get_ready_state() == WebSocketPeer.STATE_CLOSING
        var since: int = int(_connected_at.get(candidate, 0))
        if not closing and now - since < AUTH_GRACE_MSEC:
            continue
        if chosen < 0 or (closing and not chosen_closing) \
                or (closing == chosen_closing and since < int(_connected_at.get(peers[chosen], 0))):
            chosen = index
            chosen_closing = closing
    if chosen < 0:
        return false
    var dropped: WebSocketPeer = peers[chosen]
    dropped.close(-1)
    _forget_peer(chosen)
    log_verbose("Dropped an unauthenticated client to make room")
    return true

func _forget_peer(index: int) -> void:
    var peer: WebSocketPeer = peers[index]
    peers.remove_at(index)
    _authenticated.erase(peer)
    _connected_at.erase(peer)
    _polls.erase(peer)

## Closes a peer that failed authentication. Replies queued before are still delivered.
func _reject_peer(peer: WebSocketPeer, reason: String) -> void:
    _authenticated.erase(peer)
    if peer.get_ready_state() == WebSocketPeer.STATE_OPEN:
        peer.close(CLOSE_POLICY_VIOLATION, reason)
    log_verbose("Closed a client: " + reason)

## Constant-time comparison, so the time a refusal takes does not tell how much of a guess matched.
func _token_matches(candidate: Variant) -> bool:
    if _token.is_empty() or not candidate is String:
        return false
    var expected: PackedByteArray = _token.to_utf8_buffer()
    var text: String = candidate
    var given: PackedByteArray = text.to_utf8_buffer()
    if given.size() != expected.size():
        return false
    var difference: int = 0
    for index: int in range(expected.size()):
        difference |= expected[index] ^ given[index]
    return difference == 0

func _process(_delta: float) -> void:
    if not _editor_started and _startup_probe.call():
        _editor_started = true
    _track_open_scenes()
    if not server.is_listening():
        return

    _accept_connections(server)
    if legacy_server != null:
        _accept_connections(legacy_server)

    # Poll connected peers
    var i: int = peers.size() - 1
    while i >= 0:
        var peer: WebSocketPeer = peers[i]
        peer.poll()
        var state: WebSocketPeer.State = peer.get_ready_state()

        if state == WebSocketPeer.STATE_OPEN:
            while peer.get_ready_state() == WebSocketPeer.STATE_OPEN and peer.get_available_packet_count() > 0:
                var packet: PackedByteArray = peer.get_packet()
                handle_message(peer, packet.get_string_from_utf8())
        elif state == WebSocketPeer.STATE_CLOSED:
            _forget_peer(i)
            log_verbose("Client disconnected")
            i -= 1
            continue

        if not _authenticated.has(peer):
            _polls[peer] = int(_polls.get(peer, 0)) + 1
        if not _authenticated.has(peer) and int(_polls[peer]) > AUTH_TIMEOUT_POLLS \
                and Time.get_ticks_msec() - int(_connected_at.get(peer, 0)) > AUTH_TIMEOUT_MSEC:
            if peer.get_ready_state() == WebSocketPeer.STATE_OPEN:
                _reject_peer(peer, "No command with the bridge token within %d ms" % AUTH_TIMEOUT_MSEC)
                # A peer that does not answer the close frame is dropped on the next timeout.
                _connected_at[peer] = Time.get_ticks_msec()
                _polls[peer] = 0
            else:
                # Still in the handshake, or ignoring the close frame.
                peer.close(-1)
                _forget_peer(i)
                log_verbose("Dropped a client that did not authenticate")

        i -= 1

func log_verbose(message: String) -> void:
    if verbose:
        print("[Godot MCP] ", message)

func handle_message(peer: WebSocketPeer, raw_msg: String) -> void:
    var json: JSON = JSON.new()
    if json.parse(raw_msg) != OK:
        send_error(peer, "", "Invalid JSON format: " + json.get_error_message())
        if not _authenticated.has(peer):
            _reject_peer(peer, "Invalid JSON before authentication")
        return

    if not json.data is Dictionary:
        send_error(peer, "", "Message payload must be a JSON dictionary")
        if not _authenticated.has(peer):
            _reject_peer(peer, "Not a JSON object before authentication")
        return
    var message: Dictionary = json.data

    # Values are read untyped and checked by hand: assigning a wrongly typed value to a typed
    # variable raises a script error that aborts this function before any reply is sent.
    var raw_id: Variant = message.get("commandId", "")
    var cmd_id: String = raw_id if raw_id is String else str(raw_id)

    if not _token_matches(message.get("token", null)):
        send_error(peer, cmd_id, "Unauthorized: missing or invalid bridge token. Restart the MCP client so it re-reads the token, and run it as the same OS user as the editor (or set the same GODOT_MCP_TOKEN for both).", "UNAUTHORIZED")
        _reject_peer(peer, "Unauthorized")
        return
    _authenticated[peer] = true

    var raw_type: Variant = message.get("type", "")
    if not raw_type is String:
        send_error(peer, cmd_id, "Field 'type' must be a string, got: " + type_string(typeof(raw_type)))
        return
    var cmd_type: String = raw_type

    var raw_params: Variant = message.get("params", {})
    if raw_params == null:
        raw_params = {}
    if not raw_params is Dictionary:
        send_error(peer, cmd_id, "Field 'params' must be a JSON object, got: " + type_string(typeof(raw_params)))
        return
    var params: Dictionary = raw_params

    var problem: String = validate_params(cmd_type, params)
    if not problem.is_empty():
        send_error(peer, cmd_id, problem, "BAD_PARAMS")
        return

    dispatch_command(peer, cmd_id, cmd_type, params)

## Returns a description of the first unknown or wrongly typed parameter, or "" if all are fine.
## JSON null counts as "not provided". A command without a PARAM_TYPES entry is left to
## dispatch_command, which reports it as unknown.
func validate_params(cmd_type: String, params: Dictionary) -> String:
    if not PARAM_TYPES.has(cmd_type):
        return ""
    var spec: Dictionary = PARAM_TYPES[cmd_type]
    for raw_key: Variant in params.keys():
        var key: String = str(raw_key)
        var value: Variant = params[raw_key]
        if value == null:
            params.erase(raw_key)
            continue
        if not spec.has(key):
            var accepted: PackedStringArray = []
            for accepted_key: String in spec:
                accepted.append(accepted_key)
            return "Unknown parameter '%s' for command '%s' (this addon accepts: %s). The server and the addon come from different builds: install this server's addon with godot_update_addon (restart_editor: true while the editor has the project open)." % [key, cmd_type, ", ".join(accepted) if not accepted.is_empty() else "none"]
        var expected: int = spec[key]
        if expected == TYPE_NIL:
            continue
        var actual: int = typeof(value)
        var numeric_ok: bool = expected == TYPE_FLOAT and actual == TYPE_INT
        if actual != expected and not numeric_ok:
            return "Parameter '%s' must be of type %s, got %s" % [key, type_string(expected), type_string(actual)]
    return ""

func dispatch_command(peer: WebSocketPeer, cmd_id: String, cmd_type: String, params: Dictionary) -> void:
    if not _editor_started and not STARTUP_COMMANDS.has(cmd_type):
        send_error(peer, cmd_id, "The editor is still starting: it opens its scenes when the first scan of the project's files ends, and a scene opened before that would not stay the active one. Wait a few seconds and call the tool again; ping answers \"starting\": false once the editor is ready.")
        return
    match cmd_type:
        "ping":
            send_success(peer, cmd_id, {"pong": true, "timestamp": Time.get_unix_time_from_system(), "starting": not _editor_started})
        "get_version":
            get_version(peer, cmd_id)
        "get_project_info":
            get_project_info(peer, cmd_id)
        "get_scene_tree":
            get_scene_tree(peer, cmd_id, params)
        "get_open_scenes":
            get_open_scenes(peer, cmd_id)
        "add_node":
            add_node(peer, cmd_id, params)
        "remove_node":
            remove_node(peer, cmd_id, params)
        "reparent_node":
            NodeOps.new(self).reparent(peer, cmd_id, params)
        "duplicate_node":
            NodeOps.new(self).duplicate_node(peer, cmd_id, params)
        "get_node_properties":
            get_node_properties(peer, cmd_id, params)
        "set_node_properties":
            set_node_properties(peer, cmd_id, params)
        "capture_viewport":
            capture_viewport(peer, cmd_id, params)
        "open_scene":
            open_scene(peer, cmd_id, params)
        "save_scene":
            save_scene(peer, cmd_id)
        "run_project":
            run_project(peer, cmd_id, params)
        "stop_project":
            stop_project(peer, cmd_id)
        "get_run_status":
            get_run_status(peer, cmd_id)
        "resave_resources":
            resave_resources(peer, cmd_id, params)
        "create_scene":
            create_scene(peer, cmd_id, params)
        "attach_script":
            attach_script(peer, cmd_id, params)
        "read_script":
            read_script(peer, cmd_id, params)
        "edit_script":
            edit_script(peer, cmd_id, params)
        "create_shader":
            create_shader(peer, cmd_id, params)
        "read_shader":
            read_shader(peer, cmd_id, params)
        "edit_shader":
            edit_shader(peer, cmd_id, params)
        "script_tab":
            script_tab(peer, cmd_id, params)
        "connect_signal":
            connect_signal(peer, cmd_id, params)
        "disconnect_signal":
            NodeOps.new(self).disconnect_signal(peer, cmd_id, params)
        "list_signals":
            list_signals(peer, cmd_id, params)
        "create_resource":
            create_resource(peer, cmd_id, params)
        "set_resource_properties":
            set_resource_properties(peer, cmd_id, params)
        "set_project_setting":
            set_project_setting(peer, cmd_id, params)
        "get_project_settings":
            get_project_settings(peer, cmd_id, params)
        "get_input_map":
            get_input_map(peer, cmd_id, params)
        "edit_input_action":
            edit_input_action(peer, cmd_id, params)
        "delete_files":
            delete_files(peer, cmd_id, params)
        "move_files_check":
            _send_result(peer, cmd_id, _file_ops().call("move_check", self, params))
        "move_files_apply":
            _send_result(peer, cmd_id, _file_ops().call("move_apply", self, params))
        "game_send":
            game_send(peer, cmd_id, params)
        "game_status":
            game_status(peer, cmd_id)
        "game_errors":
            game_errors(peer, cmd_id, params)
        "close_editor":
            close_editor(peer, cmd_id, params)
        "import_params":
            import_params(peer, cmd_id, params)
        _:
            send_error(peer, cmd_id, "Unknown command type: " + cmd_type, "UNKNOWN_COMMAND")

# --- Helpers ---------------------------------------------------------------------------

## Converts a user-supplied path to a clean res:// path, or "" if it is not inside the project.
## Absolute OS paths inside the project are accepted and converted.
func to_res_path(raw_path: String) -> String:
    var path: String = raw_path.strip_edges().replace("\\", "/")
    if path.is_empty():
        return ""
    if not path.begins_with("res://"):
        path = ProjectSettings.localize_path(path)
    if not path.begins_with("res://"):
        # macOS: /var is a symlink to /private/var, and localize_path misses /var.
        path = _res_path_by_prefix(raw_path.strip_edges().replace("\\", "/"))
    if not path.begins_with("res://"):
        return ""
    var relative: String = path.trim_prefix("res://")
    if relative.is_empty() or ".." in relative.split("/"):
        return ""
    return "res://" + relative

func _res_path_by_prefix(absolute: String) -> String:
    if not absolute.begins_with("/"):
        return ""
    var project := ProjectSettings.globalize_path("res://").simplify_path().trim_suffix("/")
    var file := absolute.simplify_path()
    var files: Array[String] = [file]
    var roots: Array[String] = [project]
    if file.begins_with("/var/"):
        files.append("/private" + file)
    elif file.begins_with("/private/var/"):
        files.append(file.trim_prefix("/private"))
    if project.begins_with("/var/"):
        roots.append("/private" + project)
    elif project.begins_with("/private/var/"):
        roots.append(project.trim_prefix("/private"))
    for root: String in roots:
        for item: String in files:
            if item == root:
                return "res://"
            if item.begins_with(root + "/"):
                return "res://" + item.trim_prefix(root + "/")
    return ""

func scene_root_or_error(peer: WebSocketPeer, cmd_id: String) -> Node:
    var root: Node = EditorInterface.get_edited_scene_root()
    if root == null:
        send_error(peer, cmd_id, "No active scene open in the editor", "NO_SCENE")
    return root

## Resolves a node inside the edited scene. Paths that leave the scene ("..", absolute paths
## into the editor UI) resolve to null.
func find_scene_node(root: Node, node_path: String) -> Node:
    if node_path.is_empty() or node_path == ".":
        return root
    var node: Node = root.get_node_or_null(NodePath(node_path))
    if node != null and (node == root or root.is_ancestor_of(node)):
        return node
    return null

## Instances between the scene root and `node` whose children are not editable, outermost first.
## Godot saves nothing about a node inside one of them (no property, child or connection), so a
## change there is lost on the next save.
func locked_instances(root: Node, node: Node) -> Array[Node]:
    var locked: Array[Node] = []
    var current: Node = node
    while current != root and current.owner != null and current.owner != root:
        var instance: Node = current.owner
        if not root.is_editable_instance(instance):
            locked.push_front(instance)
        current = instance
    return locked

## Checks that an edit of `node` would be saved. Returns {"locked": instances to make editable},
## or an empty dictionary after refusing because make_editable was not passed.
func editable_instances_or_error(peer: WebSocketPeer, cmd_id: String, root: Node, node: Node, params: Dictionary) -> Dictionary:
    var locked: Array[Node] = locked_instances(root, node)
    if locked.is_empty() or params.get("make_editable", false) == true:
        return {"locked": locked}
    var names: PackedStringArray = []
    for instance: Node in locked:
        names.append("'%s' (%s)" % [String(root.get_path_to(instance)), instance.scene_file_path])
    var innermost: Node = locked[locked.size() - 1]
    send_error(peer, cmd_id, ("'%s' is inside the instance %s, whose children are not editable: Godot would drop this change when the scene is saved. "
        + "Pass make_editable: true to turn on Editable Children for it (as Scene > Editable Children does, undone with the change), "
        + "or make the change in %s itself.") % [String(root.get_path_to(node)), " inside ".join(names), innermost.scene_file_path])
    return {}

## The scene file that brings `node` into the edited scene: that of the instance it is part of, or
## the scene the edited one inherits from. "" for a node of the edited scene itself. Godot saves
## neither another name for such a node nor that it is gone.
func bringing_scene(root: Node, node: Node) -> String:
    if node == root:
        return ""
    if node.owner != null and node.owner != root:
        return node.owner.scene_file_path
    return str(_inherited_nodes(root.scene_file_path).get(String(root.get_path_to(node)), ""))

## The nodes the scenes that scene_path inherits from bring: path from the root -> the scene file.
## They are read from the saved scenes and kept until scene_path changes.
func _inherited_nodes(scene_path: String) -> Dictionary:
    if scene_path.is_empty() or not FileAccess.file_exists(scene_path):
        return {}
    var version: String = "%s %d" % [scene_path, FileAccess.get_modified_time(scene_path)]
    if _inherited.get("version", "") != version:
        var nodes: Dictionary = {}
        var scene: PackedScene = load(scene_path) as PackedScene
        while scene != null and scene.get_state().get_node_count() > 0:
            # The first node of an inheriting scene is an instance of the scene it inherits from.
            scene = scene.get_state().get_node_instance(0)
            if scene == null:
                break
            var state: SceneState = scene.get_state()
            for index: int in state.get_node_count():
                var path: String = String(state.get_node_path(index)).trim_prefix("./")
                if not nodes.has(path):
                    nodes[path] = scene.resource_path
        _inherited = {"version": version, "nodes": nodes}
    return _inherited["nodes"]

## Adds turning on Editable Children for `locked` to the action being built.
func add_make_editable(root: Node, locked: Array[Node]) -> void:
    for instance: Node in locked:
        undo_redo.add_do_method(root, "set_editable_instance", instance, true)
        undo_redo.add_undo_method(root, "set_editable_instance", instance, false)

func make_editable_now(root: Node, locked: Array[Node]) -> void:
    for instance: Node in locked:
        root.set_editable_instance(instance, true)

func editable_paths(root: Node, locked: Array[Node]) -> Array[String]:
    var paths: Array[String] = []
    for instance: Node in locked:
        paths.append(String(root.get_path_to(instance)))
    return paths

## Path of a node from the edited scene's root ("." for the root), or "" when it is not in that scene.
func edited_scene_path_of(node: Node) -> String:
    var scene_root: Node = EditorInterface.get_edited_scene_root()
    if scene_root == null or not (node == scene_root or scene_root.is_ancestor_of(node)):
        return ""
    return String(scene_root.get_path_to(node))

## Text form of a value in Godot's own syntax, shortened if it is huge.
func describe_value(value: Variant) -> String:
    var text: String
    if typeof(value) == TYPE_OBJECT:
        if value == null:
            text = "null"
        elif not is_instance_valid(value):
            text = "<freed object>"
        elif value is Resource and not (value as Resource).resource_path.is_empty():
            text = 'Resource("%s")' % (value as Resource).resource_path
        elif value is Node and edited_scene_path_of(value as Node) != "":
            text = '<%s at "%s">' % [value.get_class(), edited_scene_path_of(value as Node)]
        else:
            text = "<%s>" % value.get_class()
    else:
        text = var_to_str(value)
    if text.length() > MAX_VALUE_CHARS:
        text = text.substr(0, MAX_VALUE_CHARS) + "... (%d more characters)" % (text.length() - MAX_VALUE_CHARS)
    return text

# --- Project & scenes ------------------------------------------------------------------

func get_version(peer: WebSocketPeer, cmd_id: String) -> void:
    var info: Dictionary = Engine.get_version_info()
    send_success(peer, cmd_id, {
        "version_string": info["string"],
        "major": info["major"],
        "minor": info["minor"],
        "patch": info["patch"],
        "status": info["status"],
        "protocol": PROTOCOL,
        "commands": command_parameters(),
    })

## Every command this bridge answers, with the names of its parameters, for the server to check a
## call against before sending it.
func command_parameters() -> Dictionary:
    var commands: Dictionary = {}
    for command: String in PARAM_TYPES:
        var names: Array[String] = []
        for parameter: String in PARAM_TYPES[command]:
            names.append(parameter)
        commands[command] = names
    return commands

func get_project_info(peer: WebSocketPeer, cmd_id: String) -> void:
    var project_name: String = ProjectSettings.get_setting("application/config/name", "")
    var main_scene: String = ProjectSettings.get_setting("application/run/main_scene", "")
    send_success(peer, cmd_id, {
        "name": project_name,
        "main_scene": main_scene,
        "features": ProjectSettings.get_setting("application/config/features", []),
        "project_dir": ProjectSettings.globalize_path("res://").trim_suffix("/"),
        "pid": OS.get_process_id(),
        "addon_version": _addon_version,
        "addon_build": _addon_build,
    })

## Quits this editor without saving anything. Unsaved scenes or scripts keep it open and are
## listed, unless discard is set. The reply carries the process id, so the server can wait for
## the process to exit; the editor quits a few frames later, once the reply has gone out.
func close_editor(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var discard: bool = bool(params.get("discard", false))
    _track_open_scenes()
    var scenes: PackedStringArray = PackedStringArray()
    # EditorInterface.get_unsaved_scenes() exists from Godot 4.7: older editors list only the
    # open scenes whose tracked state shows unsaved changes (the loop below).
    if EditorInterface.has_method("get_unsaved_scenes"):
        for scene_path: String in EditorInterface.call("get_unsaved_scenes"):
            scenes.append(scene_path if not scene_path.is_empty() else "(a new scene that was never saved)")
    for scene_path: String in EditorInterface.get_open_scenes():
        if not scenes.has(scene_path) and _has_unsaved_changes(scene_path):
            scenes.append(scene_path)
    var scripts: PackedStringArray = _script_ops().unsaved_scripts()
    if not discard and not (scenes.is_empty() and scripts.is_empty()):
        send_success(peer, cmd_id, {"closing": false, "unsaved_scenes": scenes, "unsaved_scripts": scripts})
        return
    send_success(peer, cmd_id, {
        "closing": true,
        "pid": OS.get_process_id(),
        "project_dir": ProjectSettings.globalize_path("res://").trim_suffix("/"),
        "discarded_scenes": scenes,
        "discarded_scripts": scripts,
    })
    _quit_after_reply()

func _quit_after_reply() -> void:
    # A reply leaves when the peers are polled in _process, so the editor stays a few frames.
    for _frame: int in range(3):
        await get_tree().process_frame
    if EditorInterface.is_playing_scene():
        EditorInterface.stop_playing_scene()
    print("[Godot MCP] Closing the editor as the MCP server asked")
    get_tree().quit()

func get_scene_tree(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var requested: String = params.get("scene_path", "")
    var root: Node = null
    var scene_path: String = ""

    if requested.is_empty():
        root = scene_root_or_error(peer, cmd_id)
        if root == null:
            return
        scene_path = String(root.scene_file_path)
    else:
        scene_path = to_res_path(requested)
        if scene_path.is_empty():
            send_error(peer, cmd_id, "Scene path must be a res:// path inside the project: " + requested)
            return
        # get_open_scenes() and get_open_scene_roots() are parallel arrays
        # (same order, same length) per the Godot editor API.
        var open_paths: PackedStringArray = EditorInterface.get_open_scenes()
        var idx: int = open_paths.find(scene_path)
        if idx == -1:
            send_error(peer, cmd_id, "Scene is not currently open in the editor: " + scene_path + ". Use godot_get_open_scenes to list open scenes, or godot_open_scene to open it first.", "NOT_FOUND")
            return
        root = EditorInterface.get_open_scene_roots()[idx]

    # A read must not change the editor. When the file on disk differs, say so and
    # leave the reload to open_scene.
    var payload := {
        "tree": serialize_node(root, root),
        "scene_path": scene_path,
        "reloaded": false,
    }
    if not scene_path.is_empty() and FileAccess.file_exists(scene_path):
        var decision: Dictionary = _reload_decision(scene_path, false, false)
        if decision.has("error") or bool(decision.get("reload", false)):
            payload["stale"] = true
            payload["warning"] = str(decision.get("error", "The file on disk differs from the open scene. Open it with godot_open_scene to reload; this read leaves the editor unchanged."))
    send_success(peer, cmd_id, payload)

func get_open_scenes(peer: WebSocketPeer, cmd_id: String) -> void:
    var root: Node = EditorInterface.get_edited_scene_root()
    send_success(peer, cmd_id, {
        "open_scenes": EditorInterface.get_open_scenes(),
        "active_scene": root.scene_file_path if root != null else ""
    })

## Node paths are relative to the scene root ("." for the root itself).
func serialize_node(node: Node, root: Node) -> Dictionary:
    var children_data: Array[Dictionary] = []
    for child in node.get_children():
        children_data.append(serialize_node(child, root))

    var data: Dictionary = {
        "name": String(node.name),
        "class": node.get_class(),
        "path": "." if node == root else String(root.get_path_to(node)),
        "children": children_data
    }
    if node != root and not node.scene_file_path.is_empty():
        data["instance"] = node.scene_file_path
        data["editable_children"] = root.is_editable_instance(node)
    return data

func open_scene(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var requested: String = params.get("scene_path", "")
    var scene_path: String = to_res_path(requested)
    if scene_path.is_empty():
        send_error(peer, cmd_id, "Scene path must be a res:// path inside the project: " + requested)
        return
    if not FileAccess.file_exists(scene_path):
        send_error(peer, cmd_id, "Scene file does not exist: " + scene_path, "NOT_FOUND")
        return
    if not is_scene_file(scene_path):
        send_error(peer, cmd_id, "%s is not a scene (nor a file imported as one), so it was not opened" % scene_path, "NOT_A_SCENE")
        return

    var decision: Dictionary = _reload_decision(scene_path, bool(params.get("reload", false)), bool(params.get("discard", false)))
    if decision.has("error"):
        send_error(peer, cmd_id, decision["error"])
        return
    var dialogs_before: Dictionary = _visible_dialog_texts()
    var reloaded: bool = bool(decision.get("reload", false))
    if reloaded or not EditorInterface.get_open_scenes().has(scene_path):
        # Tried here first: a scene that does not load would leave the person with a dialog and
        # another tab, a reload would close the tab it was to renew, and Godot 4.5 crashes there.
        var problem: String = _scene_load_problem(scene_path)
        if not problem.is_empty():
            send_error(peer, cmd_id, "%s was not opened, because it does not load: %s. The open scenes are as they were; the active one is '%s'." % [scene_path, problem, _edited_scene_path()], "LOAD_FAILED")
            return
    if reloaded:
        EditorInterface.reload_scene_from_path(scene_path)
    # A reload keeps whichever tab was active; opening a scene that is already open switches
    # to its tab without loading it again.
    EditorInterface.open_scene_from_path(scene_path)
    remember_scene_sync(scene_path)
    var active: String = _edited_scene_path()
    # An older editor finishes a reload on a later frame and ignores the switch made before it,
    # so after a reload the switch is asked again on each frame.
    var frames_left: int = SCENE_SWITCH_FRAMES if reloaded else 1
    while active != scene_path and frames_left > 0:
        await get_tree().process_frame
        if reloaded:
            EditorInterface.open_scene_from_path(scene_path)
        active = _edited_scene_path()
        frames_left -= 1
    if active != scene_path:
        send_error(peer, cmd_id, "Opened %s but the editor's active scene is '%s', so edits without scene_path would go to that scene. Click the %s tab in the editor, or call godot_open_scene again, then check godot_get_scene_tree." % [scene_path, active, scene_path.get_file()])
        return
    var payload: Dictionary = {"opened": true, "reloaded": reloaded, "scene_path": scene_path, "active_scene": active}
    payload.merge(await _load_report(scene_path, dialogs_before))
    send_success(peer, cmd_id, payload)

const MAX_LOAD_ERRORS: int = 50

## Why the scene file does not load, or "" when it does. What it loads is not kept.
func _scene_load_problem(scene_path: String) -> String:
    # The editor opens no scene that names a missing file, though it loads without that part.
    var missing: PackedStringArray = _missing_dependencies(scene_path)
    if not missing.is_empty():
        return "it needs files that do not exist: " + ", ".join(missing.slice(0, MAX_LOAD_ERRORS))
    var logged: LoadErrors = LoadErrors.new()
    OS.add_logger(logged)
    var scene: PackedScene = ResourceLoader.load(scene_path, "PackedScene", ResourceLoader.CACHE_MODE_IGNORE) as PackedScene
    OS.remove_logger(logged)
    if scene != null and scene.can_instantiate():
        return ""
    var problems: Array[String] = logged.messages()
    if problems.is_empty():
        return "Godot gave no reason" if scene == null else "it holds no nodes"
    return "; ".join(problems)

## The files `res_path` names that do not exist. An entry is a path, or "uid::type::path", whose
## uid leads when the project knows it.
func _missing_dependencies(res_path: String) -> PackedStringArray:
    var missing: PackedStringArray = []
    for entry: String in ResourceLoader.get_dependencies(res_path):
        var parts: PackedStringArray = entry.split("::")
        var path: String = parts[-1]
        if parts[0].begins_with("uid://"):
            var id: int = ResourceUID.text_to_id(parts[0])
            if ResourceUID.has_id(id):
                path = ResourceUID.get_id_path(id)
        if not path.is_empty() and not ResourceLoader.exists(path):
            missing.append(path)
    return missing

## Collects what Godot logs as errors while a scene is loaded. A Logger is called from any
## thread.
class LoadErrors extends Logger:
    var _mutex: Mutex = Mutex.new()
    var _messages: Array[String] = []

    func _log_error(_function: String, _file: String, _line: int, code: String, rationale: String, _editor_notify: bool, error_type: int, _script_backtraces: Array[ScriptBacktrace]) -> void:
        if error_type == ERROR_TYPE_WARNING:
            return
        var text: String = (rationale if not rationale.is_empty() else code).strip_edges()
        _mutex.lock()
        if not _messages.has(text.trim_suffix(".")) and _messages.size() < MAX_LOAD_ERRORS:
            _messages.append(text.trim_suffix("."))
        _mutex.unlock()

    func messages() -> Array[String]:
        _mutex.lock()
        var copy: Array[String] = _messages.duplicate()
        _mutex.unlock()
        return copy

## Godot reports what it had to fix while loading a scene, such as a node renamed because its
## name clashed with a child of an instanced scene, only in its Load Errors dialog: those
## messages reach neither the log nor a Logger. The dialog is in the tree only while it is
## shown and keeps its text until it is closed, so the messages of this load are the text the
## dialogs gained during it.
func _load_report(scene_path: String, dialogs_before: Dictionary) -> Dictionary:
    var messages: Array[String] = []
    var dialog_title: String = ""
    var dialogs_after: Dictionary = _visible_dialog_texts()
    for dialog: Variant in dialogs_after:
        var text: String = str(dialogs_after[dialog])
        var seen: String = str(dialogs_before.get(dialog, ""))
        var added: String = text.substr(seen.length()) if text.begins_with(seen) else text
        if added.strip_edges().is_empty():
            continue
        if dialog_title.is_empty():
            dialog_title = (dialog as AcceptDialog).title
        messages.append_array(_dialog_messages(added))
    if not messages.is_empty():
        # The editor marks a scene it changed while loading as unsaved a frame later.
        await get_tree().process_frame
    # EditorInterface.get_unsaved_scenes() exists from Godot 4.7: older editors cannot tell.
    var unsaved_known: bool = EditorInterface.has_method("get_unsaved_scenes")
    var unsaved: bool = false
    if unsaved_known:
        var unsaved_scenes: Variant = EditorInterface.call("get_unsaved_scenes")
        unsaved = unsaved_scenes is PackedStringArray and (unsaved_scenes as PackedStringArray).has(scene_path)
    var report: Dictionary = {"load_errors": messages.slice(0, MAX_LOAD_ERRORS)}
    if unsaved_known:
        report["unsaved"] = unsaved
    if messages.size() > MAX_LOAD_ERRORS:
        report["load_errors_total"] = messages.size()
    if not dialog_title.is_empty():
        report["dialog"] = dialog_title
        var warning: String = "Godot reported %d problem(s) while loading the scene and showed them in its '%s' dialog, which stays open until the person closes it." % [messages.size(), dialog_title]
        if unsaved:
            warning += " The editor changed the scene while loading it, so it now has unsaved changes."
        warning += " Fix the scene file as load_errors describe and open it again with reload: true, or save the scene to keep the editor's changes."
        report["warning"] = warning
    return report

## Text of every visible dialog, by dialog: its own text and that of its rich text labels.
func _visible_dialog_texts() -> Dictionary:
    var texts: Dictionary = {}
    for node: Node in get_tree().root.find_children("*", "AcceptDialog", true, false):
        var dialog: AcceptDialog = node as AcceptDialog
        if not dialog.visible:
            continue
        var text: String = dialog.dialog_text
        for label: Node in dialog.find_children("*", "RichTextLabel", true, false):
            text += (label as RichTextLabel).get_parsed_text()
        texts[dialog] = text
    return texts

## The Load Errors dialog writes each message after an icon, which reads as one space, and
## ends it with a newline. A message may span lines, so a line without the icon continues the
## message before it.
func _dialog_messages(text: String) -> Array[String]:
    var messages: Array[String] = []
    for line: String in text.split("\n"):
        if line.strip_edges().is_empty():
            continue
        if messages.is_empty() or line.begins_with(" "):
            messages.append(line.strip_edges())
        else:
            messages[-1] += "\n" + line.strip_edges()
    return messages

## Saving a scene also saves the script editor's tabs, and on the way the editor applies its
## convert-indent and trim settings to every open script, so a clean script indented with spaces
## came back with tabs. Those settings are off for the length of the save; a script with unsaved
## typing is still saved, as the editor's own save does, and the answer names it.
func save_scene(peer: WebSocketPeer, cmd_id: String) -> void:
    var before: Dictionary = _open_script_digests()
    var restore: Dictionary = _suspend_script_rewrites()
    var err: Error = EditorInterface.save_scene()
    _restore_editor_settings(restore)
    if err != OK:
        send_error(peer, cmd_id, "Failed to save scene: " + error_string(err) + ". Give the scene a file with godot_create_scene or save it once in the editor, then save again.", "WRITE_FAILED")
        return
    var scene_path: String = ""
    var root: Node = EditorInterface.get_edited_scene_root()
    if root != null and not String(root.scene_file_path).is_empty():
        scene_path = String(root.scene_file_path)
        remember_scene_sync(scene_path)
    var scripts_saved: Array = []
    for path: String in before:
        if FileAccess.get_md5(path) != str(before[path]):
            scripts_saved.append(path)
    send_success(peer, cmd_id, {"saved": true, "scene_path": scene_path, "scripts_saved": scripts_saved})

const SCRIPT_REWRITE_SETTINGS: PackedStringArray = [
    "text_editor/behavior/files/convert_indent_on_save",
    "text_editor/behavior/files/trim_trailing_whitespace_on_save",
    "text_editor/behavior/files/trim_final_newlines_on_save",
]

## Turns off the script editor's rewrites on save and returns the values to restore.
func _suspend_script_rewrites() -> Dictionary:
    var settings: EditorSettings = EditorInterface.get_editor_settings()
    var restore: Dictionary = {}
    for setting: String in SCRIPT_REWRITE_SETTINGS:
        if settings.has_setting(setting) and bool(settings.get_setting(setting)):
            restore[setting] = true
            settings.set_setting(setting, false)
    _tell_script_editor_settings_changed(restore)
    return restore

func _restore_editor_settings(restore: Dictionary) -> void:
    var settings: EditorSettings = EditorInterface.get_editor_settings()
    for setting: String in restore:
        settings.set_setting(setting, restore[setting])
    _tell_script_editor_settings_changed(restore)

## The script editor keeps its own copy of these settings and refreshes it only on the editor
## settings notification, which EditorSettings does not let a script send. Send it to the script
## editor alone, so the change applies now and nothing else in the editor reacts.
func _tell_script_editor_settings_changed(changed: Dictionary) -> void:
    var script_editor: ScriptEditor = EditorInterface.get_script_editor()
    if script_editor != null and not changed.is_empty():
        script_editor.propagate_notification(EditorSettings.NOTIFICATION_EDITOR_SETTINGS_CHANGED)

## MD5 of every script file open in the script editor, by res:// path.
func _open_script_digests() -> Dictionary:
    var digests: Dictionary = {}
    var script_editor: ScriptEditor = EditorInterface.get_script_editor()
    if script_editor == null:
        return digests
    for script: Script in script_editor.get_open_scripts():
        var path: String = script.resource_path
        if path.begins_with("res://") and not path.contains("::") and FileAccess.file_exists(path):
            digests[path] = FileAccess.get_md5(path)
    return digests

# --- Nodes -----------------------------------------------------------------------------

## Creates a node from a native class or a global script class. Returns {"node": Node} or
## {"error": String}.
func instantiate_node(type_name: String) -> Dictionary:
    if ClassDB.class_exists(type_name):
        if not ClassDB.is_parent_class(type_name, "Node"):
            return {"error": "Class '%s' is not a Node type" % type_name}
        if not ClassDB.can_instantiate(type_name):
            return {"error": "Class '%s' cannot be instantiated (abstract or not available)" % type_name}
        return {"node": ClassDB.instantiate(type_name) as Node}

    for entry: Dictionary in ProjectSettings.get_global_class_list():
        if entry["class"] != type_name:
            continue
        var script: Script = load(entry["path"]) as Script
        if script == null:
            return {"error": "Script class '%s' cannot be loaded from %s" % [type_name, entry["path"]]}
        if not script.can_instantiate():
            return node_of_script_class(type_name, script)
        var instance: Variant = script.new()
        if not instance is Node:
            if instance is Object and not instance is RefCounted:
                (instance as Object).free()
            return {"error": "Script class '%s' does not extend Node" % type_name}
        return {"node": instance as Node}

    return {"error": "Unknown Godot node type: " + type_name}

## A node of a script class the editor does not run (not a @tool script), made as the editor's
## Create Node dialog makes it: the script's native base class with the script attached, so the
## editor holds its exported values in a placeholder. Returns {"node": Node} or {"error": String}.
func node_of_script_class(type_name: String, script: Script) -> Dictionary:
    var base: StringName = script.get_instance_base_type()
    if base == &"":
        return {"error": "Script class '%s' cannot be instantiated: its script does not compile; check it with godot_validate_script" % type_name}
    if not ClassDB.is_parent_class(base, "Node"):
        return {"error": "Script class '%s' does not extend Node" % type_name}
    if not ClassDB.can_instantiate(base):
        return {"error": "Script class '%s' cannot be instantiated: its base class %s is abstract" % [type_name, base]}
    var node: Node = ClassDB.instantiate(base) as Node
    node.set_script(script)
    if node.get_script() != script:
        node.free()
        return {"error": "Script class '%s' cannot be instantiated: the script could not be attached; check it with godot_validate_script" % type_name}
    return {"node": node}

## Instances a saved scene for the edited scene the way the editor's Instantiate Child Scene does.
## Returns {"node": Node, "path": String} or {"error": String}.
func instantiate_scene(raw_path: String, root: Node) -> Dictionary:
    var scene_path: String = to_res_path(raw_path)
    if scene_path.is_empty():
        return {"error": "Scene path must be inside the project (res://): " + raw_path}
    if not ResourceLoader.exists(scene_path):
        return {"error": "Scene file does not exist: " + scene_path}
    var edited_path: String = root.scene_file_path
    if scene_path == edited_path:
        return {"error": "A scene cannot instance itself: %s is the scene being edited" % scene_path}
    var packed: PackedScene = load(scene_path) as PackedScene
    if packed == null:
        return {"error": "%s is not a PackedScene; pass a saved .tscn or .scn scene" % scene_path}
    var node: Node = packed.instantiate(PackedScene.GEN_EDIT_STATE_INSTANCE)
    if node == null:
        return {"error": "Scene %s could not be instantiated; open it in the editor to see why" % scene_path}
    if not edited_path.is_empty() and instances_scene(node, edited_path):
        node.free()
        return {"error": "%s contains the scene being edited (%s), so adding it would make the scene instance itself" % [scene_path, edited_path]}
    return {"node": node, "path": scene_path}

## True when the node or any node under it is an instance of the scene at scene_path.
func instances_scene(node: Node, scene_path: String) -> bool:
    if node.scene_file_path == scene_path:
        return true
    for child: Node in node.get_children():
        if instances_scene(child, scene_path):
            return true
    return false

func add_node(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var parent_path: String = params.get("parent_node_path", "")
    var node_type: String = str(params.get("node_type", "")).strip_edges()
    var scene_param: String = str(params.get("scene", "")).strip_edges()
    var node_name: String = params.get("node_name", "")
    var properties: Dictionary = params.get("properties", {})

    if not node_type.is_empty() and not scene_param.is_empty():
        send_error(peer, cmd_id, "Pass node_type or scene, not both: an instanced scene's root type comes from the scene")
        return
    if node_type.is_empty():
        node_type = "Node"

    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return

    var parent_node: Node = find_scene_node(root, parent_path)
    if parent_node == null:
        send_error(peer, cmd_id, "Parent node not found at path: " + parent_path, "NOT_FOUND")
        return
    var guard: Dictionary = editable_instances_or_error(peer, cmd_id, root, parent_node, params)
    if guard.is_empty():
        return
    var locked: Array[Node] = guard["locked"]

    var created: Dictionary = instantiate_scene(scene_param, root) if not scene_param.is_empty() else instantiate_node(node_type)
    if created.has("error"):
        send_error(peer, cmd_id, created["error"])
        return
    var new_node: Node = created["node"]
    if not node_name.is_empty():
        new_node.name = node_name

    # The node is not in the scene yet, so initial values are set directly; undo removes the node.
    var initial: Dictionary = convert_properties(new_node, properties, root, parent_node)
    var problems: PackedStringArray = initial["problems"]
    if not problems.is_empty():
        new_node.free()
        send_error(peer, cmd_id, "No node was added. " + "; ".join(problems))
        return
    var converted: Dictionary = initial["converted"]
    for prop_name: String in converted:
        new_node.set(prop_name, converted[prop_name])
    var new_meta: Dictionary = initial["new_meta"]
    for prop_name: String in new_meta:
        new_node.set_meta(StringName(prop_name.substr(META_PREFIX.length())), new_meta[prop_name])
    var stepped: Dictionary = initial["stepped"]
    for prop_name: String in stepped:
        var step: Array = stepped[prop_name]
        (step[0] as Object).set(step[1], step[2])
    var kept: PackedStringArray = check_property_values(property_probes(new_node, converted, stepped))
    if not kept.is_empty():
        new_node.free()
        send_error(peer, cmd_id, "No node was added. " + "; ".join(kept))
        return
    converted.merge(new_meta)
    var applied: Dictionary = {}
    for prop_name: String in converted:
        applied[prop_name] = describe_value(new_node.get(prop_name))
    for prop_name: String in stepped:
        var step: Array = stepped[prop_name]
        applied[prop_name] = describe_value((step[0] as Object).get(step[1]))

    if undo_redo != null:
        var action: String = "Instantiate Scene " if created.has("path") else "Add Node "
        undo_redo.create_action(action + String(new_node.name), UndoRedo.MERGE_DISABLE, root)
        undo_redo.add_do_method(parent_node, "add_child", new_node, true)
        undo_redo.add_do_property(new_node, "owner", root)
        undo_redo.add_do_reference(new_node)
        undo_redo.add_undo_method(parent_node, "remove_child", new_node)
        add_make_editable(root, locked)
        undo_redo.commit_action()
    else:
        make_editable_now(root, locked)
        parent_node.add_child(new_node, true)
        new_node.owner = root

    mark_scene_dirty()
    var answer: Dictionary = {
        "name": String(new_node.name),
        "class": new_node.get_class(),
        "path": String(root.get_path_to(new_node))
    }
    var attached: Script = new_node.get_script() as Script
    if attached != null and scene_param.is_empty() and not attached.resource_path.is_empty():
        answer["script"] = attached.resource_path
    if converted.has("script"):
        report_script_problem(answer, converted["script"] as Script)
    if created.has("path"):
        answer["scene"] = created["path"]
    if not applied.is_empty():
        answer["applied"] = applied
    if not locked.is_empty():
        answer["made_editable"] = editable_paths(root, locked)
    send_success(peer, cmd_id, answer)

func collect_owned_nodes(node: Node, root: Node, into: Array[Node]) -> void:
    if node.owner == root:
        into.append(node)
    for child in node.get_children():
        collect_owned_nodes(child, root, into)

func remove_node(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var node_path: String = params.get("node_path", "")
    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return

    var target_node: Node = find_scene_node(root, node_path)
    if target_node == null:
        send_error(peer, cmd_id, "Node not found at path: " + node_path, "NOT_FOUND")
        return
    if target_node == root:
        send_error(peer, cmd_id, "The scene root cannot be removed; remove its children or close the scene instead")
        return
    if target_node.owner != null and target_node.owner != root:
        var instance: Node = target_node.owner
        send_error(peer, cmd_id, ("'%s' comes from the instance '%s' of %s, and Godot cannot delete a node an instanced scene brings, even with editable children. "
            + "Hide it with godot_set_node_properties {\"visible\": false} (with make_editable: true), or remove it from %s itself.") % [
                node_path, String(root.get_path_to(instance)), instance.scene_file_path, instance.scene_file_path])
        return

    var base_scene: String = bringing_scene(root, target_node)
    if not base_scene.is_empty():
        send_error(peer, cmd_id, ("'%s' comes from %s, which this scene inherits from, and Godot cannot delete a node of the inherited scene. "
            + "Hide it with godot_set_node_properties {\"visible\": false}, or remove it from %s itself.") % [node_path, base_scene, base_scene])
        return

    var parent: Node = target_node.get_parent()
    var index: int = target_node.get_index()
    var owned: Array[Node] = []
    collect_owned_nodes(target_node, root, owned)

    if undo_redo != null:
        undo_redo.create_action("Remove Node " + String(target_node.name), UndoRedo.MERGE_DISABLE, root)
        undo_redo.add_do_method(parent, "remove_child", target_node)
        undo_redo.add_undo_method(parent, "add_child", target_node, true)
        undo_redo.add_undo_method(parent, "move_child", target_node, index)
        for owned_node in owned:
            undo_redo.add_undo_property(owned_node, "owner", root)
        undo_redo.add_undo_reference(target_node)
        undo_redo.commit_action()
    else:
        parent.remove_child(target_node)
        target_node.queue_free()

    mark_scene_dirty()
    send_success(peer, cmd_id, {"removed": true, "path": node_path})

func get_node_properties(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var node_path: String = params.get("node_path", "")
    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return

    var target_node: Node = find_scene_node(root, node_path)
    if target_node == null:
        send_error(peer, cmd_id, "Node not found at path: " + node_path, "NOT_FOUND")
        return

    var wanted: Array = params.get("properties", [])
    for prop_path: Variant in wanted:
        if not prop_path is String:
            send_error(peer, cmd_id, "Parameter 'properties' must be an array of property names, got %s" % describe_value(prop_path))
            return

    var props: Dictionary = {}
    if not wanted.is_empty():
        # Only the named properties, each of which may step through resources with ':'.
        var errors: Dictionary = {}
        for prop_path: String in wanted:
            var resolved: Dictionary = resolve_property(target_node, prop_path, false)
            if resolved.has("error"):
                errors[prop_path] = resolved["error"]
            elif not resolved.has("skip"):
                var holder: Object = resolved["object"]
                props[prop_path] = {
                    "type": PropertyValues.property_type_name(resolved["info"]),
                    "value": describe_value(holder.get(str(resolved["property"]))),
                }
        var answer: Dictionary = {"node_path": node_path, "class": target_node.get_class(), "properties": props}
        if not errors.is_empty():
            answer["property_errors"] = errors
        send_success(peer, cmd_id, answer)
        return

    for prop: Dictionary in target_node.get_property_list():
        if not (int(prop["usage"]) & PROPERTY_USAGE_EDITOR):
            continue
        var prop_name: String = prop["name"]
        props[prop_name] = {
            "type": PropertyValues.property_type_name(prop),
            "value": describe_value(target_node.get(prop_name)),
        }

    send_success(peer, cmd_id, {"node_path": node_path, "class": target_node.get_class(), "properties": props})

## Finds the object and property a name points to. A plain name is a property of the node. A name
## with ':' steps through resources the way godot_game_set does (material_override:shader_parameter/x),
## using the running game's resolver, and the last segment must be a property of the last resource.
## Writing refuses a resource saved outside the edited scene: a .tres file or another scene's
## sub-resource is shared, and changing it here would change every scene that uses it.
## Returns {"object", "property", "info"}, {"skip": true} for a requested script, or {"error": String}.
func resolve_property(node: Node, prop_path: String, writing: bool) -> Dictionary:
    var holder: Object = node
    var leaf: String = prop_path
    if prop_path.contains(":"):
        var located: Dictionary = RtLive._locate(node, prop_path, writing)
        if located.has("error"):
            var failure: Dictionary = located["error"]["error"]
            return {"error": str(failure.get("message", "Cannot resolve '%s'" % prop_path))}
        if bool(located.get("skip", false)):
            return {"skip": true}
        if writing:
            for resource: Resource in located["resources"]:
                var problem: String = foreign_resource_problem(resource)
                if not problem.is_empty():
                    return {"error": "'%s' %s" % [prop_path, problem]}
        holder = located["target"]
        leaf = str(located["leaf"])
    if writing and holder != node and PropertyValues.REFUSED_RESOURCE_PROPERTIES.has(leaf):
        return {"error": "Refusing to set '%s': it is not part of the resource's data" % prop_path}
    for prop: Dictionary in holder.get_property_list():
        if prop["name"] == leaf:
            return {"object": holder, "property": leaf, "info": prop}
    if holder == node:
        return {"error": "Unknown property '%s' on %s" % [leaf, node.get_class()]}
    return {"error": "Unknown property '%s' on %s (in '%s'); read the resource's properties with this tool to see their names" % [leaf, holder.get_class(), prop_path]}

## "" when the resource belongs to the edited scene alone: built into it, or not saved anywhere
## yet. Otherwise why changing it from this scene is refused and what to do instead.
func foreign_resource_problem(resource: Resource) -> String:
    var path: String = resource.resource_path
    if path.is_empty():
        return ""
    var root: Node = EditorInterface.get_edited_scene_root()
    var scene_path: String = "" if root == null else String(root.scene_file_path)
    var file: String = path.get_slice("::", 0)
    if path.contains("::") and file == scene_path and not scene_path.is_empty():
        return ""
    if path.contains("::"):
        return "goes through a %s built into %s, not into this scene, so changing it here would change every scene that uses that file. Open %s and change it there, or give this node its own copy of the resource first." % [resource.get_class(), file, file]
    return "goes through the resource file %s (%s), which every scene that uses it shares. Change that file with godot_set_resource_properties instead, or give this node its own copy of the resource first." % [path, resource.get_class()]

## Whether a property holds a node: an Object exported with a node type (`@export var x: Node3D`
## or a class_name type), which the inspector fills with its node picker.
func is_node_reference(info: Dictionary) -> bool:
    return int(info.get("type", TYPE_NIL)) == TYPE_OBJECT and int(info.get("hint", PROPERTY_HINT_NONE)) == PROPERTY_HINT_NODE_TYPE

## The node a node path string names for a node-reference property of holder, resolved relative to
## holder as the inspector's node picker does; Godot then saves it as a node_paths reference. A node
## not added yet (add_node) resolves a leading "../" from parent, the parent it will get. The node
## must be in the edited scene. Returns {"value": Node or null} or {"error": String}.
func node_reference_from(holder: Node, parent: Node, root: Node, raw: Variant) -> Dictionary:
    if raw == null:
        return {"value": null}
    var example: String = "a path relative to this node, as the inspector stores it, such as \"../Sibling\" or \"Child\"; null clears it"
    if not raw is String or str(raw).strip_edges().is_empty():
        return {"error": "expected a node path (%s) but got %s (%s)" % [example, type_string(typeof(raw)), describe_value(raw)]}
    var text: String = str(raw).strip_edges()
    var path: NodePath = NodePath(text)
    if path.is_absolute():
        return {"error": "'%s' is an absolute path; pass %s" % [text, example]}
    if path.get_subname_count() > 0:
        return {"error": "'%s' names a property (after ':'); a node reference takes a path to the node itself" % text}
    var node: Node = null
    if parent != null and not holder.is_inside_tree() and (text == ".." or text.begins_with("../")):
        node = parent if text == ".." else parent.get_node_or_null(NodePath(text.substr(3)))
    else:
        node = holder.get_node_or_null(path)
    var in_scene: bool = node != null and (node == root or root.is_ancestor_of(node) or node == holder or holder.is_ancestor_of(node))
    if not in_scene:
        return {"error": "no node at '%s' relative to %s in the edited scene; paths start at the node whose property it is (\"../Sibling\" for a sibling, \"..\" for its parent): read the paths with godot_get_scene_tree" % [text, String(holder.name)]}
    return {"value": node}

## Checks that a resolved node reference is of the property's node type (hint_string, a native
## class or a class_name). Returns the result, or {"error": String}.
func checked_node_reference(info: Dictionary, result: Dictionary) -> Dictionary:
    var node: Node = result["value"]
    if node == null:
        return result
    var wanted: PackedStringArray = str(info.get("hint_string", "")).split(",", false)
    if wanted.is_empty():
        return result
    for class_id: String in wanted:
        if PropertyValues.object_is_class(node, class_id.strip_edges()):
            return result
    var script: Script = node.get_script() as Script
    var kind: String = node.get_class()
    if script != null and not String(script.get_global_name()).is_empty():
        kind = String(script.get_global_name())
    return {"error": "the node '%s' is a %s, not a %s" % [String(node.name), kind, " or ".join(wanted)]}

## Why a node cannot run the script, or "": Godot sets a script made for another class without a
## word, and the node then runs none. A script that does not compile has no class to compare; see
## script_problem.
func script_misfit(node: Node, script: Script) -> String:
    var base: StringName = script.get_instance_base_type() if script != null else &""
    if base == &"" or ClassDB.is_parent_class(node.get_class(), base):
        return ""
    return "%s extends %s, and this node is a %s, so Godot would not run it here. Use a node that is a %s, or make the script extend %s or a class above it" % [
        script.resource_path, base, node.get_class(), base, node.get_class()]

## Adds script_problem to the answer when the script the node was given does not compile.
func report_script_problem(answer: Dictionary, script: Script) -> void:
    if script != null and script.get_instance_base_type() == &"":
        var advice: String = "check it with godot_validate_script" if script is GDScript else "build the project's C# solution"
        answer["script_problem"] = "%s does not compile, so the node runs no script and nothing says whether it fits a node of this class; %s" % [script.resource_path, advice]

const META_PREFIX: String = "metadata/"

## The value of a metadata entry the node does not have yet: the JSON value as it is, except that
## a whole number becomes an int (JSON does not tell 3 from 3.0). Returns {"value": Variant} or
## {"error": String}.
func new_meta_value(meta_name: String, raw: Variant) -> Dictionary:
    # set_meta refuses a name that is not an identifier with an engine error and no reply.
    if not meta_name.is_valid_identifier():
        return {"error": "a new metadata name must be a valid identifier (letters, digits and _, not starting with a digit)"}
    if raw == null:
        return {"error": "null removes metadata and cannot create it; pass a value"}
    if typeof(raw) == TYPE_FLOAT:
        var number: float = raw
        if is_finite(number) and number == floorf(number) and absf(number) <= PropertyValues.MAX_EXACT_WHOLE:
            return {"value": int(number)}
    return {"value": raw}

## Properties that say how a node is saved, which the editor keeps itself, with the reason why
## each is not set by hand.
const KEPT_BY_THE_EDITOR: Dictionary = {
    "owner": "a node whose owner is not the scene's root is left out of the saved scene",
    "scene_file_path": "it makes Godot save the node as an instance of that scene; add an instance with godot_add_node and its scene parameter",
}

## Converts requested property values to the node's property types without setting any.
## Returns {"converted": Dictionary, "new_meta": Dictionary, "stepped": Dictionary,
## "problems": PackedStringArray}; new_meta holds metadata/<name> entries the node does not have
## yet, and stepped holds the properties of the node's own resources named with ':' steps
## (name -> [resource, property, value]). A node-reference property takes a node path relative to
## target_node, resolved inside the scene of root; parent is the parent of a node not added yet.
func convert_properties(target_node: Node, properties: Dictionary, root: Node, parent: Node = null) -> Dictionary:
    var known: Dictionary = {}
    for prop: Dictionary in target_node.get_property_list():
        known[prop["name"]] = prop

    var converted: Dictionary = {}
    var new_meta: Dictionary = {}
    # Properties of the node's own resources, named with ':' steps: name -> [resource, property, value].
    var stepped: Dictionary = {}
    var problems: PackedStringArray = []
    for key: Variant in properties.keys():
        var prop_name: String = str(key)
        if prop_name.contains(":"):
            var resolved: Dictionary = resolve_property(target_node, prop_name, true)
            if resolved.has("error"):
                problems.append(str(resolved["error"]))
                continue
            var stepped_value: Dictionary = PropertyValues.convert_property_value(resolved["info"], properties[key])
            if stepped_value.has("error"):
                problems.append("%s: %s" % [prop_name, stepped_value["error"]])
            else:
                stepped[prop_name] = [resolved["object"], resolved["property"], stepped_value["value"]]
            continue
        if not known.has(prop_name) and prop_name.begins_with(META_PREFIX):
            var meta_result: Dictionary = new_meta_value(prop_name.substr(META_PREFIX.length()), properties[key])
            if meta_result.has("error"):
                problems.append("%s: %s" % [prop_name, meta_result["error"]])
            else:
                new_meta[prop_name] = meta_result["value"]
            continue
        if not known.has(prop_name):
            problems.append("Unknown property '%s' on %s" % [prop_name, target_node.get_class()])
            continue
        if KEPT_BY_THE_EDITOR.has(prop_name):
            problems.append("%s is not set by hand: %s" % [prop_name, KEPT_BY_THE_EDITOR[prop_name]])
            continue
        var result: Dictionary
        if is_node_reference(known[prop_name]):
            result = node_reference_from(target_node, parent, root, properties[key])
            if not result.has("error"):
                result = checked_node_reference(known[prop_name], result)
        else:
            result = PropertyValues.convert_property_value(known[prop_name], properties[key])
            if prop_name == "script" and not result.has("error"):
                var misfit: String = script_misfit(target_node, result["value"] as Script)
                if not misfit.is_empty():
                    result = {"error": misfit}
        if result.has("error"):
            problems.append("%s: %s" % [prop_name, result["error"]])
        else:
            converted[prop_name] = result["value"]
    return {"converted": converted, "new_meta": new_meta, "stepped": stepped, "problems": problems}

## Why a property reads back differently from the value it was given. A setter may clamp the value,
## refuse it, or (an audio bus) keep a name the editor's AudioServer lacks while the getter answers
## Master, which is what the scene then saves.
func describe_kept_value(holder: Object, prop_name: String, label: String, wanted: Variant, read: Variant) -> String:
    var text: String = "%s reads back %s after being set to %s" % [label, describe_value(read), describe_value(wanted)]
    var bus_name: String = str(wanted)
    if (typeof(wanted) == TYPE_STRING or typeof(wanted) == TYPE_STRING_NAME) and prop_name.contains("bus") \
            and AudioServer.get_bus_index(StringName(bus_name)) == -1:
        var buses: PackedStringArray = []
        for index: int in AudioServer.bus_count:
            buses.append(AudioServer.get_bus_name(index))
        var layout: String = str(ProjectSettings.get_setting("audio/buses/default_bus_layout", "res://default_bus_layout.tres"))
        return text + (": the editor's AudioServer has no bus '%s' (it has %s), so %s answers %s and the scene would save that. "
            + "A bus the game creates at run time is unknown to the editor: add it to the bus layout %s (the Audio panel, or the "
            + "audio/buses/default_bus_layout setting), restart the editor so it loads the layout, and set %s again") % [
                bus_name, ", ".join(buses), holder.get_class(), describe_value(read), layout, label]
    return text + ": Godot's setter clamped, rounded or refused it"

## Sets the values on their objects, reads each one back and puts every value back as it was, in reverse
## order so properties that limit each other (a Range's max_value and value) restore cleanly. Returns a
## description of each value that did not read back as it was set; empty when all did.
func probe_property_values(target_node: Node, converted: Dictionary, stepped: Dictionary) -> PackedStringArray:
    var probes: Array = property_probes(target_node, converted, stepped)
    var before: Array = []
    for probe: Array in probes:
        var holder: Object = probe[0]
        before.append(holder.get(probe[1]))
        holder.set(probe[1], probe[3])
    var kept: PackedStringArray = check_property_values(probes)
    for index: int in range(probes.size() - 1, -1, -1):
        (probes[index][0] as Object).set(probes[index][1], before[index])
    return kept

## [object, property, label, value] for every converted and stepped value of a node.
func property_probes(target_node: Node, converted: Dictionary, stepped: Dictionary) -> Array:
    var probes: Array = []
    for prop_name: String in converted:
        probes.append([target_node, prop_name, prop_name, converted[prop_name]])
    for prop_name: String in stepped:
        var step: Array = stepped[prop_name]
        probes.append([step[0], str(step[1]), prop_name, step[2]])
    return probes

## Reads back each [object, property, label, value] that was just set; describes the ones that differ.
## A node's name is left out: Godot fixes a forbidden character or a sibling's name, and the answer
## reports the name it chose.
func check_property_values(probes: Array) -> PackedStringArray:
    var kept: PackedStringArray = []
    for probe: Array in probes:
        var holder: Object = probe[0]
        if holder is Node and probe[1] == "name":
            continue
        var read: Variant = holder.get(probe[1])
        if not PropertyValues.same_value(read, probe[3]):
            kept.append(describe_kept_value(holder, probe[1], probe[2], probe[3], read))
    return kept

func set_node_properties(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var node_path: String = params.get("node_path", "")
    var properties: Dictionary = params.get("properties", {})
    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return

    var target_node: Node = find_scene_node(root, node_path)
    if target_node == null:
        send_error(peer, cmd_id, "Node not found at path: " + node_path, "NOT_FOUND")
        return
    if properties.has("name"):
        var unnamed: String = _rename_problem(root, target_node, properties["name"])
        if not unnamed.is_empty():
            send_error(peer, cmd_id, "No properties were changed. name: " + unnamed)
            return
    var guard: Dictionary = editable_instances_or_error(peer, cmd_id, root, target_node, params)
    if guard.is_empty():
        return
    var locked: Array[Node] = guard["locked"]
    if properties.is_empty() and locked.is_empty():
        send_success(peer, cmd_id, {"updated": false, "node_path": node_path, "applied": {}})
        return

    # Validate and convert everything first so a bad value never leaves a half-applied change.
    var checked: Dictionary = convert_properties(target_node, properties, root)
    var converted: Dictionary = checked["converted"]
    # metadata/<name> entries the node does not have yet, created as the inspector's Add Metadata does.
    var new_meta: Dictionary = checked["new_meta"]
    var stepped: Dictionary = checked["stepped"]
    var problems: PackedStringArray = checked["problems"]
    if not problems.is_empty():
        send_error(peer, cmd_id, "No properties were changed. " + "; ".join(problems))
        return
    # A setter may keep another value than the one asked for, so try them first and refuse the call
    # rather than report a change the scene would not save.
    var kept: PackedStringArray = probe_property_values(target_node, converted, stepped)
    if not kept.is_empty():
        send_error(peer, cmd_id, "No properties were changed. " + "; ".join(kept))
        return

    # A new name is followed by the paths that lead to the node, as the Scene dock does.
    var rename: RefCounted = null
    if converted.has("name"):
        converted["name"] = _name_godot_gives(target_node, str(converted["name"]))
        rename = NodeRename.new(self, root, target_node, converted["name"], converted.keys())

    if undo_redo != null:
        undo_redo.create_action("Set Properties on " + String(target_node.name), UndoRedo.MERGE_DISABLE, root)
        for prop_name: String in converted:
            undo_redo.add_do_property(target_node, prop_name, converted[prop_name])
            undo_redo.add_undo_property(target_node, prop_name, target_node.get(prop_name))
        for prop_name: String in stepped:
            var step: Array = stepped[prop_name]
            var resource: Object = step[0]
            undo_redo.add_do_property(resource, step[1], step[2])
            undo_redo.add_undo_property(resource, step[1], resource.get(step[1]))
        for prop_name: String in new_meta:
            var meta_name: StringName = StringName(prop_name.substr(META_PREFIX.length()))
            undo_redo.add_do_method(target_node, "set_meta", meta_name, new_meta[prop_name])
            undo_redo.add_undo_method(target_node, "remove_meta", meta_name)
        # The inspector lists metadata from the property list, so it must redraw.
        if not new_meta.is_empty():
            undo_redo.add_do_method(target_node, "notify_property_list_changed")
            undo_redo.add_undo_method(target_node, "notify_property_list_changed")
        if rename != null:
            rename.call("add_to", undo_redo)
        add_make_editable(root, locked)
        undo_redo.commit_action()
    else:
        make_editable_now(root, locked)
        for prop_name: String in converted:
            target_node.set(prop_name, converted[prop_name])
        for prop_name: String in new_meta:
            target_node.set_meta(StringName(prop_name.substr(META_PREFIX.length())), new_meta[prop_name])
        for prop_name: String in stepped:
            var step: Array = stepped[prop_name]
            (step[0] as Object).set(step[1], step[2])
        if rename != null:
            rename.call("apply_now")

    converted.merge(new_meta)
    var applied: Dictionary = {}
    for prop_name: String in converted:
        applied[prop_name] = describe_value(target_node.get(prop_name))
    for prop_name: String in stepped:
        var step: Array = stepped[prop_name]
        applied[prop_name] = describe_value((step[0] as Object).get(step[1]))
    mark_scene_dirty()
    var answer: Dictionary = {"updated": true, "node_path": node_path, "applied": applied}
    if converted.has("script"):
        report_script_problem(answer, converted["script"] as Script)
    if rename != null:
        answer["node_path"] = String(root.get_path_to(target_node))
        rename.call("report", answer)
    if not locked.is_empty():
        answer["made_editable"] = editable_paths(root, locked)
    send_success(peer, cmd_id, answer)

## Why the node cannot be given this name, or "".
func _rename_problem(root: Node, node: Node, wanted: Variant) -> String:
    if str(wanted).strip_edges().is_empty():
        return "a node's name must not be empty"
    var brought_by: String = bringing_scene(root, node)
    if brought_by.is_empty():
        return ""
    return "'%s' comes from %s, and Godot saves no other name for it in this scene; rename it in %s" % [String(root.get_path_to(node)), brought_by, brought_by]

## The name node gets when it is renamed to wanted: Godot replaces the characters it forbids and
## numbers a name a sibling has.
func _name_godot_gives(node: Node, wanted: String) -> String:
    var before: StringName = node.name
    node.name = wanted
    var given: String = String(node.name)
    node.name = before
    return given

# --- Viewport --------------------------------------------------------------------------

func capture_viewport(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    if DisplayServer.get_name() == "headless":
        send_error(peer, cmd_id, "The editor is running headless, so there is nothing to capture; start the editor with a window")
        return

    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return

    var view: String = params.get("view", "auto")
    if view == "auto":
        view = "3d" if root is Node3D else "2d"
    if view != "2d" and view != "3d":
        send_error(peer, cmd_id, "Parameter 'view' must be one of: auto, 2d, 3d")
        return
    var max_dimension: int = int(params.get("max_dimension", MAX_CAPTURE_DIMENSION))

    # A viewport only renders while its main screen is visible, so switch to it, let the
    # layout settle, then force a draw. Waiting for a natural frame could block forever: an
    # idle editor (low processor mode) does not redraw until something changes.
    EditorInterface.set_main_screen_editor("3D" if view == "3d" else "2D")
    await get_tree().process_frame
    await get_tree().process_frame
    RenderingServer.force_draw()
    await get_tree().process_frame

    var viewport: SubViewport = EditorInterface.get_editor_viewport_3d(0) if view == "3d" else EditorInterface.get_editor_viewport_2d()
    if viewport == null:
        send_error(peer, cmd_id, "Unable to access the editor %s viewport" % view)
        return

    var image: Image = viewport.get_texture().get_image()
    if image == null or image.get_width() < MIN_CAPTURE_SIZE or image.get_height() < MIN_CAPTURE_SIZE:
        var size_text: String = "none" if image == null else "%dx%d" % [image.get_width(), image.get_height()]
        send_error(peer, cmd_id, "The %s viewport is too small to capture (%s). Make sure the editor window is visible and not minimized." % [view, size_text])
        return

    var largest: int = maxi(image.get_width(), image.get_height())
    if max_dimension >= MIN_CAPTURE_SIZE and largest > max_dimension:
        var factor: float = float(max_dimension) / float(largest)
        image.resize(maxi(1, int(image.get_width() * factor)), maxi(1, int(image.get_height() * factor)), Image.INTERPOLATE_LANCZOS)

    send_success(peer, cmd_id, {
        "mime_type": "image/png",
        "data": Marshalls.raw_to_base64(image.save_png_to_buffer()),
        "width": image.get_width(),
        "height": image.get_height(),
        "view": view
    })

# --- Running ---------------------------------------------------------------------------

func run_project(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var requested: String = params.get("scene_path", "")

    if not requested.is_empty():
        var scene_path: String = to_res_path(requested)
        if scene_path.is_empty():
            send_error(peer, cmd_id, "Scene path must be a res:// path inside the project: " + requested)
            return
        if not FileAccess.file_exists(scene_path):
            send_error(peer, cmd_id, "Scene file does not exist: " + scene_path, "NOT_FOUND")
            return
        if not is_scene_file(scene_path):
            send_error(peer, cmd_id, "%s is not a scene (nor a file imported as one), so nothing was played" % scene_path, "NOT_A_SCENE")
            return
        EditorInterface.play_custom_scene(scene_path)
    else:
        # Without a main scene the editor only opens a dialog that asks a person for one.
        var main_scene: String = str(ProjectSettings.get_setting_with_override("application/run/main_scene"))
        if main_scene.is_empty():
            send_error(peer, cmd_id, "Nothing was played: the project has no main scene (application/run/main_scene), and the call names no scene", "NO_MAIN_SCENE")
            return
        if not ResourceLoader.exists(main_scene):
            send_error(peer, cmd_id, "Nothing was played: the project's main scene does not exist: " + main_scene, "NO_MAIN_SCENE")
            return
        EditorInterface.play_main_scene()

    send_success(peer, cmd_id, {
        "running": EditorInterface.is_playing_scene(),
        "scene": EditorInterface.get_playing_scene()
    })

func stop_project(peer: WebSocketPeer, cmd_id: String) -> void:
    EditorInterface.stop_playing_scene()
    send_success(peer, cmd_id, {"stopped": true})

func get_run_status(peer: WebSocketPeer, cmd_id: String) -> void:
    send_success(peer, cmd_id, {
        "running": EditorInterface.is_playing_scene(),
        "scene": EditorInterface.get_playing_scene()
    })

# --- Resources -------------------------------------------------------------------------

## True for a file Godot can open and play as a scene: a scene file, or one imported as a scene.
func is_scene_file(res_path: String) -> bool:
    var sidecar: String = res_path + ".import"
    if FileAccess.file_exists(sidecar):
        var config: ConfigFile = ConfigFile.new()
        return config.load(sidecar) == OK and str(config.get_value("remap", "type", "")) == "PackedScene"
    return res_path.get_extension().to_lower() in ResourceLoader.get_recognized_extensions_for_type("PackedScene")

func is_importable(res_path: String) -> bool:
    return res_path.get_extension().to_lower() in IMPORTED_EXTENSIONS or FileAccess.file_exists(res_path + ".import")

## EditorFileSystem.is_importing() does not exist in Godot 4.5, so it is only called where it
## is available. Calling it unguarded raises a script error that never sends a reply.
func is_import_running(fs: EditorFileSystem) -> bool:
    return fs.has_method("is_importing") and bool(fs.call("is_importing"))

## True when the editor's file system already has this file. reimport_files() on a path it
## has never scanned does not write a .import, and load() then fails.
func _filesystem_has(fs: EditorFileSystem, res_path: String) -> bool:
    var directory: EditorFileSystemDirectory = fs.get_filesystem_path(res_path.get_base_dir())
    if directory == null:
        return false
    return directory.find_file_index(res_path.get_file()) != -1

## Waits until scanning and importing have both been idle for a few frames, so a scan that
## starts the importer a moment later is not reported as finished. False on timeout.
func _wait_for_filesystem(fs: EditorFileSystem, timeout_msec: int) -> bool:
    var deadline: int = Time.get_ticks_msec() + timeout_msec
    var quiet: int = 0
    while Time.get_ticks_msec() < deadline:
        await get_tree().process_frame
        if fs.is_scanning() or is_import_running(fs):
            quiet = 0
            continue
        quiet += 1
        if quiet >= 3:
            return true
    return false

## Refreshes a loaded resource (a shader, a shader include, a .tres) from its changed file in
## place, so everything holding it sees the new data: a ShaderMaterial gets the new uniforms and
## defaults. Scenes are left to the editor, which asks before it reloads an open one. False when
## the editor has not loaded the file or the reload failed.
func _reload_loaded_resource(res_path: String) -> bool:
    if not ResourceLoader.has_cached(res_path):
        return false
    var cached: Resource = ResourceLoader.load(res_path)
    if cached == null or cached is PackedScene or cached is Script:
        return false
    var reloaded: Resource = ResourceLoader.load(res_path, "", ResourceLoader.CACHE_MODE_REPLACE)
    return reloaded == cached

## Gives a loaded script that has no open tab the source of its changed file, as the script
## editor does for an open one. False when the editor has not loaded it or it already matches.
func _reload_loaded_script(res_path: String) -> bool:
    if not ResourceLoader.has_cached(res_path):
        return false
    var script: Script = ResourceLoader.load(res_path) as Script
    if script == null:
        return false
    var file_text: String = FileAccess.get_file_as_string(res_path)
    if script.source_code == file_text:
        return false
    script.source_code = file_text
    script.reload(true)
    return true

func resave_resources(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var fs: EditorFileSystem = EditorInterface.get_resource_filesystem()

    if is_import_running(fs):
        send_error(peer, cmd_id, "A resource import is already in progress in the editor; retry once it finishes")
        return

    var requested: Array = params.get("paths", [])
    if requested.is_empty():
        # No specific paths: rescan the whole project. Without wait the scan keeps
        # running after this reply. With wait the reply is held until it finishes.
        var wait: bool = bool(params.get("wait", false))
        if not wait:
            fs.scan()
            send_success(peer, cmd_id, {"mode": "full_scan", "scanning": fs.is_scanning()})
            return
        var imported_paths: Array[String] = []
        var on_reimported := func(resources: PackedStringArray) -> void:
            for resource_path: String in resources:
                if not imported_paths.has(resource_path):
                    imported_paths.append(resource_path)
        fs.resources_reimported.connect(on_reimported)
        fs.scan()
        var finished: bool = await _wait_for_filesystem(fs, RESAVE_WAIT_MSEC)
        if fs.resources_reimported.is_connected(on_reimported):
            fs.resources_reimported.disconnect(on_reimported)
        send_success(peer, cmd_id, {
            "mode": "full_scan",
            "scanning": fs.is_scanning() or is_import_running(fs),
            "waited": true,
            "timed_out": not finished,
            "imported": imported_paths.size(),
        })
        return

    var to_reimport: PackedStringArray = PackedStringArray()
    var to_refresh: PackedStringArray = PackedStringArray()
    var unseen: PackedStringArray = PackedStringArray()
    var missing_paths: PackedStringArray = PackedStringArray()
    var invalid_paths: PackedStringArray = PackedStringArray()
    for item: Variant in requested:
        var res_path: String = to_res_path(str(item)) if item is String else ""
        if res_path.is_empty():
            invalid_paths.append(str(item))
        elif not FileAccess.file_exists(res_path):
            missing_paths.append(res_path)
        elif not _filesystem_has(fs, res_path):
            unseen.append(res_path)
        elif is_importable(res_path):
            to_reimport.append(res_path)
        else:
            to_refresh.append(res_path)

    var not_scanned: PackedStringArray = PackedStringArray()
    var timed_out: bool = false
    if not unseen.is_empty():
        for res_path: String in unseen:
            fs.update_file(res_path)
        var finished: bool = await _wait_for_filesystem(fs, RESAVE_WAIT_MSEC)
        var still: PackedStringArray = PackedStringArray()
        for res_path: String in unseen:
            if _filesystem_has(fs, res_path):
                if is_importable(res_path):
                    to_reimport.append(res_path)
                else:
                    to_refresh.append(res_path)
            else:
                still.append(res_path)
        # update_file does not see a directory the editor has never scanned. One scan does.
        if not still.is_empty():
            if not finished:
                timed_out = true
            else:
                fs.scan()
                finished = await _wait_for_filesystem(fs, RESAVE_WAIT_MSEC)
                if not finished:
                    timed_out = true
            for res_path: String in still:
                if _filesystem_has(fs, res_path):
                    if is_importable(res_path):
                        to_reimport.append(res_path)
                    else:
                        to_refresh.append(res_path)
                else:
                    not_scanned.append(res_path)

    if to_reimport.is_empty() and to_refresh.is_empty():
        if not not_scanned.is_empty():
            send_success(peer, cmd_id, {
                "mode": "not_scanned",
                "reimported": PackedStringArray(),
                "refreshed": PackedStringArray(),
                "not_scanned": not_scanned,
                "skipped_missing": missing_paths,
                "skipped_invalid": invalid_paths,
                "timed_out": timed_out,
            })
            return
        send_error(peer, cmd_id, "None of the given paths exist inside the project: " + ", ".join(missing_paths + invalid_paths))
        return

    # Unlike scan(), reimport_files() runs on the main thread and blocks
    # until it finishes, so the reimport is genuinely done by the time we
    # respond. Files that are not importable (scripts, scenes, resources) are
    # only refreshed in the editor's file system. A path is reimported only
    # once it is in the file system; otherwise it stays in not_scanned.
    if not to_reimport.is_empty():
        fs.reimport_files(to_reimport)
    for res_path in to_refresh:
        fs.update_file(res_path)
    # A script tab without unsaved changes follows its file; one with unsaved changes is kept
    # and listed, so the caller can ask the person.
    var reloaded_tabs: PackedStringArray = PackedStringArray()
    var unsaved_tabs: PackedStringArray = PackedStringArray()
    # update_file() does not touch a resource the editor has loaded, so a material keeps using
    # the shader it loaded before the file changed. Each loaded resource follows its file here.
    var reloaded_resources: PackedStringArray = PackedStringArray()
    for res_path: String in to_refresh:
        if res_path.get_extension() != "gd":
            if _reload_loaded_resource(res_path):
                reloaded_resources.append(res_path)
            continue
        var tab: Dictionary = _script_ops().tab_state(res_path, true)
        if bool(tab.get("reloaded", false)):
            reloaded_tabs.append(res_path)
        elif bool(tab.get("dirty", false)):
            unsaved_tabs.append(res_path)
        elif not bool(tab.get("open", false)) and _reload_loaded_script(res_path):
            reloaded_resources.append(res_path)

    var reimported: PackedStringArray = PackedStringArray()
    for res_path: String in to_reimport:
        if FileAccess.file_exists(res_path + ".import"):
            reimported.append(res_path)
        else:
            not_scanned.append(res_path)

    var mode: String = "reimport"
    if reimported.is_empty() and to_refresh.is_empty():
        mode = "not_scanned"
    elif reimported.is_empty():
        mode = "refresh"
    elif not to_refresh.is_empty() or not not_scanned.is_empty():
        mode = "mixed"
    send_success(peer, cmd_id, {
        "mode": mode,
        "reimported": reimported,
        "refreshed": to_refresh,
        "reloaded_tabs": reloaded_tabs,
        "unsaved_tabs": unsaved_tabs,
        "reloaded_resources": reloaded_resources,
        "not_scanned": not_scanned,
        "skipped_missing": missing_paths,
        "skipped_invalid": invalid_paths,
        "timed_out": timed_out,
    })

# --- Scene freshness ------------------------------------------------------------------

func _track_open_scenes() -> void:
    var open: PackedStringArray = EditorInterface.get_open_scenes()
    if open == _open_scene_paths:
        return
    for scene_path: String in open:
        if not _scene_sync_hash.has(scene_path):
            _scene_sync_hash[scene_path] = _file_hash(scene_path)
        # A scene a person opened is as it was on disk when it first shows up here, so edits
        # they make afterwards move the undo version past this baseline.
        if not _scene_undo_version.has(scene_path):
            var version: int = _undo_version(scene_path)
            if version >= 0:
                _scene_undo_version[scene_path] = version
    var stale: Array = []
    for key: Variant in _scene_sync_hash:
        if not open.has(String(key)):
            stale.append(key)
    for key: Variant in stale:
        _scene_sync_hash.erase(key)
        _scene_dirty.erase(key)
        _scene_undo_version.erase(key)
    _open_scene_paths = open

func _file_hash(scene_path: String) -> int:
    if not FileAccess.file_exists(scene_path):
        return 0
    return hash(FileAccess.get_file_as_bytes(scene_path))

func _index_open_scenes() -> void:
    _track_open_scenes()

func remember_scene_sync(scene_path: String) -> void:
    _scene_sync_hash[scene_path] = _file_hash(scene_path)
    _scene_dirty.erase(scene_path)
    _scene_undo_version[scene_path] = _undo_version(scene_path)
    if not _open_scene_paths.has(scene_path):
        _open_scene_paths.append(scene_path)

func mark_scene_dirty() -> void:
    var root: Node = EditorInterface.get_edited_scene_root()
    if root != null and not String(root.scene_file_path).is_empty():
        _scene_dirty[String(root.scene_file_path)] = true

## Reloads an already-open scene when the file bytes differ from the copy the editor
## loaded. A same-second edit still counts. Unsaved editor changes, including ones made
## by hand, need discard: true. A reload drops that scene's undo history.
func _reload_decision(scene_path: String, force: bool, discard: bool) -> Dictionary:
    var open: bool = EditorInterface.get_open_scenes().has(scene_path)
    if not open and not force:
        return {"reload": false}
    var disk: int = _file_hash(scene_path)
    var known: bool = _scene_sync_hash.has(scene_path)
    var changed: bool = known and int(_scene_sync_hash[scene_path]) != disk
    if not force and not changed:
        return {"reload": false}
    if not open:
        return {"reload": false}
    if _has_unsaved_changes(scene_path) and not discard:
        var state: String = "has unsaved editor changes and the file on disk has changed" if changed else "has unsaved editor changes, which a reload would lose"
        return {"error": "Scene '%s' %s. Save it, or open it again with discard: true to reload from disk. Reloading drops this scene's undo history." % [scene_path, state]}
    return {"reload": true}

func _has_unsaved_changes(scene_path: String) -> bool:
    if bool(_scene_dirty.get(scene_path, false)):
        return true
    if not _scene_undo_version.has(scene_path):
        return false
    var current: int = _undo_version(scene_path)
    var saved: int = int(_scene_undo_version[scene_path])
    if current < 0 or saved < 0:
        return false
    return current != saved

## res:// path of the scene in the active editor tab, or "" when no scene is open.
func _edited_scene_path() -> String:
    var root: Node = EditorInterface.get_edited_scene_root()
    return "" if root == null else String(root.scene_file_path)

func _open_scene_root(scene_path: String) -> Node:
    var open: PackedStringArray = EditorInterface.get_open_scenes()
    var idx: int = open.find(scene_path)
    if idx == -1:
        return null
    var roots: Array = EditorInterface.get_open_scene_roots()
    if idx < 0 or idx >= roots.size():
        return null
    return roots[idx]

func _undo_version(scene_path: String) -> int:
    var root: Node = _open_scene_root(scene_path)
    if root == null or undo_redo == null:
        return -1
    if not undo_redo.has_method("get_object_history_id") or not undo_redo.has_method("get_history_undo_redo"):
        return -1
    var history_id: int = undo_redo.get_object_history_id(root)
    var history: UndoRedo = undo_redo.get_history_undo_redo(history_id)
    if history == null:
        return -1
    return history.get_version()

# --- Replies ---------------------------------------------------------------------------

# --- Authoring ------------------------------------------------------------------------

## Creates the folders a new file needs. Returns "" when they exist afterwards, else the error text
## naming the folder.
func _ensure_folder(res_path: String) -> String:
    var folder: String = res_path.get_base_dir()
    var absolute: String = ProjectSettings.globalize_path(folder)
    if DirAccess.dir_exists_absolute(absolute):
        return ""
    var err: Error = DirAccess.make_dir_recursive_absolute(absolute)
    if err != OK or not DirAccess.dir_exists_absolute(absolute):
        return "Could not create the folder %s (%s)" % [folder, error_string(err)]
    return ""

func create_scene(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var scene_path: String = to_res_path(str(params.get("scene_path", "")))
    var root_type: String = str(params.get("root_type", "Node"))
    var root_name: String = str(params.get("root_name", "Root"))
    if scene_path.is_empty() or not scene_path.ends_with(".tscn"):
        send_error(peer, cmd_id, "scene_path must be a res:// path ending in .tscn")
        return
    if not _new_file_allowed(peer, cmd_id, scene_path):
        return
    if FileAccess.file_exists(scene_path):
        send_error(peer, cmd_id, "Scene already exists: " + scene_path, "EXISTS")
        return
    var made_folder: String = _ensure_folder(scene_path)
    if not made_folder.is_empty():
        send_error(peer, cmd_id, made_folder)
        return
    var created: Dictionary = instantiate_node(root_type)
    if created.has("error"):
        send_error(peer, cmd_id, created["error"])
        return
    var root: Node = created["node"]
    root.name = root_name if not root_name.is_empty() else "Root"
    var packed := PackedScene.new()
    var pack_err: Error = packed.pack(root)
    root.free()
    if pack_err != OK:
        send_error(peer, cmd_id, "Failed to pack scene: " + error_string(pack_err))
        return
    var save_err: Error = ResourceSaver.save(packed, scene_path)
    if save_err != OK:
        send_error(peer, cmd_id, "Failed to save scene: " + error_string(save_err), "WRITE_FAILED")
        return
    EditorInterface.get_resource_filesystem().update_file(scene_path)
    EditorInterface.open_scene_from_path(scene_path)
    remember_scene_sync(scene_path)
    send_success(peer, cmd_id, {"created": true, "scene_path": scene_path, "root_type": root_type})

func attach_script(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return
    var node_path: String = str(params.get("node_path", "."))
    var target: Node = find_scene_node(root, node_path)
    if target == null:
        send_error(peer, cmd_id, "Node not found at path: " + node_path, "NOT_FOUND")
        return
    var guard: Dictionary = editable_instances_or_error(peer, cmd_id, root, target, params)
    if guard.is_empty():
        return
    var locked: Array[Node] = guard["locked"]
    var script_path: String = str(params.get("script_path", ""))
    var script: Script = null
    if not script_path.is_empty() and script_path != "null":
        script_path = to_res_path(script_path)
        if script_path.is_empty() or not FileAccess.file_exists(script_path):
            send_error(peer, cmd_id, "Script file does not exist: " + str(params.get("script_path", "")), "NOT_FOUND")
            return
        script = load(script_path) as Script
        if script == null:
            send_error(peer, cmd_id, "File is not a script: " + script_path)
            return
        var misfit: String = script_misfit(target, script)
        if not misfit.is_empty():
            send_error(peer, cmd_id, "The script was not attached: " + misfit)
            return
    if undo_redo != null:
        undo_redo.create_action("Attach Script", UndoRedo.MERGE_DISABLE, root)
        undo_redo.add_do_property(target, "script", script)
        undo_redo.add_undo_property(target, "script", target.get_script())
        add_make_editable(root, locked)
        undo_redo.commit_action()
    else:
        make_editable_now(root, locked)
        target.set_script(script)
    mark_scene_dirty()
    var answer: Dictionary = {"node_path": node_path, "script_path": script_path}
    report_script_problem(answer, script)
    if not locked.is_empty():
        answer["made_editable"] = editable_paths(root, locked)
    send_success(peer, cmd_id, answer)

## The script commands keep their logic in editor/script_ops.gd; this only checks the path.
func read_script(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _script_command_path(peer, cmd_id, params)
    if res_path.is_empty():
        return
    var result: Dictionary = _script_ops().read(res_path)
    if result.has("error"):
        send_error(peer, cmd_id, str(result["error"]))
        return
    send_success(peer, cmd_id, result)

func edit_script(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _script_command_path(peer, cmd_id, params)
    if res_path.is_empty():
        return
    for key: String in ["old_text", "new_text"]:
        if not params.has(key):
            send_error(peer, cmd_id, "Missing %s. Pass the fragment to replace as old_text and its replacement as new_text." % key)
            return
    var result: Dictionary = _script_ops().edit(res_path, str(params["old_text"]), str(params["new_text"]), str(params.get("version", "")))
    if result.has("error"):
        send_error(peer, cmd_id, str(result["error"]))
        return
    send_success(peer, cmd_id, result)

## Reports the script tab of a file and, with reload, gives an unmodified stale tab the file's text.
func script_tab(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _script_command_path(peer, cmd_id, params)
    if res_path.is_empty():
        return
    var result: Dictionary = _script_ops().tab_state(res_path, bool(params.get("reload", false)))
    if result.has("error"):
        send_error(peer, cmd_id, str(result["error"]))
        return
    send_success(peer, cmd_id, result)

## The res:// path of the script_path parameter, or "" after an error reply was sent.
func _script_command_path(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> String:
    var raw: String = str(params.get("script_path", "")).strip_edges()
    if raw.is_empty():
        send_error(peer, cmd_id, "Missing script_path. Pass a res:// path to a .gd script.")
        return ""
    var res_path: String = to_res_path(raw)
    if res_path.is_empty():
        send_error(peer, cmd_id, "script_path must be a path inside the project (res://...): " + raw)
        return ""
    return res_path

func _script_ops() -> RefCounted:
    if _script_ops_instance == null:
        _script_ops_instance = (load(SCRIPT_OPS_PATH) as GDScript).new() as RefCounted
    return _script_ops_instance

## Reads or changes a file's import parameters as the Import dock does: the [params] section of
## its .import file is edited (editor/import_ops.gd), then the file is reimported through the
## editor's file system, which rewrites the sidecar and reloads the imported resource. A refusal
## is a success answer with "error" (a code), the same codes as the server's headless runner.
## A new importer (the dock's "Import As") makes another resource type, so a loaded copy of the
## old one is replaced in the resource cache, as the dock does.
func import_params(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = to_res_path(str(params.get("path", "")))
    if res_path.is_empty() or not FileAccess.file_exists(res_path):
        send_error(peer, cmd_id, "Not a file inside the project: " + str(params.get("path", "")))
        return
    var import_file: String = res_path + ".import"
    if not FileAccess.file_exists(import_file):
        send_success(peer, cmd_id, {"error": "NO_IMPORT", "path": res_path})
        return
    if str(params.get("action", "get")) == "get":
        send_success(peer, cmd_id, ImportOps.describe(import_file))
        return
    var fs: EditorFileSystem = EditorInterface.get_resource_filesystem()
    if is_import_running(fs):
        send_error(peer, cmd_id, "A resource import is already in progress in the editor; retry once it finishes")
        return
    var request: Dictionary = {"params": params.get("params", {}), "importer": str(params.get("importer", ""))}
    var copy_from: String = str(params.get("copy_from", ""))
    if not copy_from.is_empty():
        var source: String = to_res_path(copy_from)
        if source.is_empty() or not FileAccess.file_exists(source + ".import"):
            send_success(peer, cmd_id, {"error": "NO_IMPORT", "path": copy_from})
            return
        request["copy_from"] = source + ".import"
    var result: Dictionary = ImportOps.change(import_file, request)
    if result.has("error"):
        send_success(peer, cmd_id, result)
        return
    var reimported: bool = false
    var changed: Array = result.get("changed", [])
    var importer_changed: bool = bool(result.get("importer_changed", false))
    if bool(params.get("reimport", true)) and (importer_changed or not changed.is_empty()):
        # reimport_files() skips a file the editor has never scanned, so it is scanned first.
        if not _filesystem_has(fs, res_path):
            fs.update_file(res_path)
            await _wait_for_filesystem(fs, RESAVE_WAIT_MSEC)
        # Runs on the main thread and returns once the file is imported, as the dock's Reimport.
        fs.reimport_files(PackedStringArray([res_path]))
        reimported = true
    result["reimported"] = reimported
    var after: Dictionary = ImportOps.describe(import_file)
    result["after"] = after
    # Godot takes the file type's default importer for a name it does not have. The server then puts
    # the former settings back, so the loaded resource stays the one they make.
    if reimported and importer_changed and after.get("importer", "") == result.get("importer", ""):
        result["replaced_loaded"] = _replace_cached_import(res_path, str(after.get("type", "")))
    send_success(peer, cmd_id, result)

## Puts the newly imported resource of res_path in the resource cache when the cached one is of
## another class, so a later load gets the new type. Answers whether a loaded copy was replaced;
## a scene still holding the old resource keeps it until it is reopened.
func _replace_cached_import(res_path: String, imported_type: String) -> bool:
    if imported_type.is_empty() or not ResourceLoader.has_cached(res_path):
        return false
    var cached: Resource = ResourceLoader.get_cached_ref(res_path)
    if cached != null and cached.is_class(imported_type):
        return false
    var fresh: Resource = ResourceLoader.load(res_path, "", ResourceLoader.CACHE_MODE_IGNORE)
    if fresh == null:
        return false
    fresh.take_over_path(res_path)
    return true

## The shader commands keep their logic in editor/shader_ops.gd; these only check the parameters.
func create_shader(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _shader_command_path(peer, cmd_id, params)
    if res_path.is_empty():
        return
    if not params.has("code"):
        send_error(peer, cmd_id, "Missing code. Pass the whole shader source as code.")
        return
    if not _new_file_allowed(peer, cmd_id, res_path):
        return
    _send_result(peer, cmd_id, _shader_ops().create(res_path, str(params["code"]), bool(params.get("overwrite", false))))

func read_shader(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _shader_command_path(peer, cmd_id, params)
    if res_path.is_empty():
        return
    _send_result(peer, cmd_id, _shader_ops().read(res_path))

func edit_shader(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _shader_command_path(peer, cmd_id, params)
    if res_path.is_empty():
        return
    for key: String in ["old_text", "new_text"]:
        if not params.has(key):
            send_error(peer, cmd_id, "Missing %s. Pass the fragment to replace as old_text and its replacement as new_text." % key)
            return
    _send_result(peer, cmd_id, await _shader_ops().edit(res_path, str(params["old_text"]), str(params["new_text"]), str(params.get("version", ""))))

## The res:// path of the shader_path parameter, or "" after an error reply was sent.
func _shader_command_path(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> String:
    var raw: String = str(params.get("shader_path", "")).strip_edges()
    if raw.is_empty():
        send_error(peer, cmd_id, "Missing shader_path. Pass a res:// path to a .gdshader or .gdshaderinc file.")
        return ""
    var res_path: String = to_res_path(raw)
    if res_path.is_empty():
        send_error(peer, cmd_id, "shader_path must be a path inside the project (res://...): " + raw)
        return ""
    return res_path

func _send_result(peer: WebSocketPeer, cmd_id: String, result: Dictionary) -> void:
    if result.has("error"):
        send_error(peer, cmd_id, str(result["error"]))
        return
    send_success(peer, cmd_id, result)

## Deletes project files with their companions, closing their tabs; see editor/file_ops.gd.
func delete_files(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    _send_result(peer, cmd_id, _file_ops().call("delete", self, params))

## True when a new file may be made at res_path; otherwise false, after an error reply was sent.
func _new_file_allowed(peer: WebSocketPeer, cmd_id: String, res_path: String) -> bool:
    var problem: String = _file_ops().call("new_file_problem", res_path)
    if not problem.is_empty():
        send_error(peer, cmd_id, problem)
    return problem.is_empty()

## Moves and deletions of project files; see editor/file_ops.gd.
func _file_ops() -> RefCounted:
    if _file_ops_instance == null:
        _file_ops_instance = (load(FILE_OPS_PATH) as GDScript).new() as RefCounted
    return _file_ops_instance

func _shader_ops() -> RefCounted:
    if _shader_ops_instance == null:
        _shader_ops_instance = (load(SHADER_OPS_PATH) as GDScript).new() as RefCounted
    return _shader_ops_instance

func connect_signal(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return
    var source_path: String = str(params.get("node_path", "."))
    var target_path: String = str(params.get("target_path", source_path))
    var source: Node = find_scene_node(root, source_path)
    var target: Node = find_scene_node(root, target_path)
    var signal_name: String = str(params.get("signal_name", ""))
    var method_name: String = str(params.get("method", ""))
    if source == null or target == null:
        send_error(peer, cmd_id, "Signal source or target node was not found in the edited scene", "NOT_FOUND")
        return
    if not source.has_signal(signal_name):
        send_error(peer, cmd_id, "Node has no signal '%s'" % signal_name)
        return
    if not method_name.is_valid_identifier():
        send_error(peer, cmd_id, "Method name must be an identifier")
        return
    if not target.has_method(method_name):
        send_error(peer, cmd_id, "Node '%s' has no method '%s'; attach a script that defines it first" % [target_path, method_name])
        return
    var mismatch: String = _signal_mismatch(source, signal_name, target, method_name)
    # A script may emit a signal it declared without parameters with any arguments.
    var loose: bool = _signal_argument_count(source, signal_name) == 0 and not ClassDB.class_has_signal(source.get_class(), signal_name)
    if not mismatch.is_empty() and not loose:
        send_error(peer, cmd_id, mismatch + ". Every emission would fail: give the method the signal's arguments")
        return
    var callable := Callable(target, method_name)
    if source.is_connected(signal_name, callable):
        send_error(peer, cmd_id, "Signal '%s' is already connected to '%s'" % [signal_name, method_name])
        return
    # A connection is saved with its source, so only the source's instances matter.
    var guard: Dictionary = editable_instances_or_error(peer, cmd_id, root, source, params)
    if guard.is_empty():
        return
    var locked: Array[Node] = guard["locked"]
    if undo_redo != null:
        undo_redo.create_action("Connect Signal", UndoRedo.MERGE_DISABLE, root)
        undo_redo.add_do_method(source, "connect", signal_name, callable, CONNECT_PERSIST)
        undo_redo.add_undo_method(source, "disconnect", signal_name, callable)
        add_make_editable(root, locked)
        undo_redo.commit_action()
    else:
        make_editable_now(root, locked)
        source.connect(signal_name, callable, CONNECT_PERSIST)
    mark_scene_dirty()
    var answer: Dictionary = {"signal": signal_name, "method": method_name}
    if not mismatch.is_empty():
        answer["warning"] = mismatch + ". The call works only if the script emits the signal with matching arguments"
    if not locked.is_empty():
        answer["made_editable"] = editable_paths(root, locked)
    send_success(peer, cmd_id, answer)

func _signal_argument_count(source: Object, signal_name: String) -> int:
    for info: Dictionary in source.get_signal_list():
        if str(info.get("name", "")) == signal_name:
            return (info.get("args", []) as Array).size()
    return 0

## Why `method_name` cannot take the arguments `signal_name` sends; empty when it can. A method
## may be listed more than once (an override and what it overrides): one that fits is enough,
## because an override takes at least what the overridden method takes.
func _signal_mismatch(source: Object, signal_name: String, target: Object, method_name: String) -> String:
    var sent: int = _signal_argument_count(source, signal_name)
    var fewest: int = -1
    var most: int = 0
    for info: Dictionary in target.get_method_list():
        if str(info.get("name", "")) != method_name:
            continue
        if int(info.get("flags", 0)) & METHOD_FLAG_VARARG:
            return ""
        var accepted: int = (info.get("args", []) as Array).size()
        var required: int = accepted - (info.get("default_args", []) as Array).size()
        if sent >= required and sent <= accepted:
            return ""
        fewest = required if fewest < 0 else mini(fewest, required)
        most = maxi(most, accepted)
    if fewest < 0:
        return ""
    var takes: String = "no arguments" if most == 0 else ("1 argument" if most == 1 else "%d arguments" % most)
    if fewest != most:
        takes = "%d to %d arguments" % [fewest, most]
    return "Signal '%s' sends %d argument(s), but method '%s' takes %s" % [signal_name, sent, method_name, takes]

func list_signals(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var root: Node = scene_root_or_error(peer, cmd_id)
    if root == null:
        return
    var node: Node = find_scene_node(root, str(params.get("node_path", ".")))
    if node == null:
        send_error(peer, cmd_id, "Node not found", "NOT_FOUND")
        return
    var signals: Array = []
    for info: Dictionary in node.get_signal_list():
        var signal_name := str(info.get("name", ""))
        var connections: Array = []
        for connection: Dictionary in node.get_signal_connection_list(signal_name):
            var callable: Callable = connection.get("callable", Callable())
            if not callable.is_valid():
                continue
            # Only connections to nodes of the edited scene; the editor's own panels listen to
            # many signals and are not the scene's business.
            var target: Object = callable.get_object()
            if not target is Node:
                continue
            if target != root and not root.is_ancestor_of(target as Node):
                continue
            connections.append({"target": str(root.get_path_to(target as Node)), "method": callable.get_method()})
        signals.append({"name": signal_name, "connections": connections})
    send_success(peer, cmd_id, {"signals": signals})

func create_resource(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var resource_path: String = to_res_path(str(params.get("resource_path", "")))
    var resource_class: String = str(params.get("class_name", ""))
    if resource_path.is_empty():
        send_error(peer, cmd_id, "resource_path must be a res:// path")
        return
    if not _new_file_allowed(peer, cmd_id, resource_path):
        return
    # Saving over a file would replace it, also one the editor has open, without a way back.
    if FileAccess.file_exists(resource_path):
        send_error(peer, cmd_id, "File already exists: " + resource_path, "EXISTS")
        return
    if not (resource_path.ends_with(".tres") or resource_path.ends_with(".res")):
        send_error(peer, cmd_id, "resource_path must end in .tres or .res")
        return
    if not ClassDB.class_exists(resource_class) or not ClassDB.can_instantiate(resource_class) or not ClassDB.is_parent_class(resource_class, "Resource"):
        send_error(peer, cmd_id, "Unknown resource class: " + resource_class)
        return
    var made_folder: String = _ensure_folder(resource_path)
    if not made_folder.is_empty():
        send_error(peer, cmd_id, made_folder)
        return
    var resource: Resource = ClassDB.instantiate(resource_class)
    var save_err: Error = ResourceSaver.save(resource, resource_path)
    if save_err != OK:
        send_error(peer, cmd_id, "Failed to save resource: " + error_string(save_err), "WRITE_FAILED")
        return
    EditorInterface.get_resource_filesystem().update_file(resource_path)
    send_success(peer, cmd_id, {"resource_path": resource_path, "class_name": resource_class})

## Changes properties of a resource saved in its own .tres or .res file and saves it, as one
## undoable action: the loaded copy every open scene uses changes with it, and undo and redo save
## the file again. Every value is converted and tried first, so a refused one changes nothing.
func set_resource_properties(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var resource_path: String = to_res_path(str(params.get("resource_path", "")))
    if resource_path.is_empty():
        send_error(peer, cmd_id, "resource_path must be a res:// path inside the project")
        return
    var properties: Dictionary = params.get("properties", {})
    var plan: Dictionary = PropertyValues.plan_resource_change(resource_path, properties)
    if plan.has("error"):
        send_error(peer, cmd_id, str(plan["error"]))
        return
    var resource: Resource = plan["resource"]
    var values: Dictionary = plan["values"]
    var before: Dictionary = plan["before"]
    var saved: Error = _store_resource_values(resource, values, before)
    if saved != OK:
        send_error(peer, cmd_id, "No properties were changed: saving %s failed (%s). Check that the file is writable." % [resource_path, error_string(saved)])
        return
    if undo_redo != null:
        # Already applied and saved above, so the action is registered without running it again.
        undo_redo.create_action("Set Properties on " + resource_path.get_file(), UndoRedo.MERGE_DISABLE, resource)
        undo_redo.add_do_method(self, "_store_resource_values", resource, values, before)
        undo_redo.add_undo_method(self, "_store_resource_values", resource, before, values)
        undo_redo.commit_action(false)
    send_success(peer, cmd_id, {
        "resource_path": resource_path,
        "class": resource.get_class(),
        "changed": PropertyValues.resource_change_report(resource, values, before),
        "saved": true,
        "undoable": undo_redo != null,
    })

## Sets values on a resource file's loaded copy and saves the file (also for undo and redo); the
## old values come back when the save fails.
func _store_resource_values(resource: Resource, values: Dictionary, before: Dictionary) -> Error:
    var saved: Error = PropertyValues.store_resource_values(resource, values, before)
    if saved == OK:
        EditorInterface.get_resource_filesystem().update_file(resource.resource_path)
    else:
        push_error("Godot MCP: saving %s failed: %s" % [resource.resource_path, error_string(saved)])
    return saved

const SETTING_KEY_CHARS: String = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_/.-"

func _is_setting_key(key: String) -> bool:
    if key.is_empty() or not key.contains("/"):
        return false
    for part: String in key.split("/"):
        if part.is_empty() or part == "." or part == "..":
            return false
    for character: String in key:
        if not SETTING_KEY_CHARS.contains(character):
            return false
    return true

## A setting under this prefix that is neither stored nor defined is an importer's defaults: a
## Dictionary of import options, as the Import dock's "Set as Default" stores it.
const IMPORTER_DEFAULTS: String = "importer_defaults/"

## The setting whose type governs `key`: the key itself when the engine or the project has it, or,
## for a feature override (`name.mobile`), the base setting it overrides. "" when neither exists,
## so a setting the engine does not define keeps the type of the value (as the server's file
## fallback does).
func _defined_setting_key(key: String) -> String:
    if ProjectSettings.has_setting(key):
        return key
    var last: String = key.get_slice("/", key.get_slice_count("/") - 1)
    if last.contains("."):
        var base: String = key.substr(0, key.rfind("."))
        if ProjectSettings.has_setting(base):
            return base
    return ""

## The value of a setting whose type is not a string, number or boolean, from what the caller
## sent, or null when it does not give that type: a JSON object or array for a Dictionary or an
## Array (see _setting_from_json), a JSON array for a packed array, an HTML color or color name
## for a Color, a name for a StringName or NodePath, otherwise the text project.godot stores
## (`Vector2i(1152, 648)`, `{"key": 1}`), which must start the way that type is written, use no
## constructor but built-in types and parse to that type. An Object is never created.
## The server's file fallback runs the same rules (SETTING_TYPE_SCRIPT in src/cli_runner.rs).
func _setting_from_value(value: Variant, type: int) -> Variant:
    if (type == TYPE_DICTIONARY or type == TYPE_ARRAY) and typeof(value) == type:
        return _setting_from_json(value)
    if value is Array and PropertyValues.PACKED_ELEMENTS.has(type):
        return PropertyValues.packed_array_from(type, value).get("value")
    if not value is String:
        return null
    var text: String = (value as String).strip_edges()
    match type:
        TYPE_COLOR:
            var missing: Color = Color(-1, -1, -1, -1)
            var color: Color = Color.from_string(text, missing)
            if color != missing:
                return color
        TYPE_STRING_NAME:
            return StringName(value)
        TYPE_NODE_PATH:
            return NodePath(value)
    if type == TYPE_OBJECT or not _setting_text_opens_as(text, type) or not PropertyValues.text_builds_no_object(text):
        return null
    var parsed: Variant = str_to_var(text)
    if typeof(parsed) == type:
        return parsed
    return null

## Whether text starts the way project.godot writes a value of type.
func _setting_text_opens_as(text: String, type: int) -> bool:
    if type == TYPE_DICTIONARY:
        return text.begins_with("{") or text.begins_with("Dictionary[")
    if type == TYPE_ARRAY:
        return text.begins_with("[") or text.begins_with("Array[")
    return text.begins_with(type_string(type) + "(")

## A JSON value as a setting holds it: a whole number becomes an int (JSON does not tell 3 from
## 3.0, as with new metadata in set_node_properties), arrays and objects are converted entry by
## entry, anything else is kept.
func _setting_from_json(value: Variant) -> Variant:
    if value is Dictionary:
        var entries: Dictionary = {}
        for entry_key: Variant in value:
            entries[entry_key] = _setting_from_json(value[entry_key])
        return entries
    if value is Array:
        var items: Array = []
        for item: Variant in value:
            items.append(_setting_from_json(item))
        return items
    if typeof(value) == TYPE_FLOAT:
        var number: float = value
        if is_finite(number) and number == floorf(number) and absf(number) <= PropertyValues.MAX_EXACT_WHOLE:
            return int(number)
    return value

func _setting_type_refusal(type: int) -> String:
    if type == TYPE_COLOR:
        return "This setting expects a Color: send an HTML color such as \"#102b38\" or \"#102b38ff\", or a color name such as \"white\""
    var type_name: String = type_string(type)
    if type == TYPE_DICTIONARY:
        return "This setting expects a Dictionary: send a JSON object, or a string holding the text project.godot stores, such as {\"key\": 1}. An Object is never created."
    if type == TYPE_ARRAY:
        return "This setting expects a Array: send a JSON array, or a string holding the text project.godot stores, such as [1, \"two\"]. An Object is never created."
    if type >= TYPE_PACKED_BYTE_ARRAY and type < TYPE_MAX:
        return "This setting expects a %s: send a JSON array of its elements, or a string holding the text project.godot stores, such as \"%s(...)\"" % [type_name, type_name]
    return "This setting expects a %s: send it as a string the way project.godot stores it, such as \"%s(...)\". Change settings of other types in the editor's Project Settings." % [type_name, type_name]

## The value to store for a setting of the type of `current`, or an error. The value must have
## that type: a wrong type would be written to project.godot and fail at the next load.
func _coerce_setting(current: Variant, value: Variant) -> Dictionary:
    var type: int = typeof(current)
    match type:
        TYPE_STRING:
            if value is String:
                return {"value": value}
        TYPE_BOOL:
            if value is bool:
                return {"value": value}
        TYPE_INT:
            var whole: Dictionary = PropertyValues.whole_number(value)
            if not whole.is_empty():
                return whole
        TYPE_FLOAT:
            if (value is float or value is int) and not value is bool:
                return {"value": float(value)}
        _:
            var converted: Variant = _setting_from_value(value, type)
            if converted != null:
                return {"value": converted}
            return {"error": _setting_type_refusal(type)}
    return {"error": "This setting expects a %s; a value of another type is not stored. Change settings of other types in the editor's Project Settings." % type_string(type).to_lower()}

## Whether the engine (or a plugin, with an initial value) defines `key` itself, so its type is
## fixed whatever project.godot stores. A project's own setting, such as shader_globals/<name>,
## has no default. The server's file fallback asks the same (`defined` in SETTING_TYPE_SCRIPT).
func _setting_has_default(key: String) -> bool:
    if key.begins_with(IMPORTER_DEFAULTS):
        return true
    var governing: String = _defined_setting_key(key)
    if governing.is_empty():
        return false
    return ProjectSettings.property_get_revert(governing) != null

## A value text as project.godot holds one, parsed: {"value"}, or {"error"} when it uses a
## constructor that is not a built-in type (no Object is created, no Resource loaded), does not
## parse, or is null. The server's file fallback runs the same rules (`_parse_text`).
func _setting_from_text(raw: String) -> Dictionary:
    var text: String = raw.strip_edges()
    if text.is_empty():
        return {"error": "value_text is empty: give a value as project.godot stores it, such as Vector2i(1152, 648) or {\"key\": 1}"}
    if text.begins_with("Object(") or not PropertyValues.text_builds_no_object(text):
        return {"error": "value_text uses a constructor that is not a built-in type (an Object or a Resource) or a ; comment; only built-in types such as Vector4(0, 1, 0, 0) or Color(1, 1, 1, 1) are parsed"}
    var parsed: Variant = str_to_var(text)
    if parsed == null:
        return {"error": "value_text is not a value Godot can read: give it as project.godot stores it, such as Vector2i(1152, 648), \"text\" or {\"key\": Vector4(0, 1, 0, 0)}; to remove the setting pass remove: true"}
    return {"value": parsed}

func _reported_setting(value: Variant) -> Variant:
    if value != null and not (value is String or value is bool or value is int or value is float):
        return str(value)
    return value

func set_project_setting(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var key: String = str(params.get("key", ""))
    if not _is_setting_key(key):
        send_error(peer, cmd_id, "key must start with a section and use only letters, digits and _ / . -, like application/config/name")
        return
    var remove: bool = params.get("remove", false) == true
    var replace_type: bool = params.get("replace_type", false) == true
    var has_text: bool = params.get("value_text") != null
    var value: Variant = params.get("value")
    if int(remove) + int(has_text) + int(value != null) != 1:
        send_error(peer, cmd_id, "Pass exactly one of value, value_text and remove: true")
        return
    var previous: Variant = null
    if ProjectSettings.has_setting(key):
        previous = ProjectSettings.get_setting(key)
    if remove:
        if previous == null:
            send_success(peer, cmd_id, {"key": key, "removed": false, "previous": null})
            return
        # A setting with a default returns to it (and is no longer saved); any other is erased.
        ProjectSettings.set_setting(key, ProjectSettings.property_get_revert(key))
        var removed_err: Error = ProjectSettings.save()
        if removed_err != OK:
            ProjectSettings.set_setting(key, previous)
            send_error(peer, cmd_id, "Failed to save project settings: " + error_string(removed_err), "WRITE_FAILED")
            return
        send_success(peer, cmd_id, {"key": key, "removed": true, "previous": _reported_setting(previous)})
        return
    var governing: String = _defined_setting_key(key)
    var current: Variant = null
    if not governing.is_empty():
        current = ProjectSettings.get_setting(governing)
    elif key.begins_with(IMPORTER_DEFAULTS):
        current = {}
    # With replace_type a setting without a default takes the type of the new value.
    if replace_type and not _setting_has_default(key):
        current = null
    if has_text:
        var parsed: Dictionary = _setting_from_text(str(params["value_text"]))
        if parsed.has("error"):
            send_error(peer, cmd_id, "'%s' was not changed: %s" % [key, parsed["error"]])
            return
        value = parsed["value"]
        if current != null and typeof(current) == TYPE_FLOAT and typeof(value) == TYPE_INT:
            value = float(value)
        if current != null and typeof(value) != typeof(current):
            if _setting_has_default(key):
                send_error(peer, cmd_id, "'%s' is a %s setting of the engine; value_text gives a %s, which is not stored. Give value_text as a %s, as project.godot stores one." % [key, type_string(typeof(current)), type_string(typeof(value)), type_string(typeof(current))])
            else:
                send_error(peer, cmd_id, "'%s' holds a %s; value_text gives a %s, which is not stored without replace_type. Pass replace_type: true to replace the stored value (the engine does not define this setting), or remove it with remove: true." % [key, type_string(typeof(current)), type_string(typeof(value))])
            return
    elif current != null:
        if not (value is String or value is bool or value is int or value is float or value is Array or value is Dictionary):
            send_error(peer, cmd_id, "value must be a string, number, boolean, array or object")
            return
        var coerced: Dictionary = _coerce_setting(current, value)
        if coerced.has("error"):
            var hint: String = ""
            if not _setting_has_default(key):
                hint = " For a Godot value such as a Vector4 pass value_text; pass replace_type: true to store a value of another type, or remove: true to remove the setting."
            send_error(peer, cmd_id, "'%s': %s%s" % [key, coerced["error"], hint], "SETTING_TYPE")
            return
        value = coerced["value"]
    elif value is Array or value is Dictionary:
        value = _setting_from_json(value)
    elif not (value is String or value is bool or value is int or value is float):
        send_error(peer, cmd_id, "value must be a string, number, boolean, array or object")
        return
    ProjectSettings.set_setting(key, value)
    var err: Error = ProjectSettings.save()
    if err != OK:
        ProjectSettings.set_setting(key, previous)
        send_error(peer, cmd_id, "Failed to save project settings: " + error_string(err), "WRITE_FAILED")
        return
    send_success(peer, cmd_id, {"key": key, "saved": true, "type": type_string(typeof(value)), "previous": _reported_setting(previous)})

func get_project_settings(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var prefix: String = str(params.get("prefix", ""))
    var values: Dictionary = {}
    var count := 0
    for info: Dictionary in ProjectSettings.get_property_list():
        var key := str(info.get("name", ""))
        if not key.contains("/"):
            continue
        if not prefix.is_empty() and not key.begins_with(prefix):
            continue
        if not ProjectSettings.has_setting(key):
            continue
        values[key] = str(ProjectSettings.get_setting(key))
        count += 1
        if count >= 200:
            break
    send_success(peer, cmd_id, {"settings": values, "truncated": count >= 200})

# --- Input map -------------------------------------------------------------------------

const INPUT_PREFIX: String = "input/"
## What the editor's Input Map panel gives a new action.
const DEFAULT_DEADZONE: float = 0.2
## Characters the editor's Input Map panel refuses in an action name.
const ACTION_NAME_FORBIDDEN: String = "/:=\\\""
const MAX_ACTION_NAME: int = 128
const MOUSE_BUTTON_NAMES: Dictionary = {
    "left": MOUSE_BUTTON_LEFT,
    "right": MOUSE_BUTTON_RIGHT,
    "middle": MOUSE_BUTTON_MIDDLE,
    "wheel_up": MOUSE_BUTTON_WHEEL_UP,
    "wheel_down": MOUSE_BUTTON_WHEEL_DOWN,
    "wheel_left": MOUSE_BUTTON_WHEEL_LEFT,
    "wheel_right": MOUSE_BUTTON_WHEEL_RIGHT,
    "xbutton1": MOUSE_BUTTON_XBUTTON1,
    "xbutton2": MOUSE_BUTTON_XBUTTON2,
}

func _is_action_name(action: String) -> bool:
    if action.strip_edges().is_empty() or action.length() > MAX_ACTION_NAME:
        return false
    for character: String in action:
        var code: int = character.unicode_at(0)
        if ACTION_NAME_FORBIDDEN.contains(character) or code < 32 or code == 127:
            return false
    return true

## The action stored under input/<name> ({"deadzone", "events"}), or {} when there is none.
func _stored_action(action: String) -> Dictionary:
    var key: String = INPUT_PREFIX + action
    if not ProjectSettings.has_setting(key):
        return {}
    var stored: Variant = ProjectSettings.get_setting(key)
    if not stored is Dictionary:
        return {}
    return stored

func _is_number(value: Variant) -> bool:
    return (value is int or value is float) and not value is bool

func _spec_flag(spec: Dictionary, key: String, default_value: bool) -> bool:
    var value: Variant = spec.get(key, default_value)
    return value if value is bool else default_value

## An event as the tools report it. Two events are the same when their descriptions without
## "text" are equal.
func _describe_event(event: InputEvent) -> Dictionary:
    if event is InputEventKey:
        var key_event: InputEventKey = event
        var physical: bool = key_event.physical_keycode != KEY_NONE
        var code: Key = key_event.physical_keycode if physical else key_event.keycode
        return {
            "type": "key",
            "key": OS.get_keycode_string(code),
            "physical": physical,
            "shift": key_event.shift_pressed,
            "ctrl": key_event.ctrl_pressed,
            "alt": key_event.alt_pressed,
            "meta": key_event.meta_pressed,
            "text": key_event.as_text(),
        }
    if event is InputEventMouseButton:
        var mouse_event: InputEventMouseButton = event
        var button: Variant = int(mouse_event.button_index)
        for button_name: String in MOUSE_BUTTON_NAMES:
            if int(MOUSE_BUTTON_NAMES[button_name]) == int(mouse_event.button_index):
                button = button_name
        return {"type": "mouse_button", "button": button, "text": mouse_event.as_text()}
    if event is InputEventJoypadButton:
        var pad_button: InputEventJoypadButton = event
        return {"type": "joypad_button", "button": int(pad_button.button_index), "device": pad_button.device, "text": pad_button.as_text()}
    if event is InputEventJoypadMotion:
        var pad_motion: InputEventJoypadMotion = event
        return {"type": "joypad_motion", "axis": int(pad_motion.axis), "axis_value": signf(pad_motion.axis_value), "device": pad_motion.device, "text": pad_motion.as_text()}
    return {"type": event.get_class(), "text": event.as_text()}

func _event_identity(event: InputEvent) -> Dictionary:
    var described: Dictionary = _describe_event(event)
    described.erase("text")
    return described

## The InputEvent a spec asks for as {"event"}, or {"error"}. Events apply to all devices
## (device -1) unless a joypad spec names one, as the editor's Input Map panel makes them.
func _event_from_spec(spec: Variant) -> Dictionary:
    if not spec is Dictionary:
        return {"error": "each event must be an object with a type"}
    var data: Dictionary = spec
    var kind: String = str(data.get("type", ""))
    var device: int = -1
    var raw_device: Variant = data.get("device", -1)
    if _is_number(raw_device):
        device = int(raw_device)
    match kind:
        "key":
            var key_name: String = str(data.get("key", "")).strip_edges()
            var code: Key = OS.find_keycode_from_string(key_name) if not key_name.is_empty() else KEY_NONE
            if code == KEY_NONE or (code & KEY_MODIFIER_MASK) != 0:
                return {"error": "Unknown key '%s': use one key name such as E, Space, Up, Escape or F1, and pass modifiers as shift, ctrl, alt or meta" % key_name}
            var key_event := InputEventKey.new()
            key_event.device = -1
            if _spec_flag(data, "physical", true):
                key_event.physical_keycode = code
            else:
                key_event.keycode = code
            key_event.shift_pressed = _spec_flag(data, "shift", false)
            key_event.ctrl_pressed = _spec_flag(data, "ctrl", false)
            key_event.alt_pressed = _spec_flag(data, "alt", false)
            key_event.meta_pressed = _spec_flag(data, "meta", false)
            return {"event": key_event}
        "mouse_button":
            var raw_button: Variant = data.get("button", "")
            var index: int = 0
            if raw_button is String and MOUSE_BUTTON_NAMES.has(raw_button):
                index = int(MOUSE_BUTTON_NAMES[raw_button])
            elif _is_number(raw_button) and int(raw_button) >= 1 and int(raw_button) <= 9:
                index = int(raw_button)
            if index == 0:
                return {"error": "Unknown mouse button '%s': use %s, or a number from 1 to 9" % [str(raw_button), ", ".join(PackedStringArray(MOUSE_BUTTON_NAMES.keys()))]}
            var mouse_event := InputEventMouseButton.new()
            mouse_event.device = -1
            mouse_event.button_index = index as MouseButton
            return {"event": mouse_event}
        "joypad_button":
            var raw_pad: Variant = data.get("button", -1)
            if not _is_number(raw_pad) or int(raw_pad) < 0 or int(raw_pad) > 127:
                return {"error": "A joypad_button event needs button, a number from 0 to 127"}
            var pad_button := InputEventJoypadButton.new()
            pad_button.device = device
            pad_button.button_index = int(raw_pad) as JoyButton
            return {"event": pad_button}
        "joypad_motion":
            var raw_axis: Variant = data.get("axis", -1)
            var raw_value: Variant = data.get("axis_value", 0)
            if not _is_number(raw_axis) or int(raw_axis) < 0 or int(raw_axis) > 9:
                return {"error": "A joypad_motion event needs axis, a number from 0 to 9"}
            if not _is_number(raw_value) or is_zero_approx(float(raw_value)):
                return {"error": "A joypad_motion event needs axis_value, a non-zero number whose sign picks the direction"}
            var pad_motion := InputEventJoypadMotion.new()
            pad_motion.device = device
            pad_motion.axis = int(raw_axis) as JoyAxis
            pad_motion.axis_value = signf(float(raw_value))
            return {"event": pad_motion}
    return {"error": "Unknown event type '%s': use key, mouse_button, joypad_button or joypad_motion" % kind}

func _describe_action(action: String, stored: Dictionary) -> Dictionary:
    var events: Array = []
    var stored_events: Variant = stored.get("events", [])
    if stored_events is Array:
        for item: Variant in stored_events:
            if item is InputEvent:
                events.append(_describe_event(item))
    var deadzone: Variant = stored.get("deadzone", DEFAULT_DEADZONE)
    return {"name": action, "deadzone": float(deadzone) if _is_number(deadzone) else DEFAULT_DEADZONE, "events": events}

func get_input_map(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var only: String = str(params.get("action", ""))
    var include_builtin: bool = params.get("include_builtin", false) == true
    var actions: Array = []
    var hidden: int = 0
    for info: Dictionary in ProjectSettings.get_property_list():
        var key: String = str(info.get("name", ""))
        if not key.begins_with(INPUT_PREFIX):
            continue
        var action: String = key.trim_prefix(INPUT_PREFIX)
        if not only.is_empty() and action != only:
            continue
        var stored: Dictionary = _stored_action(action)
        if stored.is_empty():
            continue
        if only.is_empty() and not include_builtin and action.begins_with("ui_"):
            hidden += 1
            continue
        actions.append(_describe_action(action, stored))
    if not only.is_empty() and actions.is_empty():
        send_error(peer, cmd_id, "Action '%s' does not exist. Call godot_get_input_map without action to list the actions, or create it with godot_edit_input_action create: true." % only, "NOT_FOUND")
        return
    send_success(peer, cmd_id, {"actions": actions, "builtin_hidden": hidden})

## Adds and removes events of one action, sets its deadzone, creates or deletes it. Every event
## is checked before anything changes; the change is saved and recorded as one undoable step.
func edit_input_action(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var action: String = str(params.get("action", ""))
    if not _is_action_name(action):
        send_error(peer, cmd_id, "action '%s' is not a valid name: use 1 to %d characters without / : = \\ \" or control characters" % [action, MAX_ACTION_NAME])
        return
    var exists: bool = not _stored_action(action).is_empty()
    var create: bool = params.get("create", false) == true
    var delete: bool = params.get("delete", false) == true
    var raw_add: Variant = params.get("add_events", [])
    var raw_remove: Variant = params.get("remove_events", [])
    var to_add: Array = raw_add if raw_add is Array else []
    var to_remove: Array = raw_remove if raw_remove is Array else []
    if delete:
        if not to_add.is_empty() or not to_remove.is_empty() or params.has("deadzone") or create:
            send_error(peer, cmd_id, "delete cannot be combined with add_events, remove_events, deadzone or create")
            return
        if action.begins_with("ui_"):
            send_error(peer, cmd_id, "'%s' is a built-in action: it can be edited but not deleted" % action)
            return
        if not exists:
            send_error(peer, cmd_id, "Action '%s' does not exist, so there is nothing to delete. List the actions with godot_get_input_map." % action, "NOT_FOUND")
            return
        _commit_input_action(peer, cmd_id, action, null, {"deleted": true})
        return
    if not exists and not create:
        send_error(peer, cmd_id, "Action '%s' does not exist. Pass create: true to make it, or list the actions with godot_get_input_map." % action, "NOT_FOUND")
        return

    var current: Dictionary = _stored_action(action)
    var deadzone: float = float(_describe_action(action, current)["deadzone"])
    if params.has("deadzone"):
        var raw_deadzone: Variant = params["deadzone"]
        if not _is_number(raw_deadzone) or float(raw_deadzone) < 0.0 or float(raw_deadzone) > 1.0:
            send_error(peer, cmd_id, "deadzone must be a number from 0 to 1")
            return
        deadzone = float(raw_deadzone)
    var events: Array = []
    var stored_events: Variant = current.get("events", [])
    if stored_events is Array:
        for item: Variant in stored_events:
            if item is InputEvent:
                events.append(item)

    var removed: int = 0
    for spec: Variant in to_remove:
        var built: Dictionary = _event_from_spec(spec)
        if built.has("error"):
            send_error(peer, cmd_id, "remove_events: %s. Nothing was changed." % built["error"])
            return
        var wanted: Dictionary = _event_identity(built["event"])
        var found: int = -1
        for index: int in events.size():
            if _event_identity(events[index]) == wanted:
                found = index
                break
        if found < 0:
            send_error(peer, cmd_id, "Action '%s' does not have the event %s. Nothing was changed; read its events with godot_get_input_map." % [action, (built["event"] as InputEvent).as_text()])
            return
        events.remove_at(found)
        removed += 1

    var added: int = 0
    var already: Array = []
    for spec: Variant in to_add:
        var built: Dictionary = _event_from_spec(spec)
        if built.has("error"):
            send_error(peer, cmd_id, "add_events: %s. Nothing was changed." % built["error"])
            return
        var event: InputEvent = built["event"]
        var identity: Dictionary = _event_identity(event)
        var present: bool = false
        for existing: Variant in events:
            if _event_identity(existing) == identity:
                present = true
                break
        if present:
            already.append(_describe_event(event))
            continue
        events.append(event)
        added += 1

    var value: Dictionary = {"deadzone": deadzone, "events": events}
    _commit_input_action(peer, cmd_id, action, value, {"created": not exists, "added": added, "removed": removed, "already_present": already})

## Stores and saves the action (null deletes it), restoring the old value if the save fails, then
## records the change in the editor's global undo history without applying it a second time.
func _commit_input_action(peer: WebSocketPeer, cmd_id: String, action: String, value: Variant, report: Dictionary) -> void:
    var key: String = INPUT_PREFIX + action
    var previous: Variant = ProjectSettings.get_setting(key) if ProjectSettings.has_setting(key) else null
    ProjectSettings.set_setting(key, value)
    var err: Error = ProjectSettings.save()
    if err != OK:
        ProjectSettings.set_setting(key, previous)
        send_error(peer, cmd_id, "Failed to save project settings: %s. Nothing was changed; check that project.godot is writable." % error_string(err), "WRITE_FAILED")
        return
    if undo_redo != null:
        undo_redo.create_action("Edit Input Action " + action, UndoRedo.MERGE_DISABLE, ProjectSettings)
        undo_redo.add_do_method(ProjectSettings, "set_setting", key, value)
        undo_redo.add_do_method(ProjectSettings, "save")
        undo_redo.add_undo_method(ProjectSettings, "set_setting", key, previous)
        undo_redo.add_undo_method(ProjectSettings, "save")
        undo_redo.commit_action(false)
    var answer: Dictionary = report.duplicate()
    answer["action"] = action
    answer["saved"] = true
    answer["undoable"] = undo_redo != null
    answer["deleted"] = value == null
    if value is Dictionary:
        var described: Dictionary = _describe_action(action, value)
        answer["deadzone"] = described["deadzone"]
        answer["events"] = described["events"]
    send_success(peer, cmd_id, answer)

# --- Running game ---------------------------------------------------------------------

func game_send(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    if game_relay == null:
        send_error(peer, cmd_id, "The game relay is not active. Update the Godot MCP addon and restart the editor.")
        return
    var command: String = str(params.get("command", ""))
    if not GAME_SEND_COMMANDS.has(command):
        send_error(peer, cmd_id, "game_send forwards only %s to the running game, not '%s'. Use the godot_game_* tools, which send their requests through mcp:request." % [", ".join(GAME_SEND_COMMANDS), command])
        return
    var data: Variant = params.get("data", [])
    if not data is Array:
        send_error(peer, cmd_id, "game_send data must be an array")
        return
    var session_id: int = int(params.get("session", -1))
    var sent: Dictionary = game_relay.call("send", session_id, command, data)
    if sent.has("error"):
        send_error(peer, cmd_id, str(sent["error"]))
        return
    send_success(peer, cmd_id, sent.get("result", {}))

func game_status(peer: WebSocketPeer, cmd_id: String) -> void:
    if game_relay == null:
        send_success(peer, cmd_id, {"sessions": []})
        return
    send_success(peer, cmd_id, game_relay.call("status"))

## What the game that started last sent to the editor's debugger as warnings and errors, grouped:
## the list Debugger > Errors shows. It is kept after that game stops, until the next one starts.
func game_errors(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    if game_relay == null or not game_relay.has_method("errors"):
        send_error(peer, cmd_id, "The game relay is not active. Update the Godot MCP addon and restart the editor.")
        return
    var level := str(params.get("level", "all"))
    if level not in ["all", "warning", "error"]:
        send_error(peer, cmd_id, "level must be all, warning or error")
        return
    send_success(peer, cmd_id, game_relay.call("errors", level, params.get("groups", true) == true))

func broadcast_event(event_name: String, data: Dictionary) -> void:
    var payload := JSON.stringify({"type": "event", "event": event_name, "data": data})
    for peer: WebSocketPeer in peers:
        if _authenticated.has(peer) and peer.get_ready_state() == WebSocketPeer.STATE_OPEN:
            peer.send_text(payload)

func send_success(peer: WebSocketPeer, cmd_id: String, result: Dictionary) -> void:
    send_json(peer, cmd_id, {
        "commandId": cmd_id,
        "status": "success",
        "result": result
    })

## `code` names the kind of failure for clients (docs/tools.md, "Error codes"); it is sent only
## when given, so a failure without one keeps the reply older servers know.
func send_error(peer: WebSocketPeer, cmd_id: String, err_msg: String, code: String = "") -> void:
    var reply: Dictionary = {
        "commandId": cmd_id,
        "status": "error",
        "error": err_msg
    }
    if not code.is_empty():
        reply["code"] = code
    send_json(peer, cmd_id, reply)

func send_json(peer: WebSocketPeer, cmd_id: String, payload: Dictionary) -> void:
    var text: String = JSON.stringify(payload)
    var err: Error = peer.send_text(text)
    if err == OK:
        return
    printerr("[Godot MCP] Failed to send a ", text.length(), " character reply: ", error_string(err))
    # Fall back to a small reply so the caller gets an answer instead of waiting for its timeout.
    if peer.get_ready_state() == WebSocketPeer.STATE_OPEN:
        peer.send_text(JSON.stringify({
            "commandId": cmd_id,
            "status": "error",
            "error": "The reply (%d characters) could not be sent: %s" % [text.length(), error_string(err)]
        }))
