@tool
extends RefCounted
## The paths of the edited scene that lead to a node, followed when the node gets another name or
## another parent, as the Scene dock does: NodePath values in the properties of nodes and of the
## resources built into the scene, also inside arrays and dictionaries, and the tracks of animations.
## A path is changed only where it names the node; `%Name` and `..` steps and the part after `:` stay
## as they are. For a node that moves, a path that enters or leaves its branch is written anew from
## end to end, also one held by a node of the branch.
## Text that merely holds a path (`$Player` in a script) is not looked at.

const PATH_TYPES: Array[int] = [TYPE_OBJECT, TYPE_NODE_PATH, TYPE_ARRAY, TYPE_DICTIONARY]

## Classes that hold no path to a node, and Animation, which its player follows. Leaving them
## unread keeps a rename quick in a scene with large meshes.
const WITHOUT_PATHS: Array[String] = [
    "Animation", "AudioStream", "Font", "Image", "Material", "Mesh", "MeshLibrary", "Script", "Shape2D",
    "Shape3D", "StyleBox", "Texture", "Theme", "TileSet",
]

## The most paths an answer lists one by one.
const MAX_LISTED: int = 50

var _bridge: Object
var _root: Node
var _target: Node
var _old_name: String
var _new_name: String
## The parent the node moves to; null when it only gets another name.
var _new_parent: Node
## Each {"object", "property" or "track", "before", "after", "entry"}.
var _changes: Array[Dictionary] = []
## Paths this scene cannot save under the new name, as {"node", "property" or "animation", "in"...}.
var _stale: Array[Dictionary] = []
var _seen: Dictionary = {}
var _names_of: Dictionary = {}

## Finds every path that leads to target, a node of the scene of root about to be renamed, or moved
## to new_parent. skipped names the properties of target the same call sets.
func _init(bridge: Object, root: Node, target: Node, new_name: String, skipped: Array, new_parent: Node = null) -> void:
    _bridge = bridge
    _root = root
    _target = target
    _old_name = String(target.name)
    _new_name = new_name
    _new_parent = new_parent
    if new_name != _old_name or new_parent != null:
        _follow_branch(root, _stored_names(), skipped)

## Adds the changes to the action being built, after the rename itself: a setter that looks its node
## up at once then finds it, when the change is made and when it is undone.
func add_to(undo_redo: EditorUndoRedoManager) -> void:
    for change: Dictionary in _changes:
        var object: Object = change["object"]
        if change.has("track"):
            undo_redo.add_do_method(object, "track_set_path", change["track"], change["after"])
            undo_redo.add_undo_method(object, "track_set_path", change["track"], change["before"])
        else:
            undo_redo.add_do_property(object, change["property"], change["after"])
            undo_redo.add_undo_property(object, change["property"], change["before"])

func apply_now() -> void:
    for change: Dictionary in _changes:
        if change.has("track"):
            (change["object"] as Animation).track_set_path(change["track"], change["after"])
        else:
            (change["object"] as Object).set(change["property"], change["after"])

## Adds to the answer of the rename the paths it changed and those it had to leave, named by the
## paths the nodes have now.
func report(answer: Dictionary) -> void:
    var updated: Array[Dictionary] = []
    for change: Dictionary in _changes:
        updated.append(change["entry"])
    for list: Array in [["updated_paths", updated], ["stale_paths", _stale]]:
        var entries: Array = list[1]
        if entries.is_empty():
            continue
        var listed: Array = []
        for entry: Dictionary in entries.slice(0, MAX_LISTED):
            var shown: Dictionary = {"node_path": String(_root.get_path_to(entry["node"] as Node))}
            shown.merge(entry)
            shown.erase("node")
            listed.append(shown)
        answer[list[0]] = listed
        if entries.size() > MAX_LISTED:
            answer[str(list[0]) + "_left_out"] = entries.size() - MAX_LISTED

## The properties the scene would save for each node, by the node's path from the root. They include
## the ones a class lists only for a certain state, such as the targets of an IK modifier.
func _stored_names() -> Dictionary:
    var stored: Dictionary = {}
    var packed := PackedScene.new()
    if packed.pack(_root) != OK:
        return stored
    var state: SceneState = packed.get_state()
    for index: int in state.get_node_count():
        var names: Array[String] = []
        for property: int in state.get_node_property_count(index):
            if typeof(state.get_node_property_value(index, property)) in PATH_TYPES:
                names.append(String(state.get_node_property_name(index, property)))
        if not names.is_empty():
            stored[String(state.get_node_path(index)).trim_prefix("./")] = names
    return stored

