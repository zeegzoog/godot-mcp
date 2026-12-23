@tool
extends RefCounted
## Creates resource files, of the engine's classes and of the project's own script classes.

## Virtual classes that Godot 4.5 does not mark as such (see _is_virtual).
const UNMARKED_VIRTUAL: PackedStringArray = ["AudioStream", "VideoStream"]
const SCRIPT_ID: String = "1_script"

var _bridge: Node

func _init(bridge: Node) -> void:
    _bridge = bridge

func create(peer: WebSocketPeer, cmd_id: String, params: Dictionary) -> void:
    var res_path: String = _bridge.call("to_res_path", str(params.get("resource_path", "")))
    var wanted: String = str(params.get("class_name", ""))
    if res_path.is_empty():
        _refuse(peer, cmd_id, "resource_path must be a res:// path")
        return
    if not _bridge.call("_new_file_allowed", peer, cmd_id, res_path):
        return
    # Saving over a file would replace it, also one the editor has open, without a way back.
    if FileAccess.file_exists(res_path):
        _refuse(peer, cmd_id, "File already exists: " + res_path, "EXISTS")
        return
    if not (res_path.ends_with(".tres") or res_path.ends_with(".res")):
        _refuse(peer, cmd_id, "resource_path must end in .tres or .res")
        return
    var script_class: Dictionary = {}
    if ClassDB.class_exists(wanted):
        if not ClassDB.can_instantiate(wanted) or not ClassDB.is_parent_class(wanted, "Resource"):
            _refuse(peer, cmd_id, "Unknown resource class: " + wanted)
            return
        if _is_virtual(wanted):
            _refuse(peer, cmd_id, _virtual_problem(wanted))
            return
    else:
        script_class = _script_class(wanted)
        if script_class.has("error"):
            _refuse(peer, cmd_id, str(script_class["error"]))
            return
        if not res_path.ends_with(".tres"):
            _refuse(peer, cmd_id, "A resource of the script class %s is written as text: resource_path must end in .tres" % wanted)
            return
    var made_folder: String = _bridge.call("_ensure_folder", res_path)
    if not made_folder.is_empty():
        _refuse(peer, cmd_id, made_folder)
        return
    var err: Error = OK
    if script_class.is_empty():
        err = ResourceSaver.save(ClassDB.instantiate(wanted) as Resource, res_path)
    else:
        err = _write_script_class(res_path, wanted, script_class)
    if err != OK:
        _refuse(peer, cmd_id, "Failed to save resource: " + error_string(err), "WRITE_FAILED")
        return
    EditorInterface.get_resource_filesystem().update_file(res_path)
    var answer: Dictionary = {"resource_path": res_path, "class_name": wanted}
    if not script_class.is_empty():
        answer["script"] = script_class["path"]
    _bridge.call("send_success", peer, cmd_id, answer)

## The script and the native base of a global script class a resource can be made of, read from the
## project's class list, so the script is neither loaded nor run. Returns {"path", "native"} or
## {"error": String}.
func _script_class(wanted: String) -> Dictionary:
    var classes: Dictionary = {}
    for entry: Dictionary in ProjectSettings.get_global_class_list():
        classes[str(entry["class"])] = entry
    if not classes.has(wanted):
        return {"error": "Unknown resource class: %s. If a script declares it with class_name, save the script and let the editor scan the project (godot_resave_resources)" % wanted}
    var found: Dictionary = classes[wanted]
    var path: String = str(found["path"])
    if not FileAccess.file_exists(path):
        return {"error": "Global class '%s' is listed for %s, but that script is not in the project" % [wanted, path]}
    if bool(found.get("is_abstract", false)):
        return {"error": "Global class '%s' (%s) is abstract, so no resource of it can be made. Use a class that extends it" % [wanted, path]}
    var native: String = str(found["base"])
    # Each step leaves one class behind, so a list that loops ends here too.
    for step: int in classes.size():
        if not classes.has(native):
            break
        native = str((classes[native] as Dictionary)["base"])
    if not ClassDB.class_exists(native) or not ClassDB.can_instantiate(native) or not ClassDB.is_parent_class(native, "Resource"):
        return {"error": "Class '%s' is not a Resource type: its script %s extends %s" % [wanted, path, native]}
    return {"path": path, "native": native}

## Writes the text Godot saves for a resource of a script class whose values are all defaults.
## Making an instance to save it would run the script's _init.
func _write_script_class(res_path: String, wanted: String, script_class: Dictionary) -> Error:
    var script_path: String = script_class["path"]
    var script_uid: int = ResourceLoader.get_resource_uid(script_path)
    var uid_field: String = ""
    if script_uid != ResourceUID.INVALID_ID:
        uid_field = " uid=" + var_to_str(ResourceUID.id_to_text(script_uid))
    var text: String = "[gd_resource type=%s script_class=%s format=3 uid=%s]\n\n" % [
        var_to_str(str(script_class["native"])),
        var_to_str(wanted),
        var_to_str(ResourceUID.id_to_text(ResourceUID.create_id())),
    ]
    text += "[ext_resource type=\"Script\"%s path=%s id=\"%s\"]\n\n" % [uid_field, var_to_str(script_path), SCRIPT_ID]
    text += "[resource]\nscript = ExtResource(\"%s\")\n" % SCRIPT_ID
    var file: FileAccess = FileAccess.open(res_path, FileAccess.WRITE)
    if file == null:
        return FileAccess.get_open_error()
    var stored: bool = file.store_string(text)
    file.close()
    if stored:
        return OK
    # The file is the one this call made: half a resource must not stay behind.
    DirAccess.remove_absolute(ProjectSettings.globalize_path(res_path))
    return ERR_FILE_CANT_WRITE

## Whether a resource class only serves to be extended. The engine makes an instance of it all the
## same; what gives it away are required virtual methods of its own.
func _is_virtual(native: String) -> bool:
    if UNMARKED_VIRTUAL.has(native):
        return true
    for method: Dictionary in ClassDB.class_get_method_list(native, true):
        if int(method["flags"]) & METHOD_FLAG_VIRTUAL_REQUIRED:
            return true
    return false

func _virtual_problem(native: String) -> String:
    var usable: PackedStringArray = PackedStringArray()
    for candidate: String in ClassDB.get_inheriters_from_class(native):
        if ClassDB.can_instantiate(candidate) and not _is_virtual(candidate):
            usable.append(candidate)
    usable.sort()
    var problem: String = "%s is a virtual class: an empty one does nothing, so no resource of it was made. " % native
    if usable.is_empty():
        return problem + "Use a script class that extends it"
    return problem + "Use a class that extends it: " + ", ".join(usable)

func _refuse(peer: WebSocketPeer, cmd_id: String, message: String, code: String = "") -> void:
    if code.is_empty():
        _bridge.call("send_error", peer, cmd_id, message)
    else:
        _bridge.call("send_error", peer, cmd_id, message, code)
