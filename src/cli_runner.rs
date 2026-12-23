use crate::error::{McpError, Result};
use crate::godot::json_text;
use crate::progress::{self, ProgressSink};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const VALIDATE_TIMEOUT: Duration = Duration::from_secs(30);
const CLASS_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const SCRIPT_OUTPUT_CAP: usize = 64 * 1024;
/// How much of each stream a pack run keeps: its load errors come at the start, and a game
/// prints far more than a script before it is stopped.
const PACK_OUTPUT_CAP: usize = 1024 * 1024;
/// Where a `godot_run_script` stream that outgrew [`SCRIPT_OUTPUT_CAP`] is kept whole, inside the
/// project's cache folder, in files of the run's [`LogSlot`]. The next run in the slot replaces
/// them.
const SCRIPT_LOG_DIR: &str = ".godot/godot-mcp";

/// The log slots in use, by log folder: script runs in one project that work at the same time
/// each take the lowest free slot, so they never write or remove each other's logs.
static LOG_SLOTS: Mutex<Vec<(PathBuf, usize)>> = Mutex::new(Vec::new());

/// A running script's pair of log files: slot 1 is `script-run.stdout.log` and
/// `script-run.stderr.log`, slot 2 `script-run-2.stdout.log` and so on. Freed when dropped.
struct LogSlot {
    dir: PathBuf,
    slot: usize,
}

impl LogSlot {
    fn take(dir: PathBuf) -> Self {
        let mut slots = lock_ignoring_poison(&LOG_SLOTS);
        let slot = (1..)
            .find(|candidate| {
                !slots
                    .iter()
                    .any(|(used_dir, used)| used_dir == &dir && used == candidate)
            })
            .unwrap_or(1);
        slots.push((dir.clone(), slot));
        Self { dir, slot }
    }

    fn file(&self, stream: &str) -> PathBuf {
        let name = if self.slot == 1 {
            format!("script-run.{stream}.log")
        } else {
            format!("script-run-{}.{stream}.log", self.slot)
        };
        self.dir.join(name)
    }
}

impl Drop for LogSlot {
    fn drop(&mut self) {
        let mut slots = lock_ignoring_poison(&LOG_SLOTS);
        if let Some(index) = slots
            .iter()
            .position(|(dir, slot)| dir == &self.dir && *slot == self.slot)
        {
            slots.swap_remove(index);
        }
    }
}
/// A script printing without end must not fill the disk: its log stops here.
const SCRIPT_LOG_CAP: u64 = 256 * 1024 * 1024;
/// Output reaches the MCP client at most this often; the answer holds every line anyway.
const PROGRESS_OUTPUT_INTERVAL: Duration = Duration::from_millis(250);
/// Without new output, how often the client still hears that the script is running.
const PROGRESS_HEARTBEAT: Duration = Duration::from_secs(5);
const PROGRESS_LINE_CHARS: usize = 500;
/// How long to keep reading after the process tree was killed. A grandchild that
/// survived the kill must not hold the tool open.
const READER_DRAIN: Duration = Duration::from_secs(2);
/// How long the system's kill command may take before the answer goes out without it.
#[cfg(windows)]
const KILL_WAIT: Duration = Duration::from_secs(10);
/// After a `SCRIPT ERROR`, this much silence means the main loop is idle and the
/// process is not going to quit on its own. A script error in `_init` leaves Godot running.
const SCRIPT_ERROR_IDLE: Duration = Duration::from_millis(1500);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(120);
const PRESETS_TIMEOUT: Duration = Duration::from_secs(30);
/// What one Godot process that writes binary uids always gets: its start in a large project.
const BINARY_UIDS_BASE: Duration = Duration::from_secs(30);
/// Added for each file it writes.
const BINARY_UIDS_PER_FILE: Duration = Duration::from_millis(500);
/// Added for each MiB of those files. `ResourceSaver.set_uid` reads and writes the whole file
/// (a compressed one is decompressed and compressed again): Godot 4.8 takes about 35 ms per MiB
/// of compressed mesh on an idle machine, so this leaves room for a busy one.
const BINARY_UIDS_PER_MIB: Duration = Duration::from_millis(300);
/// The most one such process gets.
const BINARY_UIDS_MAX: Duration = Duration::from_secs(1800);

/// How long one Godot process may take to write the uids of `files` binary resources that hold
/// `bytes` in all.
pub fn binary_uid_limit(files: usize, bytes: u64) -> Duration {
    let files = u32::try_from(files).unwrap_or(u32::MAX);
    let mib = u32::try_from(bytes.div_ceil(1 << 20)).unwrap_or(u32::MAX);
    BINARY_UIDS_BASE
        .saturating_add(BINARY_UIDS_PER_FILE.saturating_mul(files))
        .saturating_add(BINARY_UIDS_PER_MIB.saturating_mul(mib))
        .min(BINARY_UIDS_MAX)
}

/// One `SCRIPT ERROR` block from a headless script run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptErrorLoc {
    pub message: String,
    pub file: String,
    pub line: u32,
}

/// What `godot --headless -s` printed, and whether the timeout killed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptRun {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// A `SCRIPT ERROR` was printed and the process then sat idle, so it was stopped
    /// instead of waiting out the timeout.
    pub stopped_idle: bool,
    pub stdout: String,
    pub stderr: String,
    pub script_errors: Vec<ScriptErrorLoc>,
    /// All the bytes each stream carried; `stdout` and `stderr` hold the last 64 KiB of them.
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    /// The file holding a stream that outgrew what the answer holds.
    pub stdout_log: Option<PathBuf>,
    pub stderr_log: Option<PathBuf>,
    /// Why a stream that outgrew the answer could not be kept whole.
    pub log_error: Option<String>,
    /// The project turned off flushing `print()`, so a killed process loses what Godot still held.
    /// Never true on Windows, where Godot flushes all the same.
    pub stdout_buffered: bool,
}

/// What the world map process left: its run, the answer JSON and the PNG, when they were written.
#[derive(Debug)]
pub struct WorldMapRun {
    pub run: ScriptRun,
    pub answer: Option<String>,
    pub image: Option<Vec<u8>>,
    /// The map as a JPEG at most 1024 pixels on a side, small enough to return inline.
    pub preview: Option<Vec<u8>>,
}

/// What `godot --headless --path <project> --import` printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRun {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

/// What a bounded headless Godot run printed: an import or an export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadlessRun {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration: Duration,
}

/// The kind of export `godot --export-*` makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportMode {
    /// Project data only, as a `.pck` or `.zip`: `--export-pack`.
    Pack,
    /// The game with a release export template: `--export-release`.
    Release,
    /// The game with a debug export template: `--export-debug`.
    Debug,
}

impl ExportMode {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Pack => "--export-pack",
            Self::Release => "--export-release",
            Self::Debug => "--export-debug",
        }
    }
}

/// What the engine can create under a built-in class name (CA-11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassKind {
    /// A `Node` class that can be instantiated: a valid scene root.
    Scene,
    /// A `Resource` class that can be instantiated: a valid resource class.
    Resource,
    /// A `Resource` class the engine can instantiate but leaves methods of to a subclass, such as
    /// `Texture2D`: only a script or an engine class that extends it is of use.
    Virtual,
    /// Any other class the engine has: a script can extend it, no scene or resource is made of it.
    Other,
    /// The engine has no class of that name. An extension of a project may still add it: the
    /// engine is asked outside every project.
    Unknown,
}

/// The script the class check runs: it lists every built-in class by what the engine can create
/// under its name, a `Node` (a scene root), a `Resource`, a `Resource` that only serves to be
/// extended, or neither. `ClassDB` does not tell the third kind from the second: such a class has
/// required virtual methods of its own, except two that Godot 4.5 does not mark. Fixed text with
/// no input: the names are looked up in its answer, so no name reaches the engine at all.
const CLASS_LIST_SCRIPT: &str = "extends SceneTree