func _follow_branch(node: Node, stored: Dictionary, skipped: Array) -> void:
    var entry: Dictionary = {"node": node}
    var locked: Array = _bridge.call("locked_instances", _root, node)
    if not locked.is_empty():
        entry["in"] = node.owner.scene_file_path
    var names: Array[String] = _property_names(node).duplicate()
    for extra: String in stored.get(String(_root.get_path_to(node)), []):
        if not names.has(extra):
            names.append(extra)
    for property: String in names:
        if node == _target and skipped.has(property):
            continue
        _follow_property(_base_of(node, property), node, property, _with(entry, {"property": property}))
    if node is AnimationMixer:
        _follow_animations(node as AnimationMixer, entry)
    for child: Node in node.get_children():
        _follow_branch(child, stored, skipped)

## The node the paths of a property start at: the node itself, except where the engine resolves
## them from the root node of the animations or of the replication.
func _base_of(node: Node, property: String) -> Node:
    if node is AnimationMixer and property in ["root_motion_track", "tree_root"]:
        return node.get_node_or_null((node as AnimationMixer).root_node)
    if node is MultiplayerSynchronizer and property == "replication_config":
        return node.get_node_or_null((node as MultiplayerSynchronizer).root_path)
    return node

## The properties of the object's class and script that can hold a path. Asking every object for its
## own list would take seconds in a large scene.
func _property_names(object: Object) -> Array[String]:
    var script: Script = object.get_script() as Script
    var key: String = "%s %d" % [object.get_class(), 0 if script == null else script.get_instance_id()]
    if not _names_of.has(key):
        var listed: Array = ClassDB.class_get_property_list(object.get_class())
        if script != null:
            listed = listed + script.get_script_property_list()
        _names_of[key] = _path_properties(listed)
    return _names_of[key]

func _path_properties(listed: Array) -> Array[String]:
    var names: Array[String] = []
    for info: Dictionary in listed:
        if int(info["type"]) in PATH_TYPES and int(info["usage"]) & (PROPERTY_USAGE_STORAGE | PROPERTY_USAGE_EDITOR):
            names.append(str(info["name"]))
    return names

func _follow_property(base: Node, object: Object, property: String, entry: Dictionary) -> void:
    var before: Variant = object.get(property)
    var after: Variant = _followed(base, before, entry)
    if after == null:
        return
    _note(entry, before, after, {"object": object, "property": property})

## The value with the node's new name in every path that leads to it, or null when it holds none. A
## resource built into the scene is followed on its own.
func _followed(base: Node, value: Variant, entry: Dictionary) -> Variant:
    match typeof(value):
        TYPE_NODE_PATH:
            var path: NodePath = _path_after(base, value)
            if path != value:
                return path
        TYPE_ARRAY, TYPE_DICTIONARY:
            var copy: Variant = null
            var keys: Array = []
            if value is Array:
                keys = range((value as Array).size())
            else:
                keys = (value as Dictionary).keys()
            for key: Variant in keys:
                if not typeof(value[key]) in PATH_TYPES:
                    continue
                var item: Variant = _followed(base, value[key], entry)
                if item != null:
                    if copy == null:
                        copy = value.duplicate()
                    copy[key] = item
            return copy
        TYPE_OBJECT:
            if value is Resource:
                _follow_resource(base, value as Resource, entry)
    return null

func _follow_resource(base: Node, resource: Resource, entry: Dictionary) -> void:
    # Before the note that it was seen: an animation is still to be followed by its player.
    for kind: String in WITHOUT_PATHS:
        if resource.is_class(kind):
            return
    if _seen.has(resource.get_instance_id()):
        return
    _seen[resource.get_instance_id()] = true
    if not str(_bridge.call("foreign_resource_problem", resource)).is_empty():
        return
    if resource is SceneReplicationConfig:
        # A replicated property is known by its path, so it cannot be given another one in place.
        for path: NodePath in (resource as SceneReplicationConfig).get_properties():
            if _path_after(base, path) != path:
                _stale.append(_with(entry, {"value": _bridge.call("describe_value", path), "in": "the replication config; remove the property there and add it again"}))
        return
    for property: String in _path_properties(resource.get_property_list()):
        _follow_property(base, resource, property, _with(entry, {"property": "%s:%s" % [entry["property"], property]}))

