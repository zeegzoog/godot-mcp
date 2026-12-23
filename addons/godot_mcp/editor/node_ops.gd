@tool
extends RefCounted
## Moving a node to another parent, copying one and taking a signal connection away, as the Scene
## and Node docks do them. Each is one undoable action of the edited scene.

const NodeRename: GDScript = preload("res://addons/godot_mcp/editor/node_rename.gd")

## The properties a kept place in the scene is written to. Undo restores them one by one, so the
## scene is saved as it was.
const PLACE_2D: PackedStringArray = ["position", "rotation", "scale", "skew"]
const PLACE_3D: PackedStringArray = ["transform"]
const PLACE_CONTROL: PackedStringArray = ["offset_left", "offset_top", "offset_right", "offset_bottom"]

var _bridge: Node
var _undo_redo: EditorUndoRedoManager

func _init(bridge: Node) -> void:
    _bridge = bridge
    _undo_redo = bridge.get("undo_redo")

# --- Move --------------------------------------------------------------------------------

func reparent(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var root: Node = _bridge.call("scene_root_or_error", peer, cmd_id)
    if root == null:
        return
    var node_path: String = str(params.get("node_path", ""))
    var node: Node = _bridge.call("find_scene_node", root, node_path)
    if node == null:
        _refuse(peer, cmd_id, "Node not found at path: " + node_path, "NOT_FOUND")
        return
    var parent_path: String = str(params.get("parent_node_path", ""))
    var parent: Node = _bridge.call("find_scene_node", root, parent_path)
    if parent == null:
        _refuse(peer, cmd_id, "Parent node not found at path: " + parent_path, "NOT_FOUND")
        return
    var problem: String = _move_problem(root, node, parent, params)
    if not problem.is_empty():
        _refuse(peer, cmd_id, "The node was not moved: " + problem)
        return
    var guard: Dictionary = _bridge.call("editable_instances_or_error", peer, cmd_id, root, parent, params)
    if guard.is_empty():
        return
    var locked: Array[Node] = guard["locked"]

    var old_parent: Node = node.get_parent()
    var old_index: int = node.get_index()
    var owned: Array[Node] = []
    _bridge.call("collect_owned_nodes", node, root, owned)
    # Read before the move: they say where each path leads now.
    var paths: RefCounted = null
    if parent != old_parent:
        paths = NodeRename.new(_bridge, root, node, String(node.name), [], parent)
    var place: PackedStringArray = []
    if parent != old_parent and bool(params.get("keep_global_transform", true)):
        place = _place_to_keep(node, parent)

    _undo_redo.create_action("Move Node " + String(node.name), UndoRedo.MERGE_DISABLE, root)
    if parent == old_parent:
        _undo_redo.add_do_method(parent, "move_child", node, int(params["index"]))
        _undo_redo.add_undo_method(parent, "move_child", node, old_index)
    else:
        _undo_redo.add_do_method(old_parent, "remove_child", node)
        _undo_redo.add_do_method(parent, "add_child", node, true)
        if params.has("index"):
            _undo_redo.add_do_method(parent, "move_child", node, int(params["index"]))
        _undo_redo.add_undo_method(parent, "remove_child", node)
        _undo_redo.add_undo_method(old_parent, "add_child", node, true)
        _undo_redo.add_undo_method(old_parent, "move_child", node, old_index)
        # A node that leaves the tree loses its owner, and with it its place in the saved scene.
        for owned_node: Node in owned:
            _undo_redo.add_do_property(owned_node, "owner", root)
            _undo_redo.add_undo_property(owned_node, "owner", root)
        # Before the paths: a RemoteTransform moves its target as soon as its path leads there.
        if not place.is_empty():
            if node is Control:
                _undo_redo.add_do_method(node, "set_global_position", (node as Control).global_position)
            else:
                _undo_redo.add_do_method(node, "set_global_transform", node.call("get_global_transform"))
            for property: String in place:
                _undo_redo.add_undo_property(node, property, node.get(property))
        paths.call("add_to", _undo_redo)
        _bridge.call("add_make_editable", root, locked)
    _undo_redo.commit_action()
    _bridge.call("mark_scene_dirty")

    var answer: Dictionary = {"moved": true, "node_path": String(root.get_path_to(node)), "index": node.get_index()}
    var applied: Dictionary = {}
    for property: String in place:
        applied[property] = _bridge.call("describe_value", node.get(property))
    if not applied.is_empty():
        answer["applied"] = applied
    if paths != null:
        paths.call("report", answer)
    if not locked.is_empty():
        answer["made_editable"] = _bridge.call("editable_paths", root, locked)
    _bridge.call("send_success", peer, cmd_id, answer)

## Why the node cannot be moved there, or "".
func _move_problem(root: Node, node: Node, parent: Node, params: Dictionary) -> String:
    var path: String = String(root.get_path_to(node))
    if node == root:
        return "it is the scene root, which has no parent in the scene"
    if parent == node or node.is_ancestor_of(parent):
        return "'%s' cannot be placed in itself or in a node below it" % path
    var brought_by: String = _bridge.call("bringing_scene", root, node)
    if not brought_by.is_empty():
        return "'%s' comes from %s, and Godot saves no other parent for it in this scene; move it in %s" % [path, brought_by, brought_by]
    for placed: Node in [node, parent]:
        var unsaved: String = _unsaved_problem(root, placed)
        if not unsaved.is_empty():
            return unsaved
    var last: int = parent.get_child_count()
    if node.get_parent() == parent:
        last -= 1
        if not params.has("index"):
            return "'%s' is already its parent. Pass index to change the order of the children" % String(root.get_path_to(parent))
    else:
        for child: Node in parent.get_children():
            if child.name == node.name:
                return "'%s' already has a child '%s'. Rename one of them first (godot_set_node_properties with name)" % [String(root.get_path_to(parent)), node.name]
    if params.has("index"):
        var index: float = float(params["index"])
        if index != floorf(index) or index < 0 or index > last:
            return "index must be a whole number from 0 to %d, the place among the children of '%s'" % [last, String(root.get_path_to(parent))]
    return ""

## Why what stands at the node is not saved with the scene, or "": a script made it, or one of the
## nodes above it, without an owner.
func _unsaved_problem(root: Node, node: Node) -> String:
    var current: Node = node
    while current != null and current != root:
        if current.owner == null:
            return "'%s' is not saved with the scene: it has no owner, as a node a script made. Change that script instead" % String(root.get_path_to(current))
        current = current.get_parent()
    return ""

## The properties that keep the node where it is in the scene under its new parent; none when it has
## no place, when the new parent does not change it, or when no value could keep it.
func _place_to_keep(node: Node, parent: Node) -> PackedStringArray:
    # Only these have a place, and only they have top_level to ask for.
    if not node.is_inside_tree() or not (node is Node3D or node is CanvasItem):
        return []
    if bool(node.get("top_level")):
        return []
    if node is Node3D:
        var from_3d: Transform3D = _global_3d(node.get_parent())
        var to_3d: Transform3D = _global_3d(parent)
        return PLACE_3D if from_3d != to_3d and not is_zero_approx(to_3d.basis.determinant()) else PackedStringArray()
    # A container places its children itself.
    if node is Control and parent is Container:
        return []
    var from_2d: Transform2D = _global_2d(node.get_parent())
    var to_2d: Transform2D = _global_2d(parent)
    if is_zero_approx(to_2d.determinant()):
        return []
    # The anchors of a Control follow the size of its new parent, not only where that stands.
    if node is Control:
        return PLACE_CONTROL
    return PLACE_2D if from_2d != to_2d and node is Node2D else PackedStringArray()

func _global_3d(node: Node) -> Transform3D:
    return (node as Node3D).global_transform if node is Node3D else Transform3D.IDENTITY

func _global_2d(node: Node) -> Transform2D:
    return (node as CanvasItem).get_global_transform() if node is CanvasItem else Transform2D.IDENTITY

# --- Copy --------------------------------------------------------------------------------

func duplicate_node(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var root: Node = _bridge.call("scene_root_or_error", peer, cmd_id)
    if root == null:
        return
    var node_path: String = str(params.get("node_path", ""))
    var node: Node = _bridge.call("find_scene_node", root, node_path)
    if node == null:
        _refuse(peer, cmd_id, "Node not found at path: " + node_path, "NOT_FOUND")
        return
    if node == root:
        _refuse(peer, cmd_id, "The scene root cannot be duplicated: a scene has one root. Instance the saved scene with godot_add_node scene instead")
        return
    var unsaved: String = _unsaved_problem(root, node)
    if not unsaved.is_empty():
        _refuse(peer, cmd_id, "The node was not duplicated: " + unsaved)
        return
    var parent: Node = node.get_parent()
    var guard: Dictionary = _bridge.call("editable_instances_or_error", peer, cmd_id, root, node, params)
    if guard.is_empty():
        return
    var locked: Array[Node] = guard["locked"]

    var copy: Node = node.duplicate()
    if copy == null:
        _refuse(peer, cmd_id, "Godot could not duplicate '%s'; the editor's Output panel says why" % node_path)
        return
    var wanted: String = str(params.get("node_name", "")).strip_edges()
    copy.name = String(node.name) if wanted.is_empty() else wanted
    var owned: Array[Node] = []
    var editable: Array[Node] = []
    var unique: Array[Node] = []
    _match_copy(root, node, node, copy, owned, editable, unique)

    _undo_redo.create_action("Duplicate Node " + String(node.name), UndoRedo.MERGE_DISABLE, root)
    _undo_redo.add_do_method(parent, "add_child", copy, true)
    _undo_redo.add_do_method(parent, "move_child", copy, node.get_index() + 1)
    for owned_node: Node in owned:
        _undo_redo.add_do_property(owned_node, "owner", root)
    for instance: Node in editable:
        _undo_redo.add_do_method(root, "set_editable_instance", instance, true)
    _undo_redo.add_do_reference(copy)
    _undo_redo.add_undo_method(parent, "remove_child", copy)
    _bridge.call("add_make_editable", root, locked)
    _undo_redo.commit_action()
    _bridge.call("mark_scene_dirty")

    var answer: Dictionary = {
        "name": String(copy.name),
        "class": copy.get_class(),
        "path": String(root.get_path_to(copy)),
        "index": copy.get_index(),
        "nodes": owned.size(),
    }
    if not unique.is_empty():
        answer["unique_names_dropped"] = _bridge.call("editable_paths", root, unique)
    if not locked.is_empty():
        answer["made_editable"] = _bridge.call("editable_paths", root, locked)
    _bridge.call("send_success", peer, cmd_id, answer)

## Walks a branch and its copy together. Fills owned with the copies this scene saves, editable with
## the copied instances whose children are editable, and unique with the copies that gave up a unique
## name: a scene has one node for each. A node without an owner is not saved; the script that made it
## makes it again in the copy, so its copy goes.
func _match_copy(root: Node, branch: Node, node: Node, copy: Node, owned: Array[Node], editable: Array[Node], unique: Array[Node]) -> void:
    if node.owner == root or node.owner == branch.owner:
        owned.append(copy)
    if not node.scene_file_path.is_empty() and root.is_editable_instance(node):
        editable.append(copy)
    if copy.unique_name_in_owner and owned.has(copy):
        copy.unique_name_in_owner = false
        unique.append(copy)
    for child: Node in node.get_children():
        var child_copy: Node = copy.get_node_or_null(NodePath(String(child.name)))
        if child_copy == null:
            continue
        if child.owner == null:
            copy.remove_child(child_copy)
            child_copy.free()
            continue
        _match_copy(root, branch, child, child_copy, owned, editable, unique)

# --- Disconnect --------------------------------------------------------------------------

func disconnect_signal(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var root: Node = _bridge.call("scene_root_or_error", peer, cmd_id)
    if root == null:
        return
    var source_path: String = str(params.get("node_path", "."))
    var target_path: String = str(params.get("target_path", source_path))
    var source: Node = _bridge.call("find_scene_node", root, source_path)
    var target: Node = _bridge.call("find_scene_node", root, target_path)
    if source == null or target == null:
        _refuse(peer, cmd_id, "Node not found at path: " + (source_path if source == null else target_path), "NOT_FOUND")
        return
    var signal_name: String = str(params.get("signal_name", ""))
    var method_name: String = str(params.get("method", ""))
    if not source.has_signal(signal_name):
        _refuse(peer, cmd_id, "Node has no signal '%s'" % signal_name)
        return
    var connection: Dictionary = {}
    for listed: Dictionary in source.get_signal_connection_list(signal_name):
        var listed_callable: Callable = listed["callable"]
        if listed_callable.is_valid() and listed_callable.get_object() == target and listed_callable.get_method() == method_name:
            connection = listed
            break
    var described: String = "Signal '%s' of '%s'" % [signal_name, source_path]
    if connection.is_empty():
        _refuse(peer, cmd_id, "%s is not connected to '%s' of '%s'; godot_list_signals lists its connections" % [described, method_name, target_path], "NOT_FOUND")
        return
    if not int(connection["flags"]) & CONNECT_PERSIST:
        _refuse(peer, cmd_id, "%s was connected to '%s' by a script while it ran, and the scene does not save that connection; change the script instead" % [described, method_name])
        return
    var brought_by: String = _connection_scene(root, source, target, signal_name, method_name)
    if not brought_by.is_empty():
        _refuse(peer, cmd_id, "The connection of '%s' to '%s' comes from %s, and Godot cannot save in this scene that it is gone; disconnect it in %s" % [signal_name, method_name, brought_by, brought_by])
        return
    # The connection's own callable and flags carry its bound values, so undo restores them.
    var callable: Callable = connection["callable"]
    _undo_redo.create_action("Disconnect Signal", UndoRedo.MERGE_DISABLE, root)
    _undo_redo.add_do_method(source, "disconnect", signal_name, callable)
    _undo_redo.add_undo_method(source, "connect", signal_name, callable, int(connection["flags"]))
    _undo_redo.commit_action()
    _bridge.call("mark_scene_dirty")
    _bridge.call("send_success", peer, cmd_id, {"disconnected": true, "signal": signal_name, "method": method_name})

## The scene file that brings a connection into the edited scene: that of an instance holding both
## nodes, or one the edited scene inherits from. "" for a connection of the edited scene itself.
func _connection_scene(root: Node, source: Node, target: Node, signal_name: String, method_name: String) -> String:
    var holder: Node = source
    while holder != null:
        if not holder.scene_file_path.is_empty() and (holder == target or holder.is_ancestor_of(target)):
            var scene: PackedScene = load(holder.scene_file_path) as PackedScene
            if holder == root and scene != null:
                scene = _base_scene(scene)
            while scene != null:
                if _has_connection(scene.get_state(), holder.get_path_to(source), holder.get_path_to(target), signal_name, method_name):
                    return scene.resource_path
                scene = _base_scene(scene)
        holder = null if holder == root else holder.get_parent()
    return ""

func _base_scene(scene: PackedScene) -> PackedScene:
    var state: SceneState = scene.get_state()
    return state.get_node_instance(0) if state.get_node_count() > 0 else null

func _has_connection(state: SceneState, source: NodePath, target: NodePath, signal_name: String, method_name: String) -> bool:
    for index: int in state.get_connection_count():
        if (
            state.get_connection_signal(index) == signal_name
            and state.get_connection_method(index) == method_name
            and _plain(state.get_connection_source(index)) == _plain(source)
            and _plain(state.get_connection_target(index)) == _plain(target)
        ):
            return true
    return false

func _plain(path: NodePath) -> String:
    return String(path).trim_prefix("./")

func _refuse(peer: WebSocketPeer, cmd_id: String, message: String, code: String = "") -> void:
    _bridge.call("send_error", peer, cmd_id, message, code)