func _init() -> void:
\tvar scene: PackedStringArray = PackedStringArray()
\tvar resource: PackedStringArray = PackedStringArray()
\tvar virtual: PackedStringArray = PackedStringArray()
\tvar other: PackedStringArray = PackedStringArray()
\tvar parents: Dictionary = {}
\tfor name: String in ClassDB.get_class_list():
\t\tparents[name] = String(ClassDB.get_parent_class(name))
\t\tvar made: bool = ClassDB.can_instantiate(name)
\t\tif made and ClassDB.is_parent_class(name, \"Node\"):
\t\t\tscene.append(name)
\t\telif made and ClassDB.is_parent_class(name, \"Resource\"):
\t\t\tif is_virtual(name):
\t\t\t\tvirtual.append(name)
\t\t\telse:
\t\t\t\tresource.append(name)
\t\telse:
\t\t\tother.append(name)
\tprint(\"GODOT_MCP_CLASSES=\", JSON.stringify({\"scene\": scene, \"resource\": resource, \"virtual\": virtual, \"other\": other, \"parents\": parents}))
\tquit()

func is_virtual(name: String) -> bool:
\tif name in [\"AudioStream\", \"VideoStream\"]:
\t\treturn true
\tfor method: Dictionary in ClassDB.class_get_method_list(name, true):
\t\tif int(method[\"flags\"]) & METHOD_FLAG_VIRTUAL_REQUIRED:
\t\t\treturn true
\treturn false
";

const CLASS_LIST_MARKER: &str = "GODOT_MCP_CLASSES=";

/// What identifies one Godot executable on disk: where it is, its size and when it was written.
/// Another build put at the same path has another stamp, so what the old one said is asked again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BinaryStamp {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl BinaryStamp {
    /// The stamp of the executable `binary` starts, found on the `PATH` when it is a bare name
    /// (only Windows starts a bare name from the working folder first, as `Command` does).
    /// `None` when it cannot be found: then nothing is kept and every call asks the engine.
    /// A wrapper script that starts the engine is stamped itself: replacing the engine behind it
    /// is seen only after the server restarts.
    fn of(binary: &Path) -> Option<Self> {
        let bare = binary.components().count() == 1;
        let path = if bare && !(cfg!(windows) && binary.is_file()) {
            find_on_path(binary)?
        } else {
            binary.to_path_buf()
        };
        let metadata = std::fs::metadata(&path).ok()?;
        Some(Self {
            path,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
}

fn find_on_path(name: &Path) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH")?).collect();
    dirs.iter().find_map(|dir| {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        let exe = candidate.with_extension("exe");
        (cfg!(windows) && exe.is_file()).then_some(exe)
    })
}

/// What the engine said about itself, kept for the executable that said it: the answers depend
/// on the build only, never on a project.
#[derive(Debug, Default)]
struct EngineFacts {
    classes: Option<(BinaryStamp, Arc<ClassTable>)>,
    version: Option<(BinaryStamp, String)>,
}

/// The built-in classes of the engine, by kind.
#[derive(Debug, Default, serde::Deserialize)]
struct ClassTable {
    scene: std::collections::HashSet<String>,
    resource: std::collections::HashSet<String>,
    #[serde(default, rename = "virtual")]
    virtual_resource: std::collections::HashSet<String>,
    other: std::collections::HashSet<String>,
    /// Every class with the class it extends; "" for `Object`.
    #[serde(default)]
    parents: std::collections::HashMap<String, String>,
}

impl ClassTable {
    fn kind(&self, class: &str) -> ClassKind {
        if self.scene.contains(class) {
            ClassKind::Scene
        } else if self.resource.contains(class) {
            ClassKind::Resource
        } else if self.virtual_resource.contains(class) {
            ClassKind::Virtual
        } else if self.other.contains(class) {
            ClassKind::Other
        } else {
            ClassKind::Unknown
        }
    }

    /// The resource classes that can be created and extend `base`, by name.
    fn resources_of(&self, base: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .resource
            .iter()
            .filter(|class| self.is_a(class, base) == Some(true))
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// Whether `class` is `base` or extends it; `None` when the engine lists one of them not.
    fn is_a(&self, class: &str, base: &str) -> Option<bool> {
        if !self.parents.contains_key(base) {
            return None;
        }
        let mut current = self.parents.get_key_value(class)?.0;
        // A class has far fewer ancestors than there are classes; a loop ends here.
        for _ in 0..self.parents.len() {
            if current == base {
                return Some(true);
            }
            match self.parents.get(current) {
                Some(parent) if !parent.is_empty() => current = parent,
                _ => return Some(false),
            }
        }
        None
    }
}

/// The script that reads and changes `export_presets.cfg` with Godot's own `ConfigFile`, as the
/// editor's Export dialog stores it. Fixed text: the request reaches it as `res://request.json`
/// of its throw-away project, never inside the source or on the command line.
const EXPORT_PRESETS_SCRIPT: &str = r#"extends SceneTree

const STRING_FIELDS: Array[String] = ["export_path", "export_filter", "include_filter", "exclude_filter", "custom_features"]


func _init() -> void:
	print("GODOT_MCP_PRESETS=", JSON.stringify(_answer()))
	quit()


func _answer() -> Dictionary:
	var request: Variant = JSON.parse_string(FileAccess.get_file_as_string("res://request.json"))
	if typeof(request) != TYPE_DICTIONARY:
		return {"error": "BAD_REQUEST", "message": "the request could not be read"}
	var file: String = str(request.get("file", ""))
	var config: ConfigFile = ConfigFile.new()
	var exists: bool = FileAccess.file_exists(file)
	if exists:
		var loaded: Error = config.load(file)
		if loaded != OK:
			return {"error": "UNREADABLE", "message": error_string(loaded)}
	if str(request.get("action", "")) == "list":
		var presets: Array = []
		for section: String in _preset_sections(config):
			presets.append(_describe(config, section))
		return {"file_exists": exists, "presets": presets}
	return _change(config, file, request)


# The sections Godot loads: preset.0, preset.1, ... up to the first missing number.
func _preset_sections(config: ConfigFile) -> Array[String]:
	var sections: Array[String] = []
	while config.has_section("preset.%d" % sections.size()):
		sections.append("preset.%d" % sections.size())
	return sections


func _describe(config: ConfigFile, section: String) -> Dictionary:
	var preset: Dictionary = {"index": section.get_slice(".", 1).to_int()}
	for key: String in config.get_section_keys(section):
		preset[key] = _plain(config.get_value(section, key))
	var options: Dictionary = {}
	var options_section: String = section + ".options"
	if config.has_section(options_section):
		for key: String in config.get_section_keys(options_section):
			options[key] = _plain(config.get_value(options_section, key))
	preset["options"] = options
	return preset


func _plain(value: Variant) -> Variant:
	match typeof(value):
		TYPE_NIL, TYPE_BOOL, TYPE_INT, TYPE_FLOAT, TYPE_STRING:
			return value
		TYPE_STRING_NAME:
			return str(value)
		TYPE_PACKED_STRING_ARRAY:
			return Array(value)
	return var_to_str(value)


func _change(config: ConfigFile, file: String, request: Dictionary) -> Dictionary:
	var name: String = str(request.get("name", ""))
	var sections: Array[String] = _preset_sections(config)
	var section: String = ""
	var names: Array = []
	for candidate: String in sections:
		var candidate_name: String = str(config.get_value(candidate, "name", ""))
		names.append(candidate_name)
		if candidate_name == name and section == "":
			section = candidate
	var platform: String = str(request.get("platform", ""))
	var created: bool = false
	if section == "":
		if not bool(request.get("create", false)):
			return {"error": "NOT_FOUND", "names": names}
		section = "preset.%d" % sections.size()
		config.set_value(section, "name", name)
		config.set_value(section, "platform", platform)
		config.set_value(section, "dedicated_server", false)
		config.set_value(section, "custom_features", "")
		config.set_value(section, "export_filter", "all_resources")
		config.set_value(section, "include_filter", "")
		config.set_value(section, "exclude_filter", "")
		config.set_value(section, "export_path", "")
		created = true
	elif platform != "" and platform != str(config.get_value(section, "platform", "")):
		return {"error": "PLATFORM", "platform": str(config.get_value(section, "platform", ""))}
	var changed: Array = []
	for field: String in STRING_FIELDS:
		if request.has(field):
			var text: String = str(request[field])
			if created or str(config.get_value(section, field, "")) != text:
				changed.append(field)
			config.set_value(section, field, text)
	if request.has("export_files") and typeof(request["export_files"]) == TYPE_ARRAY:
		var files: PackedStringArray = PackedStringArray()
		for listed: Variant in request["export_files"]:
			files.append(str(listed))
		var old_files: Variant = config.get_value(section, "export_files", PackedStringArray())
		if created or typeof(old_files) != TYPE_PACKED_STRING_ARRAY or old_files != files:
			changed.append("export_files")
		config.set_value(section, "export_files", files)
	var new_options: Array = []
	var options: Variant = request.get("options", {})
	if typeof(options) == TYPE_DICTIONARY:
		var options_section: String = section + ".options"
		for key: Variant in options:
			var had: bool = config.has_section_key(options_section, key)
			var old: Variant = config.get_value(options_section, key) if had else null
			var value: Variant = _typed(options[key], old)
			if had and typeof(value) != typeof(old):
				return {"error": "TYPE", "option": key, "expected": type_string(typeof(old))}
			if not had:
				new_options.append(key)
			if not had or value != old:
				changed.append("options/" + str(key))
			config.set_value(options_section, key, value)
	var saved: Error = config.save(file)
	if saved != OK:
		return {"error": "UNWRITABLE", "message": error_string(saved)}
	return {"created": created, "changed": changed, "new_options": new_options, "preset": _describe(config, section)}


# JSON has one number type: a whole number is stored as an int unless the option holds a float.
# A Color option takes "Color(r, g, b, a)" or an HTML colour; an unstored option takes the
# Color(...) form only, since an HTML colour may as well be a string option's text.
func _typed(value: Variant, old: Variant) -> Variant:
	if typeof(value) == TYPE_STRING and (typeof(old) == TYPE_COLOR or (old == null and str(value).strip_edges().begins_with("Color("))):
		var colour: Variant = _colour(str(value), typeof(old) == TYPE_COLOR)
		return value if colour == null else colour
	if typeof(value) == TYPE_FLOAT:
		if typeof(old) == TYPE_FLOAT:
			return value
		if value == floorf(value) and absf(value) <= 9007199254740991:
			return int(value)
	return value


# Parsed by hand rather than with str_to_var: a request never builds a Variant from text.
func _colour(text: String, html: bool) -> Variant:
	var trimmed: String = text.strip_edges()
	if trimmed.begins_with("Color(") and trimmed.ends_with(")"):
		var parts: PackedStringArray = trimmed.substr(6, trimmed.length() - 7).split(",")
		if parts.size() != 3 and parts.size() != 4:
			return null
		var components: Array[float] = []
		for part: String in parts:
			if not part.strip_edges().is_valid_float():
				return null
			components.append(part.strip_edges().to_float())
		if components.size() == 3:
			components.append(1.0)
		return Color(components[0], components[1], components[2], components[3])
	# 35 is the hash sign: its quoted form would end the Rust raw string this source sits in.
	if html and trimmed.length() > 1 and trimmed.unicode_at(0) == 35 and Color.html_is_valid(trimmed):
		return Color.html(trimmed)
	return null
"#;

/// The script that writes uids back into binary resources. Fixed text: the pairs come from the
/// JSON file named by its first user argument.
const SET_BINARY_UIDS_SCRIPT: &str = r#"extends SceneTree


func _init() -> void:
	var args: PackedStringArray = OS.get_cmdline_user_args()
	var request: Variant = JSON.parse_string(FileAccess.get_file_as_string(args[0] if args.size() > 0 else ""))
	if typeof(request) == TYPE_ARRAY:
		for item: Variant in request:
			if typeof(item) != TYPE_DICTIONARY:
				continue
			var path: String = str(item.get("path", ""))
			var id: int = ResourceUID.text_to_id(str(item.get("uid", "")))
			if path.begins_with("res://") and id != ResourceUID.INVALID_ID:
				print("GODOT_MCP_UID ", path, " ", error_string(ResourceSaver.set_uid(path, id)))
	print("GODOT_MCP_UIDS_DONE")
	quit()
"#;

/// The main script of an import parameter call. Fixed text: the request reaches it as
/// `res://request.json`, and the work is done by the addon's `editor/import_ops.gd`, copied next
/// to it as `res://import_ops.gd`.
const IMPORT_PARAMS_SCRIPT: &str = r#"extends SceneTree


func _init() -> void:
	print("GODOT_MCP_IMPORT=", JSON.stringify(_answer()))
	quit()


func _answer() -> Dictionary:
	var request: Variant = JSON.parse_string(FileAccess.get_file_as_string("res://request.json"))
	if typeof(request) != TYPE_DICTIONARY:
		return {"error": "BAD_REQUEST", "message": "the request could not be read"}
	var ops: GDScript = load("res://import_ops.gd")
	var action: String = str(request.get("action", ""))
	if action == "get_many" or action == "set_many":
		var files: Variant = request.get("files", [])
		var results: Array = []
		if typeof(files) == TYPE_ARRAY:
			for item: Variant in files:
				var one: String = str(item)
				var answer: Dictionary = ops.call("describe", one) if action == "get_many" else ops.call("change", one, request)
				answer["file"] = one
				results.append(answer)
		return {"results": results}
	var file: String = str(request.get("file", ""))
	if action == "get":
		return ops.call("describe", file)
	return ops.call("change", file, request)
"#;

const IMPORT_OPS_SOURCE: &str = include_str!("../addons/godot_mcp/editor/import_ops.gd");

/// The main script of a resource property change without the editor. Fixed text: the request
/// reaches it as a JSON file named after `--`, and the work is done by the addon's
/// `core/property_values.gd`, the code the editor bridge uses, copied next to the request.
const SET_RESOURCE_SCRIPT: &str = r#"extends SceneTree


func _initialize() -> void:
	print("GODOT_MCP_RESOURCE=", JSON.stringify(_answer()))
	quit()


func _answer() -> Dictionary:
	var args: PackedStringArray = OS.get_cmdline_user_args()
	if args.is_empty():
		return {"error": "the request file was not named"}
	var request: Variant = JSON.parse_string(FileAccess.get_file_as_string(args[0]))
	if typeof(request) != TYPE_DICTIONARY:
		return {"error": "the request could not be read"}
	var ops: GDScript = load(args[0].get_base_dir().path_join("property_values.gd"))
	if ops == null:
		return {"error": "the property conversion script could not be loaded"}
	var properties: Variant = request.get("properties", {})
	if typeof(properties) != TYPE_DICTIONARY:
		return {"error": "properties must be an object"}
	var plan: Dictionary = ops.call("plan_resource_change", str(request.get("resource_path", "")), properties)
	if plan.has("error"):
		return {"error": str(plan["error"])}
	var resource: Resource = plan["resource"]
	var saved: Error = ops.call("store_resource_values", resource, plan["values"], plan["before"])
	if saved != OK:
		return {"error": "No properties were changed: saving %s failed (%s). Check that the file is writable." % [resource.resource_path, error_string(saved)]}
	return {
		"resource_path": resource.resource_path,
		"class": resource.get_class(),
		"changed": ops.call("resource_change_report", resource, plan["values"], plan["before"]),
		"saved": true,
	}
"#;

const PROPERTY_VALUES_SOURCE: &str = include_str!("../addons/godot_mcp/core/property_values.gd");

/// What [`CliRunner::set_resource_properties`] printed before the marker line holds its answer.
pub const SET_RESOURCE_MARKER: &str = "GODOT_MCP_RESOURCE=";

/// What the engine knows about a project setting, from [`CliRunner::setting_type`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingType {
    /// The Variant type name, as `type_string` gives it (`Color`, `int`, `String`, ...); `None`
    /// when the engine defines no such setting and `project.godot` holds none.
    pub type_name: Option<String>,
    /// The value converted to that type, as `project.godot` stores it. Only given for a type
    /// that is not a string, number or boolean, and only when the value could be converted; also
    /// given without a type for an array or object value of a setting nobody defines. For a
    /// value text ([`CliRunner::setting_from_text`]) it is the parsed value, on one line.
    pub text: Option<String>,
    /// The type of the value a value text parsed to (`Dictionary`, `Vector4`, ...); only given
    /// by [`CliRunner::setting_from_text`].
    pub value_type: Option<String>,
    /// Whether the engine defines the setting itself (a feature override counts as its base, and
    /// `importer_defaults/<name>` as defined), so its type is fixed whatever `project.godot`
    /// stores. A project's own setting, such as `shader_globals/<name>`, is not defined.
    pub defined: bool,
}

/// The script the setting type check runs. Fixed text: the request reaches it as
/// `res://request.json` of its throw-away project, never inside the source or on the command
/// line. A string becomes a value of another type only as an HTML color for a Color, or as the
/// text Godot writes for that type (`Vector2i(1152, 648)`, `{"key": 1}`); never as an Object,
/// and a text with any constructor that is not a built-in type is refused before it is parsed.
/// A JSON array or object becomes an Array, a Dictionary or a packed array, a whole number in it
/// an int. The text it answers is one line: strings in it are escaped. `importer_defaults/<name>`
/// with nothing stored is a Dictionary. A request with `text` instead of `value` is a value text
/// parsed as project.godot is (`str_to_var`, built-in constructors only), answered with the
/// value's own type and its text beside the setting's type. The editor runs the same rules
/// (`_setting_from_value` in `addons/godot_mcp/bridge_server.gd`), and both use
/// `core/property_values.gd`, copied next to the request, for packed arrays and value texts.
const SETTING_TYPE_SCRIPT: &str = r#"extends SceneTree

const Values: GDScript = preload("res://property_values.gd")
const PLAIN_TYPES: Array[int] = [TYPE_STRING, TYPE_BOOL, TYPE_INT, TYPE_FLOAT]
## A setting under this prefix that is neither stored nor defined is an importer's defaults: a
## Dictionary of import options, as the Import dock's "Set as Default" stores it.
const IMPORTER_DEFAULTS: String = "importer_defaults/"


func _init() -> void:
	print("GODOT_MCP_SETTING=", JSON.stringify(_answer()))
	quit()


func _answer() -> Dictionary:
	var request: Variant = JSON.parse_string(FileAccess.get_file_as_string("res://request.json"))
	if typeof(request) != TYPE_DICTIONARY:
		return {"error": "the request could not be read"}
	var key: String = str(request.get("key", ""))
	var value: Variant = request.get("value")
	var defined: bool = not _defined_key(key).is_empty() or key.begins_with(IMPORTER_DEFAULTS)
	var type: int = TYPE_NIL
	if request.has("stored"):
		var stored: String = str(request["stored"]).strip_edges()
		if stored.begins_with("Object(") or not Values.text_builds_no_object(stored):
			return {"type": "Object"}
		var current: Variant = str_to_var(stored)
		if current == null:
			return {"error": "the value stored in project.godot could not be read"}
		type = typeof(current)
	else:
		var definition: String = _defined_key(key)
		if not definition.is_empty():
			type = typeof(ProjectSettings.get_setting(definition))
		elif key.begins_with(IMPORTER_DEFAULTS):
			type = TYPE_DICTIONARY
	if request.has("text"):
		var parsed: Dictionary = _parse_text(str(request["text"]))
		if parsed.has("error"):
			return parsed
		var literal: Variant = parsed["value"]
		if type == TYPE_FLOAT and typeof(literal) == TYPE_INT:
			literal = float(literal)
		var read: Dictionary = {"value_type": type_string(typeof(literal)), "text": _text(literal), "defined": defined}
		if type != TYPE_NIL:
			read["type"] = type_string(type)
		return read
	if type == TYPE_NIL:
		# A setting nobody defines keeps the type of the value; an array or object is converted.
		if value is Array or value is Dictionary:
			return {"text": _text(_from_json(value)), "defined": defined}
		return {"defined": defined}
	var answer: Dictionary = {"type": type_string(type), "defined": defined}
	if type in PLAIN_TYPES:
		return answer
	var converted: Variant = _convert(value, type)
	if converted != null:
		answer["text"] = _text(converted)
	return answer


## A value text as project.godot holds one, parsed: {"value"}, or {"error"} when it uses a
## constructor that is not a built-in type (so no Object is created and no Resource loaded), does
## not parse, or is null.
func _parse_text(raw: String) -> Dictionary:
	var text: String = raw.strip_edges()
	if text.is_empty():
		return {"error": "value_text is empty: give a value as project.godot stores it, such as Vector2i(1152, 648) or {\"key\": 1}"}
	if text.begins_with("Object(") or not Values.text_builds_no_object(text):
		return {"error": "value_text uses a constructor that is not a built-in type (an Object or a Resource) or a ; comment; only built-in types such as Vector4(0, 1, 0, 0) or Color(1, 1, 1, 1) are parsed"}
	var parsed: Variant = str_to_var(text)
	if parsed == null:
		return {"error": "value_text is not a value Godot can read: give it as project.godot stores it, such as Vector2i(1152, 648), \"text\" or {\"key\": Vector4(0, 1, 0, 0)}; to remove the setting pass remove: true"}
	return {"value": parsed}


## The setting the engine defines for key; a feature override (`name.mobile`) has the type of
## its base setting.
func _defined_key(key: String) -> String:
	if ProjectSettings.has_setting(key):
		return key
	var last: String = key.get_slice("/", key.get_slice_count("/") - 1)
	if last.contains("."):
		var base: String = key.substr(0, key.rfind("."))
		if ProjectSettings.has_setting(base):
			return base
	return ""


func _convert(value: Variant, type: int) -> Variant:
	if (type == TYPE_DICTIONARY or type == TYPE_ARRAY) and typeof(value) == type:
		return _from_json(value)
	if value is Array and Values.PACKED_ELEMENTS.has(type):
		return Values.packed_array_from(type, value).get("value")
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
	if type == TYPE_OBJECT or not _opens_as(text, type) or not Values.text_builds_no_object(text):
		return null
	var parsed: Variant = str_to_var(text)
	if typeof(parsed) == type:
		return parsed
	return null


## Whether text starts the way project.godot writes a value of type.
func _opens_as(text: String, type: int) -> bool:
	if type == TYPE_DICTIONARY:
		return text.begins_with("{") or text.begins_with("Dictionary[")
	if type == TYPE_ARRAY:
		return text.begins_with("[") or text.begins_with("Array[")
	return text.begins_with(type_string(type) + "(")


## A JSON value as a setting holds it: a whole number becomes an int (JSON does not tell 3 from
## 3.0), arrays and objects are converted entry by entry, anything else is kept.
func _from_json(value: Variant) -> Variant:
	if value is Dictionary:
		var entries: Dictionary = {}
		for entry_key: Variant in value:
			entries[entry_key] = _from_json(value[entry_key])
		return entries
	if value is Array:
		var items: Array = []
		for item: Variant in value:
			items.append(_from_json(item))
		return items
	if typeof(value) == TYPE_FLOAT:
		var number: float = value
		if is_finite(number) and number == floorf(number) and absf(number) <= Values.MAX_EXACT_WHOLE:
			return int(number)
	return value


## A value as project.godot stores it, on one line: strings escaped, so no value adds a line.
func _text(value: Variant) -> String:
	match typeof(value):
		TYPE_STRING:
			return "\"" + (value as String).c_escape() + "\""
		TYPE_STRING_NAME:
			return "&\"" + String(value).c_escape() + "\""
		TYPE_NODE_PATH:
			return "^\"" + String(value).c_escape() + "\""
		TYPE_DICTIONARY:
			var dictionary: Dictionary = value
			if not dictionary.is_typed():
				var pairs: PackedStringArray = []
				for entry_key: Variant in dictionary:
					pairs.append(_text(entry_key) + ": " + _text(dictionary[entry_key]))
				return "{" + ", ".join(pairs) + "}"
		TYPE_ARRAY:
			var array: Array = value
			if not array.is_typed():
				var items: PackedStringArray = []
				for item: Variant in array:
					items.append(_text(item))
				return "[" + ", ".join(items) + "]"
		TYPE_PACKED_STRING_ARRAY:
			var strings: PackedStringArray = []
			for item: String in value:
				strings.append(_text(item))
			return "PackedStringArray(" + ", ".join(strings) + ")"
	return var_to_str(value)
"#;

const SHADER_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const SHADER_CHECK_MARKER: &str = "GODOT_MCP_SHADER=";

/// The script the shader check runs. Fixed text: the shader path reaches it only as a user
/// argument after `--`, never inside the source. Loading the shader runs the preprocessor
/// (includes, defines); asking for its RID hands the result to the rendering server, whose
/// headless (dummy) renderer compiles it with the engine's shader compiler. That compiler
/// reports an error as a shader error with its file and line, which the logger collects.
const SHADER_CHECK_SCRIPT: &str = "extends SceneTree

class Collector extends Logger:
	var errors: Array = []
	var other: Array = []
	var mutex: Mutex = Mutex.new()

	func _log_error(_function: String, file: String, line: int, code: String, rationale: String, _editor_notify: bool, error_type: int, _script_backtraces: Array[ScriptBacktrace]) -> void:
		mutex.lock()
		if error_type == ERROR_TYPE_SHADER:
			errors.append({\"file\": file, \"line\": line, \"message\": code})
		elif error_type != ERROR_TYPE_WARNING and rationale != \"Shader compilation failed.\":
			other.append(rationale if not rationale.is_empty() else code)
		mutex.unlock()

	func _log_message(_message: String, _error: bool) -> void:
		pass

func _init() -> void:
	var args: PackedStringArray = OS.get_cmdline_user_args()
	var path: String = args[0] if args.size() > 0 else \"\"
	var collector: Collector = Collector.new()
	OS.add_logger(collector)
	var shader: Shader = null
	if path.begins_with(\"res://\"):
		shader = ResourceLoader.load(path, \"Shader\", ResourceLoader.CACHE_MODE_IGNORE) as Shader
	if shader != null:
		shader.get_rid()
	OS.remove_logger(collector)
	print(\"GODOT_MCP_SHADER=\", JSON.stringify({\"loaded\": shader != null, \"errors\": collector.errors, \"other\": collector.other}))
	quit()
";

const RESOURCE_LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const RESOURCE_LOAD_MARKER: &str = "GODOT_MCP_RESOURCE=";

/// The script the resource load check runs. Fixed text: the resource path reaches it only as a
/// user argument after `--`, never inside the source. It loads the file past the cache, as a game
/// would read it from disk, and prints whether that gave a resource and of which class.
const RESOURCE_LOAD_SCRIPT: &str = "extends SceneTree

func _init() -> void:
\tvar args: PackedStringArray = OS.get_cmdline_user_args()
\tvar path: String = args[0] if args.size() > 0 else \"\"
\tvar resource: Resource = null
\tif path.begins_with(\"res://\"):
\t\tresource = ResourceLoader.load(path, \"\", ResourceLoader.CACHE_MODE_IGNORE)
\tvar answer: Dictionary = {\"loaded\": resource != null, \"class\": resource.get_class() if resource != null else \"\"}
\tprint(\"GODOT_MCP_RESOURCE=\", JSON.stringify(answer))
\tquit()
";

/// What the resource load check saw: whether Godot loaded the file, the class it got, and
/// Godot's own messages when it did not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceLoad {
    pub loaded: bool,
    pub class: String,
    pub output: String,
}

#[derive(Clone, Debug)]
pub struct CliRunner {
    godot_binary: PathBuf,
    /// The bridge port of the server, given to the editors it launches.
    bridge_port: Option<u16>,
    /// The class list and version the executable gave, shared by every clone of this runner.
    /// Never locked across an await.
    facts: Arc<Mutex<EngineFacts>>,
}

impl CliRunner {
    pub fn new(godot_binary: PathBuf) -> Self {
        Self {
            godot_binary,
            bridge_port: None,
            facts: Arc::default(),
        }
    }

    /// Launched editors listen on `port` (as `GODOT_DEBUG_PORT`), so the server reaches the
    /// editor it launched even when that editor's project would derive another port.
    pub fn with_bridge_port(mut self, port: u16) -> Self {
        self.bridge_port = Some(port);
        self
    }

    /// The Godot executable this runner was configured with.
    pub fn binary(&self) -> &Path {
        &self.godot_binary
    }

    /// The engine version `--version` prints, asked once per executable (see [`BinaryStamp`]).
    pub async fn get_version(&self) -> Result<String> {
        let stamp = BinaryStamp::of(&self.godot_binary);
        if let Some(stamp) = &stamp
            && let Some((known, version)) = &lock_ignoring_poison(&self.facts).version
            && known == stamp
        {
            return Ok(version.clone());
        }
        let version = self.ask_version().await?;
        if let Some(stamp) = stamp {
            lock_ignoring_poison(&self.facts).version = Some((stamp, version.clone()));
        }
        Ok(version)
    }

    async fn ask_version(&self) -> Result<String> {
        let mut command = Command::new(&self.godot_binary);
        command
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(VERSION_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                McpError::Process(format!(
                    "'{} --version' did not finish within {}s",
                    self.godot_binary.display(),
                    VERSION_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| {
                McpError::Process(format!(
                    "Failed to invoke Godot executable at '{}': {e}",
                    self.godot_binary.display()
                ))
            })?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(McpError::Process(format!(
                "Godot --version exited with error: {}",
                String::from_utf8_lossy(&output.stderr)
            )))
        }
    }

    /// Asks the engine whether `class` is a built-in class, and what it can create under it.
    ///
    /// The engine lists all its classes in one bounded call of the Godot executable in a
    /// throw-away project of its own: the fixed script and an empty `project.godot` are written to
    /// a new directory under the system's temporary folder, so no project file is read or written
    /// and no project code runs. The list depends on the executable only, so it is kept for it
    /// (see [`BinaryStamp`]) and later checks start nothing. The class name must be an identifier.
    pub async fn class_kind(&self, class: &str) -> Result<ClassKind> {
        if !crate::paths::is_valid_identifier(class) {
            return Err(McpError::Validation(format!(
                "{class:?} is not a class name: use letters, digits and underscores only"
            )));
        }
        Ok(self.class_table().await?.kind(class))
    }

    /// Whether the built-in class `class` is `base` or extends it, from the same list as
    /// [`Self::class_kind`]; `None` when the engine does not have one of them.
    pub async fn class_is_a(&self, class: &str, base: &str) -> Result<Option<bool>> {
        Ok(self.class_table().await?.is_a(class, base))
    }

    /// The built-in resource classes that can be created and extend `base`, by name.
    pub async fn resource_classes_of(&self, base: &str) -> Result<Vec<String>> {
        Ok(self.class_table().await?.resources_of(base))
    }

    async fn class_table(&self) -> Result<Arc<ClassTable>> {
        let stamp = BinaryStamp::of(&self.godot_binary);
        if let Some(stamp) = &stamp
            && let Some((known, table)) = &lock_ignoring_poison(&self.facts).classes
            && known == stamp
        {
            return Ok(Arc::clone(table));
        }
        // Two first checks at the same time may both ask; both get the same answer.
        let dir = create_scratch_dir("class-check")?;
        let outcome = self.run_class_list(&dir).await;
        let _ = std::fs::remove_dir_all(&dir);
        let table = Arc::new(outcome?);
        if let Some(stamp) = stamp {
            lock_ignoring_poison(&self.facts).classes = Some((stamp, Arc::clone(&table)));
        }
        Ok(table)
    }

    async fn run_class_list(&self, dir: &Path) -> Result<ClassTable> {
        std::fs::write(dir.join("project.godot"), "config_version=5\n")?;
        let script = dir.join("class_list.gd");
        std::fs::write(&script, CLASS_LIST_SCRIPT)?;
        let mut command = Command::new(&self.godot_binary);
        command
            .arg("--headless")
            .arg("--path")
            .arg(dir)
            .arg("--script")
            .arg(&script)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(CLASS_CHECK_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                McpError::Process(format!(
                    "Godot did not answer the class check within {}s",
                    CLASS_CHECK_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| {
                McpError::Process(format!(
                    "Failed to run the Godot executable at '{}' to check the class: {e}",
                    self.godot_binary.display()
                ))
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        json_text::marked(&stdout, CLASS_LIST_MARKER).ok_or_else(|| {
            McpError::Process(format!(
                "Godot gave no answer to the class check (exit {})",
                output.status
            ))
        })
    }

    /// The type a project setting has, and `value` converted to it when it is not a string,
    /// number or boolean (see [`SettingType`]).
    ///
    /// `stored` is the text `project.godot` already holds for the key; without it the engine's
    /// own definition of the setting is used. One bounded call of the Godot executable in a
    /// throw-away project of its own, so no project file is read and no project code runs; the
    /// request travels as a JSON file, never on the command line.
    pub async fn setting_type(
        &self,
        key: &str,
        value: &serde_json::Value,
        stored: Option<&str>,
    ) -> Result<SettingType> {
        let mut request = serde_json::json!({"key": key, "value": value});
        if let Some(stored) = stored {
            request["stored"] = serde_json::Value::String(stored.to_string());
        }
        let dir = create_scratch_dir("setting-type")?;
        let outcome = self.run_setting_type(&dir, &request).await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    /// The type a project setting has and the value text `text` parsed the way `project.godot`
    /// is read (see [`SettingType`]): `type_name` is the setting's type (the stored one, else the
    /// engine's definition), `value_type` and `text` the parsed value's. A text with an Object,
    /// a Resource or a constructor that is not a built-in type is refused as a
    /// [`McpError::Validation`], as is one that does not parse.
    pub async fn setting_from_text(
        &self,
        key: &str,
        text: &str,
        stored: Option<&str>,
    ) -> Result<SettingType> {
        let mut request = serde_json::json!({"key": key, "text": text});
        if let Some(stored) = stored {
            request["stored"] = serde_json::Value::String(stored.to_string());
        }
        let dir = create_scratch_dir("setting-type")?;
        let outcome = self.run_setting_type(&dir, &request).await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    /// Loads the resource file `res_path` of `project_path` in a headless Godot and says whether
    /// that gave a resource and of which class, with Godot's output when it did not (a parse
    /// error, a missing dependency). The path travels as a user argument after `--`.
    pub async fn check_resource_load(
        &self,
        project_path: &Path,
        res_path: &str,
    ) -> Result<ResourceLoad> {
        let dir = create_scratch_dir("resource-load")?;
        let outcome = async {
            let script = dir.join("resource_load.gd");
            std::fs::write(&script, RESOURCE_LOAD_SCRIPT)?;
            self.run_script_with(
                &["--headless"],
                project_path,
                &script,
                &[res_path.to_string()],
                RESOURCE_LOAD_TIMEOUT.as_secs(),
                None,
            )
            .await
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        let run = outcome?;
        let output = strip_banner(&format!("{}\n{}", run.stdout.trim(), run.stderr.trim()))
            .trim()
            .to_string();
        let answer: serde_json::Value = json_text::marked(&run.stdout, RESOURCE_LOAD_MARKER)
            .ok_or_else(|| {
                McpError::Process(if run.timed_out {
                    format!(
                        "Godot did not finish loading {res_path} within {}s",
                        RESOURCE_LOAD_TIMEOUT.as_secs()
                    )
                } else {
                    format!("Godot gave no answer to the load check of {res_path}: {output}")
                })
            })?;
        Ok(ResourceLoad {
            loaded: answer.get("loaded").and_then(serde_json::Value::as_bool) == Some(true),
            class: answer
                .get("class")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            output,
        })
    }

    /// Compiles the shader at `res_path` with the engine's shader compiler in a headless Godot
    /// on the project, and returns what the check script printed after its marker: a JSON
    /// object `{loaded, errors: [{file, line, message}], other: [message]}`.
    pub async fn check_shader(&self, project_path: &Path, res_path: &str) -> Result<String> {
        let dir = create_scratch_dir("shader-check")?;
        let outcome = self.run_shader_check(&dir, project_path, res_path).await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    async fn run_setting_type(
        &self,
        dir: &Path,
        request: &serde_json::Value,
    ) -> Result<SettingType> {
        std::fs::write(dir.join("project.godot"), "config_version=5\n")?;
        std::fs::write(dir.join("request.json"), request.to_string())?;
        std::fs::write(dir.join("property_values.gd"), PROPERTY_VALUES_SOURCE)?;
        let script = dir.join("setting_type.gd");
        std::fs::write(&script, SETTING_TYPE_SCRIPT)?;
        let mut command = Command::new(&self.godot_binary);
        command
            .arg("--headless")
            .arg("--path")
            .arg(dir)
            .arg("--script")
            .arg(&script)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(CLASS_CHECK_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                McpError::Process(format!(
                    "Godot did not answer the setting type check within {}s",
                    CLASS_CHECK_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| {
                McpError::Process(format!(
                    "Failed to run the Godot executable at '{}' to check the setting type: {e}",
                    self.godot_binary.display()
                ))
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let answer: serde_json::Value = json_text::marked(&stdout, "GODOT_MCP_SETTING=")
            .ok_or_else(|| {
                McpError::Process(format!(
                    "Godot gave no answer to the setting type check (exit {}): {}",
                    output.status,
                    strip_banner(&String::from_utf8_lossy(&output.stderr))
                ))
            })?;
        if let Some(problem) = answer.get("error").and_then(|e| e.as_str()) {
            return Err(McpError::Validation(problem.to_string()));
        }
        let field = |name: &str| {
            answer
                .get(name)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        Ok(SettingType {
            type_name: field("type"),
            text: field("text"),
            value_type: field("value_type"),
            defined: answer.get("defined").and_then(serde_json::Value::as_bool) == Some(true),
        })
    }

    async fn run_shader_check(
        &self,
        dir: &Path,
        project_path: &Path,
        res_path: &str,
    ) -> Result<String> {
        let script = dir.join("shader_check.gd");
        std::fs::write(&script, SHADER_CHECK_SCRIPT)?;
        let run = self
            .run_script_with(
                &["--headless"],
                project_path,
                &script,
                &[res_path.to_string()],
                SHADER_CHECK_TIMEOUT.as_secs(),
                None,
            )
            .await?;
        if let Some(answer) = run
            .stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix(SHADER_CHECK_MARKER))
        {
            return Ok(answer.trim().to_string());
        }
        let mut detail = if run.timed_out {
            format!(
                "Godot did not finish the shader check within {}s",
                SHADER_CHECK_TIMEOUT.as_secs()
            )
        } else {
            format!(
                "Godot gave no answer to the shader check (exit {})",
                run.exit_code
                    .map_or_else(|| "unknown".to_string(), |code| code.to_string())
            )
        };
        let output = format!("{}\n{}", run.stdout.trim(), run.stderr.trim());
        let output = output.trim();
        if !output.is_empty() {
            let start = output
                .char_indices()
                .rev()
                .nth(1999)
                .map_or(0, |(index, _)| index);
            detail.push_str(&format!("; its output ends with:\n{}", &output[start..]));
        }
        Err(McpError::Process(detail))
    }

    /// Launch Godot Editor for a designated project directory.
    ///
    /// The handle is returned so the server can tell when the editor exits; dropping it neither
    /// stops nor waits for the editor.
    pub async fn launch_editor(&self, project_path: &Path) -> Result<Child> {
        let mut cmd = Command::new(&self.godot_binary);
        cmd.arg("--editor").arg("--path").arg(project_path);
        if let Some(port) = self.bridge_port {
            cmd.env("GODOT_DEBUG_PORT", port.to_string());
        }
        spawn_detached(&mut cmd, "Godot Editor")
    }

    /// Run the game project or specific scene.
    ///
    /// The game's own output must never reach this process's stdout, which carries the MCP
    /// JSON-RPC stream, so all standard streams are detached.
    pub async fn run_project(&self, project_path: &Path, scene: Option<&str>) -> Result<u32> {
        let mut cmd = Command::new(&self.godot_binary);
        cmd.arg("--path").arg(project_path);
        if let Some(scene_file) = scene {
            cmd.arg(scene_file);
        }
        let child = spawn_detached(&mut cmd, "Godot project")?;
        process_id(&child, "Godot project")
    }

    /// Runs a `SceneTree` script headless: `godot --headless --path <project> -s <script> [-- args]`.
    ///
    /// On timeout the process group is killed. Stdout and stderr are captured and never inherited,
    /// so they cannot corrupt the MCP stream. `user_args` are placed after `--`. `fixed_fps` adds
    /// `--fixed-fps <fps>`: frames no longer wait for the clock, each one advancing `1/fps` of game
    /// time. A stream that outgrows the answer is kept whole in the project's cache folder.
    pub async fn run_script(
        &self,
        project_path: &Path,
        script_path: &Path,
        user_args: &[String],
        timeout_seconds: u64,
        fixed_fps: Option<u32>,
    ) -> Result<ScriptRun> {
        let slot = LogSlot::take(project_path.join(SCRIPT_LOG_DIR));
        let logs = [slot.file("stdout"), slot.file("stderr")];
        for file in &logs {
            let _ = std::fs::remove_file(file);
        }
        let fixed_fps = fixed_fps.map(|fps| fps.to_string());
        let mut options = vec!["--headless"];
        if let Some(fps) = &fixed_fps {
            options.extend(["--fixed-fps", fps]);
        }
        let mut run = self
            .run_script_with(
                &options,
                project_path,
                script_path,
                user_args,
                timeout_seconds,
                Some(logs),
            )
            .await?;
        // A debug build of Godot flushes every line on Windows, whatever the setting says.
        run.stdout_buffered = !cfg!(windows) && project_buffers_stdout(project_path);
        Ok(run)
    }

    /// Runs the asset review script on the project in a small window, so the rendering server
    /// draws (a headless Godot has no renderer), with the audio muted: `godot --path <project>
    /// --resolution 64x64 --audio-driver Dummy -s <script> -- <request>`. The request JSON and the
    /// script live in a scratch directory outside the project, removed afterwards; the PNG the
    /// script saved there (`output` in the request) is returned with the run.
    pub async fn review_assets(
        &self,
        project_path: &Path,
        script: &str,
        mut request: serde_json::Value,
        timeout_seconds: u64,
    ) -> Result<(ScriptRun, Option<Vec<u8>>)> {
        let dir = create_scratch_dir("review")?;
        let image = dir.join("review.png");
        request["output"] = serde_json::json!(image.to_string_lossy());
        let outcome = async {
            let request_file = dir.join("request.json");
            std::fs::write(&request_file, request.to_string())?;
            let script_file = dir.join("review_assets.gd");
            std::fs::write(&script_file, script)?;
            let run = self
                .run_script_with(
                    &["--resolution", "64x64", "--audio-driver", "Dummy"],
                    project_path,
                    &script_file,
                    &[request_file.to_string_lossy().into_owned()],
                    timeout_seconds,
                    None,
                )
                .await?;
            Ok::<_, McpError>((run, std::fs::read(&image).ok()))
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    /// `godot <options> --path <project> -s <script> [-- args]`, as [`Self::run_script`] describes.
    async fn run_script_with(
        &self,
        options: &[&str],
        project_path: &Path,
        script_path: &Path,
        user_args: &[String],
        timeout_seconds: u64,
        logs: Option<[PathBuf; 2]>,
    ) -> Result<ScriptRun> {
        let mut cmd = Command::new(&self.godot_binary);
        cmd.args(options)
            .arg("--path")
            .arg(project_path)
            .arg("-s")
            .arg(script_path);
        if !user_args.is_empty() {
            cmd.arg("--");
            for argument in user_args {
                cmd.arg(argument);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }

        let mut child = cmd.spawn().map_err(|err| {
            McpError::Process(format!(
                "failed to spawn Godot at '{}': {err}",
                self.godot_binary.display()
            ))
        })?;
        let pid = child.id();
        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let stdout_stream: Arc<Mutex<StreamRecord>> = Arc::default();
        let stderr_stream: Arc<Mutex<StreamRecord>> = Arc::default();
        let [stdout_log, stderr_log] =
            logs.map_or([None, None], |[out, err]| [Some(out), Some(err)]);
        let stdout_task = tokio::spawn(read_stream(
            child.stdout.take(),
            Arc::clone(&stdout_buf),
            Arc::clone(&stdout_stream),
            stdout_log,
        ));
        let stderr_task = tokio::spawn(read_stream(
            child.stderr.take(),
            Arc::clone(&stderr_buf),
            Arc::clone(&stderr_stream),
            stderr_log,
        ));
        let mut progress = progress::current().map(ScriptProgress::new);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_seconds);
        let mut quiet_since: Option<tokio::time::Instant> = None;
        let mut last_bytes = 0u64;
        let mut timed_out = false;
        let mut stopped_idle = false;
        let mut status = None;
        let mut wait_error = None;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                kill_process_tree(pid).await;
                let _ = child.start_kill();
                let _ = timeout(Duration::from_secs(2), child.wait()).await;
                timed_out = true;
                break;
            }
            let slice = Duration::from_millis(50).min(deadline - now);
            match timeout(slice, child.wait()).await {
                Ok(Ok(code)) => {
                    status = Some(code);
                    break;
                }
                Ok(Err(err)) => {
                    kill_process_tree(pid).await;
                    let _ = child.start_kill();
                    wait_error = Some(err);
                    timed_out = true;
                    break;
                }
                Err(_elapsed) => {
                    let (stdout_bytes, stderr_bytes) =
                        (stream_bytes(&stdout_stream), stream_bytes(&stderr_stream));
                    if let Some(progress) = &mut progress {
                        progress.tick(
                            (stdout_bytes, stdout_buf.as_ref()),
                            (stderr_bytes, stderr_buf.as_ref()),
                            timeout_seconds,
                        );
                    }
                    let bytes = stdout_bytes + stderr_bytes;
                    if bytes != last_bytes {
                        last_bytes = bytes;
                        quiet_since = None;
                        continue;
                    }
                    let since = *quiet_since.get_or_insert_with(tokio::time::Instant::now);
                    if since.elapsed() < SCRIPT_ERROR_IDLE {
                        continue;
                    }
                    let stdout_now = text_of(peek_tail(stdout_buf.as_ref()));
                    let stderr_now = text_of(peek_tail(stderr_buf.as_ref()));
                    if script_errors_in(&stdout_now).is_empty()
                        && script_errors_in(&stderr_now).is_empty()
                    {
                        continue;
                    }
                    kill_process_tree(pid).await;
                    let _ = child.start_kill();
                    let _ = timeout(Duration::from_secs(2), child.wait()).await;
                    stopped_idle = true;
                    break;
                }
            }
        }
        let (stdout, stderr) = finish_readers(
            stdout_task,
            stderr_task,
            stdout_buf.as_ref(),
            stderr_buf.as_ref(),
            timed_out || stopped_idle,
        )
        .await;
        if let Some(err) = wait_error {
            return Err(McpError::Process(format!(
                "failed to wait for Godot: {err}"
            )));
        }
        let mut script_errors = script_errors_in(&stdout);
        script_errors.extend(script_errors_in(&stderr));
        let stdout_stream = take_stream(&stdout_stream);
        let stderr_stream = take_stream(&stderr_stream);
        Ok(ScriptRun {
            exit_code: status.and_then(|status| status.code()),
            timed_out,
            stopped_idle,
            stdout,
            stderr,
            script_errors,
            stdout_bytes: stdout_stream.bytes,
            stderr_bytes: stderr_stream.bytes,
            stdout_log: stdout_stream.log,
            stderr_log: stderr_stream.log,
            log_error: stdout_stream.log_error.or(stderr_stream.log_error),
            stdout_buffered: false,
        })
    }

    /// Runs the world map script on the project in a small window, so the rendering server draws
    /// (a headless Godot has no renderer), with the audio muted: `godot --path <project>
    /// --resolution 64x64 --audio-driver Dummy -s <script> -- <request>`. The request JSON, the
    /// script, the PNG (`output` in the request), its JPEG preview (`preview`) and the answer JSON
    /// (`answer`) live in a scratch
    /// directory outside the project, removed afterwards. The answer is a file rather than a
    /// stdout line because a summary of a few hundred scenes outgrows the captured output.
    pub async fn world_map(
        &self,
        project_path: &Path,
        script: &str,
        mut request: serde_json::Value,
        timeout_seconds: u64,
    ) -> Result<WorldMapRun> {
        let dir = create_scratch_dir("world-map")?;
        let image = dir.join("map.png");
        let answer = dir.join("answer.json");
        let preview = dir.join("preview.jpg");
        request["preview"] = serde_json::json!(preview.to_string_lossy());
        request["output"] = serde_json::json!(image.to_string_lossy());
        request["answer"] = serde_json::json!(answer.to_string_lossy());
        let outcome = async {
            let request_file = dir.join("request.json");
            std::fs::write(&request_file, request.to_string())?;
            let script_file = dir.join("world_map.gd");
            std::fs::write(&script_file, script)?;
            let run = self
                .run_script_with(
                    &["--resolution", "64x64", "--audio-driver", "Dummy"],
                    project_path,
                    &script_file,
                    &[request_file.to_string_lossy().into_owned()],
                    timeout_seconds,
                    None,
                )
                .await?;
            Ok::<_, McpError>(WorldMapRun {
                run,
                answer: std::fs::read_to_string(&answer).ok(),
                image: std::fs::read(&image).ok(),
                preview: std::fs::read(&preview).ok(),
            })
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    /// An editor that does one job and exits. Its bridge stays closed: it would answer calls meant
    /// for the person's editor, and what they change would be gone with it.
    fn batch_editor(&self) -> Command {
        let mut command = Command::new(&self.godot_binary);
        command.env("GODOT_MCP_NO_BRIDGE", "1");
        command
    }

    /// Imports every new or changed resource: `godot --headless --path <project> --import`.
    ///
    /// The process exits when the import finishes, so the caller can tell which sidecars
    /// appeared. On timeout the process is killed.
    pub async fn import_project(&self, project_path: &Path) -> Result<ImportRun> {
        let mut command = self.batch_editor();
        command
            .arg("--headless")
            .arg("--path")
            .arg(project_path)
            .arg("--import")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        match timeout(IMPORT_TIMEOUT, command.output()).await {
            Ok(Ok(output)) => Ok(ImportRun {
                exit_code: output.status.code(),
                timed_out: false,
                stdout: strip_banner(&String::from_utf8_lossy(&output.stdout)),
                stderr: strip_banner(&String::from_utf8_lossy(&output.stderr)),
            }),
            Ok(Err(err)) => Err(McpError::Process(format!(
                "failed to run `godot --headless --path {} --import` ({}): {err}",
                project_path.display(),
                self.godot_binary.display()
            ))),
            Err(_elapsed) => Err(McpError::Process(format!(
                "`godot --headless --path {} --import` did not finish within {}s",
                project_path.display(),
                IMPORT_TIMEOUT.as_secs()
            ))),
        }
    }

    /// Lists or changes the export presets of a project with Godot's own `ConfigFile`.
    ///
    /// `request` names the `export_presets.cfg` (`file`) and the `action` (`list` or `set`). It
    /// is written as JSON next to a fixed script in a throw-away project, so no project code runs
    /// and nothing the caller sent reaches the command line. Returns the script's JSON answer.
    pub async fn export_presets(&self, request: &serde_json::Value) -> Result<serde_json::Value> {
        self.config_script(
            "export-presets",
            &[("export_presets.gd", EXPORT_PRESETS_SCRIPT)],
            request,
            "GODOT_MCP_PRESETS=",
            "the export presets",
        )
        .await
    }

    /// Reads (`action` `get`) or changes (`set`) the `[params]` of a `.import` file (`file`) with
    /// Godot's own `ConfigFile`, through the addon's `editor/import_ops.gd`, the code the editor
    /// bridge uses. Same throw-away project as [`Self::export_presets`]; `copy_from` names another
    /// `.import` file and `params` the options to set. Returns the script's JSON answer.
    /// `get_many` and `set_many` do the same for every `.import` file in `files` in one run and
    /// answer `{"results": [...]}`, one answer per file with its `file`.
    pub async fn import_params(&self, request: &serde_json::Value) -> Result<serde_json::Value> {
        self.config_script(
            "import-params",
            &[
                ("import_params.gd", IMPORT_PARAMS_SCRIPT),
                ("import_ops.gd", IMPORT_OPS_SOURCE),
            ],
            request,
            "GODOT_MCP_IMPORT=",
            "the import parameters",
        )
        .await
    }

    /// Changes properties of the resource file `resource_path` of `project` and saves it, in a
    /// headless Godot that runs a fixed script outside the project: the request (`resource_path`
    /// and `properties`) reaches it as a JSON file named after `--`, never on the command line or
    /// inside the source. The answer is the line after [`SET_RESOURCE_MARKER`] in the run's
    /// stdout. Godot saves headless without uids and with null unset shader parameters, so the
    /// caller repairs the file afterwards.
    pub async fn set_resource_properties(
        &self,
        project: &Path,
        request: &serde_json::Value,
        timeout_seconds: u64,
    ) -> Result<ScriptRun> {
        let dir = create_scratch_dir("resource-properties")?;
        let outcome = async {
            let request_file = dir.join("request.json");
            std::fs::write(&request_file, request.to_string())?;
            std::fs::write(dir.join("property_values.gd"), PROPERTY_VALUES_SOURCE)?;
            let script = dir.join("set_resource_properties.gd");
            std::fs::write(&script, SET_RESOURCE_SCRIPT)?;
            let argument = request_file.to_string_lossy().into_owned();
            self.run_script_with(
                &["--headless"],
                project,
                &script,
                &[argument],
                timeout_seconds,
                None,
            )
            .await
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    /// Runs the first of `files` as the main script of a new throw-away project holding `files`
    /// and `request` as `res://request.json`, and parses the JSON it prints after `marker`.
    async fn config_script(
        &self,
        label: &str,
        files: &[(&str, &str)],
        request: &serde_json::Value,
        marker: &str,
        what: &str,
    ) -> Result<serde_json::Value> {
        let dir = create_scratch_dir(label)?;
        let outcome = self
            .run_config_script(&dir, files, request, marker, what)
            .await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    async fn run_config_script(
        &self,
        dir: &Path,
        files: &[(&str, &str)],
        request: &serde_json::Value,
        marker: &str,
        what: &str,
    ) -> Result<serde_json::Value> {
        std::fs::write(dir.join("project.godot"), "config_version=5\n")?;
        std::fs::write(dir.join("request.json"), request.to_string())?;
        for (name, text) in files {
            std::fs::write(dir.join(name), text)?;
        }
        let script = dir.join(files.first().map_or("main.gd", |(name, _)| *name));
        let mut command = Command::new(&self.godot_binary);
        command
            .arg("--headless")
            .arg("--path")
            .arg(dir)
            .arg("--script")
            .arg(&script)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(PRESETS_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                McpError::Process(format!(
                    "Godot did not read {what} within {}s",
                    PRESETS_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| {
                McpError::Process(format!(
                    "Failed to run the Godot executable at '{}' to read {what}: {e}",
                    self.godot_binary.display()
                ))
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        json_text::marked(&stdout, marker).ok_or_else(|| {
            McpError::Process(format!(
                "Godot gave no answer about {what} (exit {}): {}",
                output.status,
                strip_banner(&String::from_utf8_lossy(&output.stderr))
            ))
        })
    }

    /// Writes each `(res path, uid://)` pair into the header of that binary scene or resource of
    /// `project` with `ResourceSaver.set_uid`, which rewrites a compressed file as well. The pairs
    /// reach a fixed script outside the project as a JSON file, never on the command line. The
    /// caller reads the headers back to see which ones took. The process is killed after `limit`
    /// (see [`binary_uid_limit`]); the files it wrote by then keep their uid.
    pub async fn set_binary_uids(
        &self,
        project: &Path,
        uids: &[(String, String)],
        limit: Duration,
    ) -> Result<()> {
        let dir = create_scratch_dir("binary-uids")?;
        let outcome = self.run_set_binary_uids(project, &dir, uids, limit).await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    async fn run_set_binary_uids(
        &self,
        project: &Path,
        dir: &Path,
        uids: &[(String, String)],
        limit: Duration,
    ) -> Result<()> {
        let request: Vec<serde_json::Value> = uids
            .iter()
            .map(|(path, uid)| serde_json::json!({"path": path, "uid": uid}))
            .collect();
        let request_file = dir.join("request.json");
        std::fs::write(&request_file, serde_json::Value::from(request).to_string())?;
        let script = dir.join("set_binary_uids.gd");
        std::fs::write(&script, SET_BINARY_UIDS_SCRIPT)?;
        let mut command = Command::new(&self.godot_binary);
        command
            .arg("--headless")
            .arg("--path")
            .arg(project)
            .arg("--script")
            .arg(&script)
            .arg("--")
            .arg(&request_file)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(limit, command.output())
            .await
            .map_err(|_| {
                McpError::Process(format!(
                    "Godot did not write the uids of {} binary resources within {}s",
                    uids.len(),
                    limit.as_secs()
                ))
            })?
            .map_err(|e| {
                McpError::Process(format!(
                    "Failed to run the Godot executable at '{}' to write binary resource uids: {e}",
                    self.godot_binary.display()
                ))
            })?;
        if String::from_utf8_lossy(&output.stdout).contains("GODOT_MCP_UIDS_DONE") {
            Ok(())
        } else {
            Err(McpError::Process(format!(
                "Godot did not finish writing the binary resource uids (exit {}): {}",
                output.status,
                strip_banner(&String::from_utf8_lossy(&output.stderr))
            )))
        }
    }

    /// `godot --headless --path <project> --import`, bounded by `limit`, keeping the last output.
    pub async fn import_project_within(
        &self,
        project_path: &Path,
        limit: Duration,
    ) -> Result<HeadlessRun> {
        let mut command = self.batch_editor();
        command
            .arg("--headless")
            .arg("--path")
            .arg(project_path)
            .arg("--import");
        self.run_bounded(command, limit).await
    }

    /// `godot --headless --path <project> --export-<mode> <preset> <output>`, bounded by `limit`.
    ///
    /// The caller checks that `preset` cannot be read as an engine option and passes an absolute
    /// `output`, so neither starts with `-`.
    pub async fn export_project(
        &self,
        project_path: &Path,
        mode: ExportMode,
        preset: &str,
        output: &Path,
        limit: Duration,
    ) -> Result<HeadlessRun> {
        let mut command = self.batch_editor();
        command
            .arg("--headless")
            .arg("--path")
            .arg(project_path)
            .arg(mode.flag())
            .arg(preset)
            .arg(output);
        self.run_bounded(command, limit).await
    }

    /// `godot --main-pack <pack> [--headless] [--scene <scene>] [-- <user args>]`, stopped after
    /// `limit`, from an empty temporary folder so no `project.godot` or `override.cfg` there is
    /// read.
    ///
    /// The caller passes an absolute `pack` and a `res://` `scene`, so neither starts with `-`;
    /// the user arguments follow `--`, where Godot reads no engine option.
    pub async fn run_pack(
        &self,
        pack: &Path,
        headless: bool,
        scene: Option<&str>,
        user_args: &[String],
        limit: Duration,
    ) -> Result<HeadlessRun> {
        let dir = create_scratch_dir("pack-run")?;
        let mut command = Command::new(&self.godot_binary);
        command.current_dir(&dir).arg("--main-pack").arg(pack);
        if headless {
            command.arg("--headless");
        }
        if let Some(scene) = scene {
            command.arg("--scene").arg(scene);
        }
        if !user_args.is_empty() {
            command.arg("--").args(user_args);
        }
        let run = self.run_capped(command, limit, PACK_OUTPUT_CAP).await;
        let _ = std::fs::remove_dir_all(&dir);
        run
    }

    /// Runs `command` with piped output, keeping the last [`SCRIPT_OUTPUT_CAP`] bytes of each
    /// stream. After `limit` the process tree is killed and the run reports `timed_out`.
    async fn run_bounded(&self, command: Command, limit: Duration) -> Result<HeadlessRun> {
        self.run_capped(command, limit, SCRIPT_OUTPUT_CAP).await
    }

    /// [`Self::run_bounded`], keeping the last `cap` bytes of each stream.
    async fn run_capped(
        &self,
        mut command: Command,
        limit: Duration,
        cap: usize,
    ) -> Result<HeadlessRun> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let started = tokio::time::Instant::now();
        let mut child = command.spawn().map_err(|err| {
            McpError::Process(format!(
                "failed to spawn Godot at '{}': {err}",
                self.godot_binary.display()
            ))
        })?;
        let pid = child.id();
        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let stdout_task =
            tokio::spawn(read_tail(child.stdout.take(), cap, Arc::clone(&stdout_buf)));
        let stderr_task =
            tokio::spawn(read_tail(child.stderr.take(), cap, Arc::clone(&stderr_buf)));
        let (status, timed_out) = match timeout(limit, child.wait()).await {
            Ok(Ok(status)) => (Some(status), false),
            Ok(Err(err)) => {
                kill_process_tree(pid).await;
                return Err(McpError::Process(format!(
                    "failed to wait for Godot: {err}"
                )));
            }
            Err(_elapsed) => {
                kill_process_tree(pid).await;
                let _ = child.start_kill();
                let _ = timeout(Duration::from_secs(2), child.wait()).await;
                (None, true)
            }
        };
        let (stdout, stderr) = finish_readers(
            stdout_task,
            stderr_task,
            stdout_buf.as_ref(),
            stderr_buf.as_ref(),
            timed_out,
        )
        .await;
        Ok(HeadlessRun {
            exit_code: status.and_then(|status| status.code()),
            timed_out,
            stdout,
            stderr,
            duration: started.elapsed(),
        })
    }

    /// What a clean `godot --headless --check-only` means: parse errors only.
    pub const HEADLESS_PARSE_CLEAN: &str = "No parse errors (headless check). Analyzer warnings were not checked: no language server is running; use godot_code_diagnostics, which starts one.";

    /// Validate a GDScript file syntax using headless Godot check
    pub async fn validate_script(
        &self,
        project_path: Option<&Path>,
        script_path: &Path,
    ) -> Result<String> {
        let mut cmd = Command::new(&self.godot_binary);
        cmd.arg("--headless").arg("--check-only");

        if let Some(proj) = project_path {
            cmd.arg("--path").arg(proj);
        }

        cmd.arg("--script")
            .arg(script_path)
            .stdin(Stdio::null())
            .kill_on_drop(true);

        let output = timeout(VALIDATE_TIMEOUT, cmd.output())
            .await
            .map_err(|_| {
                McpError::Process(format!(
                    "Godot script validation did not finish within {}s",
                    VALIDATE_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| {
                McpError::Process(format!("Failed to run Godot script validation: {e}"))
            })?;

        let stdout = strip_banner(&String::from_utf8_lossy(&output.stdout));
        let stderr = strip_banner(&String::from_utf8_lossy(&output.stderr));

        if output.status.success() && stderr.is_empty() {
            return Ok(Self::HEADLESS_PARSE_CLEAN.into());
        }
        // `--check-only` exits before Godot registers the project's autoloads, so the compiler
        // (which runs after the parser and analyzer passed) fails on the first reference to one.
        let autoloads = match project_path {
            Some(proj) => tokio::fs::read_to_string(proj.join("project.godot"))
                .await
                .map(|text| autoload_singletons(&text))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        // The exit status is not required: it differs between platforms after a script failed to
        // load (0 on macOS, not on the Linux CI runners), and every stderr line is accounted for.
        if let Some(names) = only_autoload_errors(&stderr, &autoloads) {
            Ok(format!(
                "{}\n{}",
                Self::HEADLESS_PARSE_CLEAN,
                autoloads_not_checked(&names)
            ))
        } else {
            let mut report = Vec::new();
            if !stdout.is_empty() {
                report.push(format!("Stdout: {stdout}"));
            }
            if !stderr.is_empty() {
                report.push(format!("Stderr: {stderr}"));
            }
            if report.is_empty() {
                report.push(format!("Godot exited with {}", output.status));
            }
            Err(McpError::Validation(report.join("\n")))
        }
    }
}

/// The singleton autoloads (`Name="*res://..."` in `[autoload]`) a `project.godot` declares: the
/// names a script may use as global identifiers.
pub fn autoload_singletons(project_godot: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_section = false;
    for line in project_godot.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[autoload]";
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if value.trim().starts_with("\"*") && !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// The autoloads named by a headless check's errors when every error it printed comes from a
/// reference to one of `autoloads`, else `None`. The compiler stops at the first such
/// reference (and fails every script that depends on that one), while the parser and the
/// analyzer, which run first and report `Parse Error`s, know the autoloads.
fn only_autoload_errors(stderr: &str, autoloads: &[String]) -> Option<Vec<String>> {
    const UNKNOWN: &str = "SCRIPT ERROR: Compile Error: Identifier not found: ";
    const DEPENDENCY: &str = "SCRIPT ERROR: Compile Error: Failed to compile depended scripts.";
    let mut names: Vec<String> = Vec::new();
    for line in stderr.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("at: ") || line == DEPENDENCY {
            continue;
        }
        if let Some(name) = line.strip_prefix(UNKNOWN) {
            let name = name.trim();
            if !autoloads.iter().any(|autoload| autoload == name) {
                return None;
            }
            if !names.iter().any(|known| known == name) {
                names.push(name.to_string());
            }
            continue;
        }
        let load_failed = line.starts_with("ERROR: Failed to load script \"")
            && line.ends_with("with error \"Compilation failed\".");
        if !load_failed {
            return None;
        }
    }
    (!names.is_empty()).then_some(names)
}

/// What a headless check that only failed on autoload references says about them.
fn autoloads_not_checked(names: &[String]) -> String {
    format!(
        "References to the project's autoloads ({}) were not compiled: --check-only does not load autoloads, so the compiler stops at the first one; the parser and analyzer passed. godot_code_diagnostics checks them fully.",
        names.join(", ")
    )
}

/// Creates a new, empty directory for one engine call; it is removed by the caller. On Unix only
/// this user may enter it: the temporary directory is shared, and the folder holds the call's
/// request and answer (project paths, screenshots).
fn create_scratch_dir(purpose: &str) -> Result<PathBuf> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    for attempt in 0..16u32 {
        let dir = std::env::temp_dir().join(format!(
            "godot-mcp-{purpose}-{}-{nanos:x}-{attempt:x}",
            std::process::id()
        ));
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(McpError::Process(
        "no free name for a temporary directory".into(),
    ))
}

fn spawn_detached(command: &mut Command, what: &str) -> Result<Child> {
    // Ctrl+C in the MCP client's terminal reaches every process attached to its console
    // (Windows) or in its foreground process group (Unix), which would close the editor with
    // unsaved work. No console and a process group of its own keep the child out of reach.
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    make_std_handles_private();

    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| McpError::Process(format!("Failed to spawn {what} process: {e}")))
}

pub(crate) fn process_id(child: &Child, what: &str) -> Result<u32> {
    child
        .id()
        .ok_or_else(|| McpError::Process(format!("Failed to obtain {what} process ID")))
}

/// Windows lets a spawned process inherit every inheritable handle of its parent, whatever it
/// is given as its own standard streams. The server's stdin, stdout and stderr are pipes of the
/// MCP client, so a launched editor would keep them open for as long as it runs, and a client
/// that waits for the server's stderr to close would wait for the editor instead.
#[cfg(windows)]
pub(crate) fn make_std_handles_private() {
    use windows_sys::Win32::Foundation::SetHandleInformation;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: both calls only read or flag handles owned by this process. A missing or
        // invalid handle makes `SetHandleInformation` fail, which is harmless here: the
        // handle is then simply not protected, as before.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Captured output with the engine's start-up banner removed.
fn text_of(bytes: Vec<u8>) -> String {
    strip_banner(&String::from_utf8_lossy(&bytes))
}

async fn read_tail<R>(pipe: Option<R>, cap: usize, into: Arc<Mutex<Vec<u8>>>)
where
    R: AsyncRead + Unpin,
{
    let Some(mut pipe) = pipe else {
        return;
    };
    let mut chunk = [0u8; 8192];
    loop {
        let n = match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut buf = match into.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > cap {
            let drop_n = buf.len() - cap;
            buf.drain(..drop_n);
        }
    }
}

/// What a script's stream carried beyond the tail kept in memory.
#[derive(Debug, Default)]
struct StreamRecord {
    bytes: u64,
    log: Option<PathBuf>,
    log_error: Option<String>,
}

fn stream_bytes(record: &Mutex<StreamRecord>) -> u64 {
    lock_ignoring_poison(record).bytes
}

fn take_stream(record: &Mutex<StreamRecord>) -> StreamRecord {
    std::mem::take(&mut *lock_ignoring_poison(record))
}

fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Reads a script's stream as it is written, keeping the last [`SCRIPT_OUTPUT_CAP`] bytes in
/// memory. Once the stream outgrows them and `log` names a file, everything it carried goes
/// there, up to [`SCRIPT_LOG_CAP`]: an ordinary run writes no file.
async fn read_stream<R>(
    pipe: Option<R>,
    into: Arc<Mutex<Vec<u8>>>,
    record: Arc<Mutex<StreamRecord>>,
    log: Option<PathBuf>,
) where
    R: AsyncRead + Unpin,
{
    let Some(mut pipe) = pipe else {
        return;
    };
    let mut chunk = [0u8; 8192];
    let mut file: Option<tokio::fs::File> = None;
    let mut logged = 0u64;
    let mut logging_failed = log.is_none();
    loop {
        let n = match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        // The bytes the log has not seen yet: the whole stream the moment it first overflows.
        let first_part = {
            let mut buf = lock_ignoring_poison(&into);
            buf.extend_from_slice(&chunk[..n]);
            let overflow = buf.len().saturating_sub(SCRIPT_OUTPUT_CAP);
            let first_part =
                (overflow > 0 && file.is_none() && !logging_failed).then(|| buf.clone());
            buf.drain(..overflow);
            first_part
        };
        lock_ignoring_poison(&record).bytes += n as u64;
        if logging_failed {
            continue;
        }
        let written = match (first_part, &log, &mut file) {
            (Some(first_part), Some(path), _) => match open_log(path).await {
                Ok(mut opened) => {
                    let result = write_log(&mut opened, &first_part, &mut logged).await;
                    file = Some(opened);
                    lock_ignoring_poison(&record).log = Some(path.clone());
                    result
                }
                Err(err) => Err(err),
            },
            (None, _, Some(open)) => write_log(open, &chunk[..n], &mut logged).await,
            _ => Ok(()),
        };
        if let Err(err) = written {
            logging_failed = true;
            lock_ignoring_poison(&record).log_error =
                Some(format!("could not write the output log: {err}"));
        }
    }
}

async fn open_log(path: &Path) -> std::io::Result<tokio::fs::File> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    tokio::fs::File::create(path).await
}

async fn write_log(
    file: &mut tokio::fs::File,
    bytes: &[u8],
    logged: &mut u64,
) -> std::io::Result<()> {
    let room = SCRIPT_LOG_CAP.saturating_sub(*logged);
    let take = bytes.len().min(usize::try_from(room).unwrap_or(usize::MAX));
    if take == 0 {
        return Ok(());
    }
    file.write_all(&bytes[..take]).await?;
    // Flushed chunk by chunk: a kill may abort this reader at any moment after.
    file.flush().await?;
    *logged += take as u64;
    Ok(())
}

/// Whether the project keeps Godot from flushing stdout on every `print()` in a debug build, the
/// kind of binary that runs scripts: `application/run/flush_stdout_on_print.debug=false`.
/// `run/flush_stdout_on_print` alone does not, because a debug build reads the `.debug` value,
/// which defaults to true. Godot has no command-line flag that overrides it.
fn project_buffers_stdout(project_path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(project_path.join("project.godot")) else {
        return false;
    };
    let mut in_application = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_application = line == "[application]";
        } else if in_application
            && let Some(value) = line.strip_prefix("run/flush_stdout_on_print.debug=")
        {
            return value.trim() == "false";
        }
    }
    false
}

/// Tells the MCP client how a script is doing: its newest output line, or that it is still running.
struct ScriptProgress {
    sink: Arc<ProgressSink>,
    started: tokio::time::Instant,
    last_sent: tokio::time::Instant,
    last_stdout: u64,
    last_stderr: u64,
}

impl ScriptProgress {
    fn new(sink: Arc<ProgressSink>) -> Self {
        let now = tokio::time::Instant::now();
        Self {
            sink,
            started: now,
            last_sent: now,
            last_stdout: 0,
            last_stderr: 0,
        }
    }

    fn tick(
        &mut self,
        (stdout_bytes, stdout): (u64, &Mutex<Vec<u8>>),
        (stderr_bytes, stderr): (u64, &Mutex<Vec<u8>>),
        timeout_seconds: u64,
    ) {
        let since_last = self.last_sent.elapsed();
        if since_last < PROGRESS_OUTPUT_INTERVAL {
            return;
        }
        let line = if stderr_bytes != self.last_stderr {
            last_line(stderr)
        } else if stdout_bytes != self.last_stdout {
            last_line(stdout)
        } else {
            None
        };
        self.last_stdout = stdout_bytes;
        self.last_stderr = stderr_bytes;
        if line.is_none() && since_last < PROGRESS_HEARTBEAT {
            return;
        }
        let elapsed = self.started.elapsed();
        let message = line.unwrap_or_else(|| {
            format!(
                "running for {}s of at most {timeout_seconds}s",
                elapsed.as_secs()
            )
        });
        self.sink.send(elapsed.as_secs_f64(), &message);
        self.last_sent = tokio::time::Instant::now();
    }
}

/// The last whole line that is not blank, cut to [`PROGRESS_LINE_CHARS`].
fn last_line(buf: &Mutex<Vec<u8>>) -> Option<String> {
    let bytes = peek_tail(buf);
    let whole = &bytes[..bytes.iter().rposition(|byte| *byte == b'\n')?];
    let text = String::from_utf8_lossy(whole);
    let line = text.lines().rev().find(|line| !line.trim().is_empty())?;
    Some(line.trim_end().chars().take(PROGRESS_LINE_CHARS).collect())
}

/// Waits for both readers. After a kill, gives up after [`READER_DRAIN`] and aborts a
/// reader that is still blocked, keeping whatever it already stored.
async fn finish_readers(
    stdout_task: JoinHandle<()>,
    stderr_task: JoinHandle<()>,
    stdout_buf: &Mutex<Vec<u8>>,
    stderr_buf: &Mutex<Vec<u8>>,
    bound: bool,
) -> (String, String) {
    let stdout_abort = stdout_task.abort_handle();
    let stderr_abort = stderr_task.abort_handle();
    let joined = async {
        let _ = stdout_task.await;
        let _ = stderr_task.await;
    };
    let finished = if bound {
        timeout(READER_DRAIN, joined).await.is_ok()
    } else {
        joined.await;
        true
    };
    if !finished {
        stdout_abort.abort();
        stderr_abort.abort();
    }
    (
        text_of(take_tail(stdout_buf)),
        text_of(take_tail(stderr_buf)),
    )
}

fn peek_tail(buf: &Mutex<Vec<u8>>) -> Vec<u8> {
    match buf.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn take_tail(buf: &Mutex<Vec<u8>>) -> Vec<u8> {
    let mut guard = match buf.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    std::mem::take(&mut *guard)
}

/// The `ERROR:` line Godot printed when it could not load the `-s` script `script_res`
/// (`res://...`): a base class other than `SceneTree` or `MainLoop`, a parse error, or a file
/// it could not open. Godot 4.8 still exits with code 0, so the exit code does not tell.
pub fn script_load_failure(text: &str, script_res: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let message = line.trim().strip_prefix("ERROR:")?.trim();
        (message.contains("as it doesn't inherit from SceneTree or MainLoop")
            || message.starts_with("Can't load script:")
            || failed_to_load(message, script_res))
        .then(|| message.to_string())
    })
}

/// `Failed to load script "<path>"` for the run script. Godot names it by `res://` path, or by
/// the absolute path it was given when that path does not start with the project's real path
/// (`/var/...` for a project in `/private/var/...`); other scripts are always `res://` paths.
fn failed_to_load(message: &str, script_res: &str) -> bool {
    let Some(rest) = message.strip_prefix("Failed to load script \"") else {
        return false;
    };
    let Some((path, _)) = rest.split_once('"') else {
        return false;
    };
    if path == script_res {
        return true;
    }
    let relative = script_res.strip_prefix("res://").unwrap_or(script_res);
    !path.starts_with("res://") && path.replace('\\', "/").ends_with(&format!("/{relative}"))
}

/// `SCRIPT ERROR` lines and the `at: ... (file:line)` that follows them.
pub fn script_errors_in(text: &str) -> Vec<ScriptErrorLoc> {
    let lines: Vec<&str> = text.lines().collect();
    let mut errors = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some(message) = line.trim().strip_prefix("SCRIPT ERROR:") else {
            continue;
        };
        let (file, line_no) = lines
            .get(index + 1)
            .and_then(|next| error_location(next))
            .unwrap_or_default();
        errors.push(ScriptErrorLoc {
            message: message.trim().to_string(),
            file,
            line: line_no,
        });
    }
    errors
}

fn error_location(line: &str) -> Option<(String, u32)> {
    let trimmed = line.trim();
    if !trimmed.contains("at:") {
        return None;
    }
    let open = trimmed.rfind('(')?;
    let close = trimmed.rfind(')')?;
    if close <= open {
        return None;
    }
    let inside = &trimmed[open + 1..close];
    let (file, line_no) = inside.rsplit_once(':')?;
    let line_no = line_no.parse().ok()?;
    if file.is_empty() || line_no == 0 {
        return None;
    }
    Some((file.to_string(), line_no))
}

/// The process group id of a child started with `process_group(0)`, or `None` for an id that
/// is no child's group: `kill(0)` would signal the server's own process group and `kill(-1)`
/// every process of the user.
#[cfg(unix)]
fn child_group(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|group| *group > 1)
}

/// Kills a child started in its own process group, with everything it started. `None` (a child
/// already reaped) does nothing.
async fn kill_process_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    #[cfg(unix)]
    {
        // The child is its own process group (`process_group(0)`), so the whole group is
        // signalled: a grandchild left alive would keep the stdout pipe open. Windows uses
        // taskkill /T below.
        let Some(group) = child_group(pid) else {
            return;
        };
        // SAFETY: `kill` only sends a signal; a group that is already gone makes it fail with
        // ESRCH, which is harmless here.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        if pid == 0 {
            return;
        }
        // taskkill says what it killed: with the server's own streams that text would land
        // between the protocol frames.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let killed = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        let _ = timeout(KILL_WAIT, killed).await;
    }
}

/// Drops the engine's start-up banner ("Godot Engine v4.x ...") from captured output.
fn strip_banner(text: &str) -> String {
    text.lines()
        .filter(|line| !line.starts_with("Godot Engine v"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::{binary_uid_limit, script_errors_in, strip_banner};
    use std::time::Duration;

    /// A scratch folder holds the request and the answer of one engine call (scene paths,
    /// screenshots): in the shared temporary directory, no other user may read it.
    #[test]
    fn autoload_singletons_are_read_from_the_autoload_section_only() {
        let project = "config_version=5\n\n[application]\n\nconfig/name=\"x\"\nNotThis=\"*res://a.gd\"\n\n[autoload]\n\nSettings=\"*res://settings.gd\"\nInputActions=\"*uid://abc\"\nPlain=\"res://plain.gd\"\n\n[input]\n\nOther=\"*res://b.gd\"\n";
        assert_eq!(
            super::autoload_singletons(project),
            ["Settings", "InputActions"]
        );
        assert!(super::autoload_singletons("config_version=5\n").is_empty());
    }

    /// Godot 4.8's `--check-only` output for a script (and a script depending on it) that uses
    /// the autoload `Settings`.
    const AUTOLOAD_ONLY: &str = "SCRIPT ERROR: Compile Error: Identifier not found: Settings\n          at: GDScript::reload (res://user.gd:3)\nSCRIPT ERROR: Compile Error: Failed to compile depended scripts.\n          at: GDScript::reload (res://dep.gd:0)\nERROR: Failed to load script \"res://dep.gd\" with error \"Compilation failed\".\n   at: load (modules/gdscript/gdscript_resource_format.cpp:50)";

    #[test]
    fn errors_that_only_name_autoloads_are_recognised() {
        let autoloads = vec!["Settings".to_string(), "Other".to_string()];
        assert_eq!(
            super::only_autoload_errors(AUTOLOAD_ONLY, &autoloads),
            Some(vec!["Settings".to_string()])
        );
        // An identifier that is not an autoload is a real error.
        assert_eq!(
            super::only_autoload_errors(AUTOLOAD_ONLY, &["Other".to_string()]),
            None
        );
        // Any other line keeps the failure, as does a parse error next to the autoload one.
        let parse = "SCRIPT ERROR: Parse Error: Identifier \"Nope\" not declared in the current scope.\n          at: GDScript::reload (res://bad.gd:4)\nERROR: Failed to load script \"res://bad.gd\" with error \"Parse error\".";
        assert_eq!(super::only_autoload_errors(parse, &autoloads), None);
        let mixed = format!("{AUTOLOAD_ONLY}\n{parse}");
        assert_eq!(super::only_autoload_errors(&mixed, &autoloads), None);
        // Nothing about an autoload: not this case.
        let load_only =
            "ERROR: Failed to load script \"res://x.gd\" with error \"Compilation failed\".";
        assert_eq!(super::only_autoload_errors(load_only, &autoloads), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_scratch_folder_is_private_to_this_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = super::create_scratch_dir("mode-test").expect("scratch dir");
        let mode = std::fs::metadata(&dir)
            .expect("metadata")
            .permissions()
            .mode();
        std::fs::remove_dir(&dir).expect("remove scratch dir");
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
    }

    /// The run that lost 20 uids: 96 compressed meshes of 373 MB in all were given 30 s, while
    /// Godot needs about 13 s for them on an idle machine and more under load.
    #[test]
    fn binary_uid_limit_grows_with_the_files_and_their_size() {
        assert_eq!(binary_uid_limit(1, 1), Duration::from_millis(30_800));
        let frog_world = binary_uid_limit(96, 373_000_000);
        assert!(frog_world >= Duration::from_secs(150), "{frog_world:?}");
        assert!(binary_uid_limit(200, 0) > binary_uid_limit(100, 0));
        assert_eq!(
            binary_uid_limit(usize::MAX, u64::MAX),
            Duration::from_secs(1800)
        );
    }

    #[test]
    fn banner_is_removed_and_the_rest_is_kept() {
        let raw = "Godot Engine v4.8.dev7.official - https://godotengine.org\n\nSCRIPT ERROR: x\n";
        assert_eq!(strip_banner(raw), "SCRIPT ERROR: x");
        assert_eq!(strip_banner("Godot Engine v4.5\n"), "");
    }

    #[test]
    fn script_error_blocks_keep_the_file_and_line() {
        let text = "\
Godot Engine v4.8.beta2\n\
SCRIPT ERROR: Parse Error: Unexpected identifier.\n\
          at: GDScript::reload (res://scripts/boom.gd:2)\n\
SCRIPT ERROR: Assertion failed: boom\n\
   at: _initialize (res://scripts/hang.gd:4)\n";
        let errors = script_errors_in(&strip_banner(text));
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].file, "res://scripts/boom.gd");
        assert_eq!(errors[0].line, 2);
        assert!(errors[0].message.contains("Unexpected identifier"));
        assert_eq!(errors[1].file, "res://scripts/hang.gd");
        assert_eq!(errors[1].line, 4);
        assert!(errors[1].message.contains("boom"));
    }

    /// Ctrl+C in the MCP client's terminal signals its whole process group; a launched editor
    /// must not be part of it.
    #[cfg(unix)]
    #[tokio::test]
    async fn launched_processes_get_their_own_process_group() {
        use super::CliRunner;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        fn process_group_of(pid: &str) -> String {
            let output = std::process::Command::new("ps")
                .args(["-o", "pgid=", "-p", pid])
                .output()
                .expect("run ps");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let report = dir.path().join("pgid.txt");
        let script = dir.path().join("fake_godot.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nps -o pgid= -p $$ > '{0}.tmp' && mv '{0}.tmp' '{0}'\n",
                report.display()
            ),
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let child = CliRunner::new(script)
            .launch_editor(dir.path())
            .await
            .expect("spawn");
        let pid = child.id().expect("pid");

        for _ in 0..100 {
            if report.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let child_group = std::fs::read_to_string(&report).expect("child reported its group");
        assert_eq!(child_group.trim(), pid.to_string());
        assert_ne!(
            child_group.trim(),
            process_group_of(&std::process::id().to_string())
        );
    }

    /// A timed-out script's process group is killed as a whole, grandchildren included, so none
    /// keeps the output pipe open.
    #[cfg(unix)]
    #[tokio::test]
    async fn killing_a_process_tree_ends_its_grandchildren() {
        use std::io::BufRead;
        use std::os::unix::process::CommandExt;
        use std::time::{Duration, Instant};

        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .expect("spawn sh");
        let mut first = String::new();
        std::io::BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut first)
            .expect("grandchild pid");
        let grandchild: u32 = first.trim().parse().expect("pid");
        assert!(crate::util::process_runs(grandchild));

        super::kill_process_tree(Some(child.id())).await;
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::util::process_runs(grandchild) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !crate::util::process_runs(grandchild),
            "the grandchild survived"
        );
    }

    /// Ids that are not a child's own group are never signalled: 0 is the server's own group
    /// and 1 (as `-1`) every process of the user. Checked on the id mapping, since a call that
    /// did signal them would end the test run or the whole session.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_childs_own_group_is_signalled() {
        assert_eq!(super::child_group(0), None);
        assert_eq!(super::child_group(1), None);
        assert_eq!(super::child_group(u32::MAX), None);
        assert_eq!(super::child_group(4242), Some(4242));
        super::kill_process_tree(None).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_launched_editor_is_given_the_servers_bridge_port() {
        use super::CliRunner;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = tempfile::tempdir().expect("temp dir");
        let report = dir.path().join("port.txt");
        let script = dir.path().join("fake_godot.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$GODOT_DEBUG_PORT\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n",
                report.display()
            ),
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        CliRunner::new(script)
            .with_bridge_port(23456)
            .launch_editor(dir.path())
            .await
            .expect("spawn");

        for _ in 0..100 {
            if report.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let port = std::fs::read_to_string(&report).expect("child reported its port");
        assert_eq!(port.trim(), "23456");
    }
}