func _follow_animations(mixer: AnimationMixer, entry: Dictionary) -> void:
    var base: Node = mixer.get_node_or_null(mixer.root_node)
    if base == null:
        return
    for library_name: StringName in mixer.get_animation_library_list():
        var library: AnimationLibrary = mixer.get_animation_library(library_name)
        for animation_name: StringName in library.get_animation_list():
            var animation: Animation = library.get_animation(animation_name)
            if animation == null or _seen.has(animation.get_instance_id()):
                continue
            _seen[animation.get_instance_id()] = true
            var label: String = String(animation_name) if library_name.is_empty() else "%s/%s" % [library_name, animation_name]
            var place: Dictionary = _with(entry, {"animation": label})
            for resource: Resource in [animation, library]:
                if not place.has("in") and not str(_bridge.call("foreign_resource_problem", resource)).is_empty():
                    place["in"] = resource.resource_path.get_slice("::", 0)
            for track: int in animation.get_track_count():
                var before: NodePath = animation.track_get_path(track)
                var after: NodePath = _path_after(base, before)
                if after != before:
                    _note(_with(place, {"track": track}), before, after, {"object": animation, "track": track})

## Notes a change, or a path that is left because another file than the scene holds it.
func _note(entry: Dictionary, before: Variant, after: Variant, change: Dictionary) -> void:
    if entry.has("in"):
        _stale.append(_with(entry, {"value": _bridge.call("describe_value", before)}))
        return
    change.merge({"before": before, "after": after, "entry": _with(entry, {"value": _bridge.call("describe_value", after)})})
    _changes.append(change)

func _with(entry: Dictionary, more: Dictionary) -> Dictionary:
    var result: Dictionary = entry.duplicate()
    result.merge(more, true)
    return result

func _path_after(base: Node, path: NodePath) -> NodePath:
    return _renamed(base, path) if _new_parent == null else _moved(base, path)

## path, read from base, as it is once the node has its new parent; the same path when it neither
## enters nor leaves the branch of the node, or leads to nothing in this scene.
func _moved(base: Node, path: NodePath) -> NodePath:
    if base == null or path.is_absolute():
        return path
    var current: Node = base
    var crosses: bool = false
    for index: int in path.get_name_count():
        var step: String = String(path.get_name(index))
        var next: Node = current.get_node_or_null(NodePath(step))
        if next == null:
            return path
        # A unique name is found from anywhere in the scene, so it stays when the node moves.
        if step == "..":
            crosses = crosses or current == _target
        elif next == _target and next != current and not step.begins_with("%"):
            crosses = true
        current = next
    if not crosses or not (current == _root or _root.is_ancestor_of(current)):
        return path
    var from: PackedStringArray = _route_after(base)
    var to: PackedStringArray = _route_after(current)
    var shared: int = 0
    while shared < mini(from.size(), to.size()) and from[shared] == to[shared]:
        shared += 1
    var steps: PackedStringArray = []
    for up: int in from.size() - shared:
        steps.append("..")
    steps.append_array(to.slice(shared))
    var text: String = "." if steps.is_empty() else "/".join(steps)
    if path.get_subname_count() > 0:
        text += ":" + String(path.get_concatenated_subnames())
    return NodePath(text)

## The names that lead from the root to the node once the move is made.
func _route_after(node: Node) -> PackedStringArray:
    var route: PackedStringArray = []
    var current: Node = node
    while current != null and current != _root:
        route.append(String(current.name))
        current = _new_parent if current == _target else current.get_parent()
    route.reverse()
    return route

## path, read from base, with the new name where it steps on the renamed node; the same path when it
## does not lead there.
func _renamed(base: Node, path: NodePath) -> NodePath:
    if base == null or path.is_absolute():
        return path
    var names: PackedStringArray = []
    for index: int in path.get_name_count():
        names.append(String(path.get_name(index)))
    if not (names.has(_old_name) or names.has("%" + _old_name)):
        return path
    var current: Node = base
    var changed: bool = false
    for index: int in names.size():
        if current == null:
            break
        var step: String = names[index]
        current = current.get_node_or_null(NodePath(step))
        if current == _target and step in [_old_name, "%" + _old_name]:
            names[index] = step.trim_suffix(_old_name) + _new_name
            changed = true
    if not changed:
        return path
    var text: String = "/".join(names)
    if path.get_subname_count() > 0:
        text += ":" + String(path.get_concatenated_subnames())
    return NodePath(text)
