//! Export presets and headless exports.
//!
//! `export_presets.cfg` is read and written by Godot itself (its `ConfigFile`, in a throw-away
//! project), the way the Export dialog stores it. The editor keeps the presets in memory and
//! writes them back whenever its Export dialog changes one, so a preset is not changed while the
//! editor has the project open. An export is `godot --headless --export-*`, after
//! `godot --headless --import` so every resource is imported first.

use super::{ToolManager, str_arg};
use crate::cli_runner::{CliRunner, ExportMode, HeadlessRun};
use crate::paths::{res_display, resolve_in_project, same_directory};
use crate::protocol::{Tool, ToolResult};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const LIST: &str = "godot_list_export_presets";
pub const SET: &str = "godot_set_export_preset";
pub const EXPORT: &str = "godot_export_project";

const MAX_NAME_CHARS: usize = 128;
const MAX_FIELD_CHARS: usize = 4096;
const MAX_OPTIONS: usize = 128;
/// A preset's `export_files` list; a large game names a few thousand resources.
const MAX_EXPORT_FILES: usize = 100_000;
/// The values of a preset's `export_filter`, as Godot stores them.
const EXPORT_FILTERS: &[&str] = &[
    "all_resources",
    "scenes",
    "resources",
    "exclude",
    "customized",
];
/// The fields a set call stores as text, as `export_presets.cfg` holds them.
const TEXT_FIELDS: &[&str] = &[
    "export_path",
    "export_filter",
    "include_filter",
    "exclude_filter",
    "custom_features",
];
/// How many missing `export_files` an answer names.
const MAX_LISTED_MISSING: usize = 20;
const DEFAULT_TIMEOUT_SECONDS: u64 = 600;
/// How much of each output stream an answer quotes.
const LOG_TAIL_BYTES: usize = 12 * 1024;
const MAX_LISTED_LINES: usize = 40;
/// The platforms the Godot editor itself provides, by the name a preset stores.
const BUILT_IN_PLATFORMS: &[&str] = &[
    "Linux",
    "Windows Desktop",
    "macOS",
    "Android",
    "iOS",
    "Web",
    "visionOS",
];
/// Files that belong to the project: an export must never be written over one.
const SOURCE_EXTENSIONS: &[&str] = &[
    "gd", "tscn", "scn", "tres", "res", "godot", "cfg", "import", "uid", "gdshader", "cs",
];

pub fn catalog() -> Vec<Tool> {
    let project_path = json!({
        "type": "string",
        "description": "Default: editor's, else server's project."
    });
    vec![
        super::tool(
            LIST,
            "Lists export presets: index, name, platform, export_path, export_filter, export_files, include/exclude_filter, custom_features and stored options (an unstored option takes the platform default). Needs the Godot binary only.",
            json!({ "project_path": project_path }),
            &[],
        ).read_only(),
        super::tool(
            SET,
            "Creates (create true, with platform) or changes an export preset in export_presets.cfg. Only given fields and options change; options keep their stored type. Godot ignores an option its platform lacks: check new_options in the answer for typos. Refused while the editor has the project open: godot_close_editor first. Platforms: Linux, Windows Desktop, macOS, Android, iOS, Web, visionOS, or one an export plugin adds. A new preset exports all_resources.",
            json!({
                "name": {"type": "string", "description": "Preset name."},
                "create": {"type": "boolean", "description": "Create if missing. Default false: an unknown name is refused."},
                "platform": {"type": "string", "description": "Required to create; else must match the stored one."},
                "export_path": {"type": "string", "description": "Project-relative output path."},
                "export_filter": {"type": "string", "enum": EXPORT_FILTERS, "description": "all_resources, scenes / resources (listed + dependencies), exclude (all but listed), customized (not settable). include/exclude_filter apply on top."},
                "export_files": {"type": "array", "items": {"type": "string"}, "description": "res:// paths for the filter; replaces the list. missing_files names absent ones."},
                "include_filter": {"type": "string", "description": "Comma-separated globs of non-resource files to add (*.json)."},
                "exclude_filter": {"type": "string", "description": "Comma-separated globs to leave out."},
                "custom_features": {"type": "string", "description": "Comma-separated feature tags."},
                "options": {
                    "type": "object",
                    "description": "Options by name, each a string, number or boolean, e.g. {\"binary_format/architecture\": \"arm32\"}. A Color option takes \"Color(r, g, b, a)\" or \"#rrggbb\" / \"#rrggbbaa\".",
                    "additionalProperties": {"type": ["string", "number", "boolean"]}
                },
                "project_path": project_path
            }),
            &["name"],
        ).destructive_idempotent(),
        super::tool(
            EXPORT,
            "Exports headless with a preset: pack (.pck/.zip data, no template), release or debug (need export templates or custom_template options). Imports first unless import is false or the editor has the project open. Returns ok, path, size_bytes, exit code, duration, ERROR/WARNING lines, log tail; a missing preset or template, failed import, no output or timeout is an error. output_path must be in the project (folder created, file replaced); a macOS .app path is the bundle folder, an iOS/visionOS project-only export reports its .xcodeproj (output_kind). Runs alone in the project: waits for godot_run_script calls there.",
            json!({
                "preset": {"type": "string", "description": "Preset name (godot_list_export_presets)."},
                "mode": {"type": "string", "enum": ["pack", "release", "debug"], "description": "pack (default): data only. release/debug: the game, with an export template."},
                "output_path": {"type": "string", "description": "In the project; .pck/.zip for pack. Default: preset export_path."},
                "import": {"type": "boolean", "description": "Import before exporting. Default true."},
                "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 3600, "description": "Per step. Default 600; the process tree is killed on timeout."},
                "godot_path": {"type": "string", "description": "Absolute path of the Godot editor executable for this export (all its steps), e.g. a custom build whose platform GODOT_PATH lacks. Only GODOT_PATH or an executable the person listed in GODOT_MCP_GODOT_PATHS. Default: GODOT_PATH."},
                "project_path": project_path
            }),
            &["preset"],
        ).destructive(),
    ]
}

pub async fn call(tools: &ToolManager, name: &str, args: Value) -> ToolResult {
    match name {
        LIST => list(tools, &args).await,
        SET => set(tools, &args).await,
        _ => export(tools, &args).await,
    }
}

async fn list(tools: &ToolManager, args: &Value) -> ToolResult {
    let project = match tools.resolve_project(args).await {
        Ok(project) => project.dir,
        Err(result) => return result,
    };
    let answer = match read_presets(&tools.cli, &project).await {
        Ok(answer) => answer,
        Err(result) => return result,
    };
    let mut report = json!({
        "project_dir": project.display().to_string(),
        "file_exists": answer.get("file_exists").cloned().unwrap_or(json!(false)),
        "presets": answer.get("presets").cloned().unwrap_or(json!([])),
    });
    if report["file_exists"] != json!(true) {
        report["note"] = json!(
            "The project has no export_presets.cfg. Create a preset with godot_set_export_preset (create true)."
        );
    }
    ToolResult::text(serde_json::to_string_pretty(&report).unwrap_or_default())
}

async fn set(tools: &ToolManager, args: &Value) -> ToolResult {
    let request = match set_request(args) {
        Ok(request) => request,
        Err(problem) => {
            return ToolResult::error(
                problem,
                &["Fix the parameter the message names; the shapes are in the tool's inputSchema"],
            );
        }
    };
    let project = match tools.resolve_project(args).await {
        Ok(project) => project.dir,
        Err(result) => return result,
    };
    if editor_has_project(tools, &project).await {
        return ToolResult::error(
            format!(
                "The editor has {} open, and it writes its own copy of the export presets back to export_presets.cfg, so the preset was not changed",
                project.display()
            ),
            &[
                "Close the editor with godot_close_editor, then call godot_set_export_preset again",
                "Or ask the person to change the preset in Project > Export",
            ],
        );
    }
    let mut missing_files: Vec<String> = Vec::new();
    if let Some(files) = request.get("export_files").and_then(Value::as_array) {
        for path in files.iter().filter_map(Value::as_str) {
            match resolve_in_project(&project, path) {
                Ok(file) if file.is_file() => {}
                Ok(_) => missing_files.push(path.to_string()),
                Err(problem) => {
                    return ToolResult::error(
                        format!("export_files entry {path:?} is not usable: {problem}"),
                        &["List files inside the project only, as res:// paths"],
                    );
                }
            }
        }
    }
    let mut request = request;
    request["action"] = json!("set");
    request["file"] = json!(presets_file(&project));
    let answer = match tools.cli.export_presets(&request).await {
        Ok(answer) => answer,
        Err(error) => return godot_failed(&error),
    };
    let preset = str_arg(args, "name").unwrap_or_default();
    match str_arg(&answer, "error") {
        None => {}
        Some("NOT_FOUND") => {
            return ToolResult::error(
                format!(
                    "The project has no export preset named {preset:?}; presets: {}",
                    names_of(&answer)
                ),
                &[
                    "Pass create: true and platform to create it",
                    "Or pass one of the listed names",
                ],
            );
        }
        Some("PLATFORM") => {
            return ToolResult::error(
                format!(
                    "Preset {preset:?} exports for {}, and its platform is not changed",
                    str_arg(&answer, "platform").unwrap_or("another platform")
                ),
                &[
                    "Drop platform to change the preset",
                    "Or create a preset with another name for the other platform",
                ],
            );
        }
        Some("TYPE") => {
            let expected = str_arg(&answer, "expected").unwrap_or("value of another type");
            let hint = if expected == "Color" {
                "Send the colour as a string: \"Color(r, g, b, a)\" with components from 0 to 1, or an HTML colour \"#rrggbb\" / \"#rrggbbaa\""
            } else {
                "Send a value of the type the option has (godot_list_export_presets shows it)"
            };
            return ToolResult::error(
                format!(
                    "Option {} holds a {expected}; a value of another type is not stored",
                    str_arg(&answer, "option").unwrap_or("?"),
                ),
                &[hint],
            );
        }
        Some(code) => return presets_unusable(code, &answer, &project),
    }
    let mut report = json!({
        "project_dir": project.display().to_string(),
        "created": answer.get("created").cloned().unwrap_or(json!(false)),
        "changed": answer.get("changed").cloned().unwrap_or(json!([])),
        "new_options": answer.get("new_options").cloned().unwrap_or(json!([])),
        "preset": answer.get("preset").cloned().unwrap_or(Value::Null),
    });
    if !missing_files.is_empty() {
        report["missing_files_count"] = json!(missing_files.len());
        missing_files.truncate(MAX_LISTED_MISSING);
        report["missing_files"] = json!(missing_files);
    }
    let preset_value = &report["preset"];
    let filter = preset_value["export_filter"].as_str().unwrap_or("");
    let listed = preset_value["export_files"]
        .as_array()
        .is_some_and(|files| !files.is_empty());
    if matches!(filter, "scenes" | "resources") && !listed {
        report["note"] = json!(format!(
            "export_filter is {filter} and export_files is empty, so the export takes no {}; set export_files",
            if filter == "scenes" {
                "scenes"
            } else {
                "resources"
            }
        ));
    }
    if let Some(platform) = str_arg(args, "platform")
        && !BUILT_IN_PLATFORMS.contains(&platform)
    {
        report["warning"] = json!(format!(
            "{platform:?} is not a platform the Godot editor provides ({}); Godot skips a preset whose platform no export plugin adds",
            BUILT_IN_PLATFORMS.join(", ")
        ));
    }
    ToolResult::text(serde_json::to_string_pretty(&report).unwrap_or_default())
}

async fn export(tools: &ToolManager, args: &Value) -> ToolResult {
    let preset_name = str_arg(args, "preset").unwrap_or_default();
    if let Err(problem) = check_name(preset_name) {
        return ToolResult::error(
            problem,
            &["Pass preset: a name godot_list_export_presets lists"],
        );
    }
    let mode = match str_arg(args, "mode").unwrap_or("pack") {
        "release" => ExportMode::Release,
        "debug" => ExportMode::Debug,
        _ => ExportMode::Pack,
    };
    let limit = Duration::from_secs(
        args.get("timeout_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_SECONDS),
    );
    // A custom engine build (a platform port) exports presets the configured Godot skips, so
    // the caller may name the executable for this one call; it runs every step of it.
    // It may name only an executable the person allowed, so a call steered by text in a project
    // cannot make the server run a program the person did not choose.
    let chosen = match str_arg(args, "godot_path")
        .map(|requested| chosen_godot(requested, tools.cli.binary(), &tools.godot_paths))
        .transpose()
    {
        Ok(chosen) => chosen,
        Err(refusal) => return refusal,
    };
    let cli = chosen
        .as_ref()
        .map_or_else(|| tools.cli.clone(), |path| CliRunner::new(path.clone()));
    let failed = |error: &crate::error::McpError| match &chosen {
        None => godot_failed(error),
        Some(path) => ToolResult::error(
            error.to_string(),
            &[&format!(
                "Verify godot_path ({}) is a working Godot editor executable (exports need the editor build)",
                path.display()
            )],
        ),
    };
    let project = match tools.resolve_project(args).await {
        Ok(project) => project.dir,
        Err(result) => return result,
    };

    let answer = match cli
        .export_presets(&json!({"action": "list", "file": presets_file(&project)}))
        .await
    {
        Ok(answer) => match str_arg(&answer, "error") {
            None => answer,
            Some(code) => return presets_unusable(code, &answer, &project),
        },
        Err(error) => return failed(&error),
    };
    if answer.get("file_exists") != Some(&json!(true)) {
        return ToolResult::error(
            format!(
                "{} has no export_presets.cfg, so there is no preset {preset_name:?} to export with",
                project.display()
            ),
            &[
                "Create the preset with godot_set_export_preset (create: true, platform)",
                "Or ask the person to add one in Project > Export",
            ],
        );
    }
    let presets = answer
        .get("presets")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let Some(preset) = presets
        .iter()
        .find(|preset| str_arg(preset, "name") == Some(preset_name))
    else {
        return ToolResult::error(
            format!(
                "The project has no export preset named {preset_name:?}; presets: {}",
                list_names(presets)
            ),
            &[
                "Pass one of the listed names (godot_list_export_presets shows them all)",
                "Or create the preset with godot_set_export_preset",
            ],
        );
    };
    let platform = str_arg(preset, "platform").unwrap_or_default().to_string();

    let requested = str_arg(args, "output_path")
        .filter(|path| !path.trim().is_empty())
        .or_else(|| str_arg(preset, "export_path").filter(|path| !path.trim().is_empty()));
    let Some(requested) = requested else {
        return ToolResult::error(
            format!("Preset {preset_name:?} has no export_path, and no output_path was given"),
            &[
                "Pass output_path, such as build/game.pck",
                "Or set the preset's export_path with godot_set_export_preset",
            ],
        );
    };
    let output = match output_file(&project, requested, mode, &platform) {
        Ok(output) => output,
        Err(problem) => {
            return ToolResult::error(
                problem,
                &[
                    "Pass output_path inside the project, such as build/game.pck (a .pck or .zip in pack mode)",
                    "Copy the file elsewhere after the export if it must live outside the project",
                ],
            );
        }
    };
    if let Some(parent) = output.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        return ToolResult::error(
            format!("Cannot create the folder {}: {err}", parent.display()),
            &["Check that the project directory is writable"],
        );
    }

    let mut report = json!({
        "project_dir": project.display().to_string(),
        "preset": preset_name,
        "platform": platform,
        "mode": mode_name(mode),
        "output_path": output.display().to_string(),
    });
    if let Some(path) = &chosen {
        report["godot_path"] = json!(path.display().to_string());
    }

    let wants_import = args.get("import").and_then(Value::as_bool).unwrap_or(true);
    let editor_imports = wants_import && editor_has_project(tools, &project).await;
    // The import rewrites .godot and the export packs every file, so both wait for the script
    // runs working in the project and keep new ones from starting until the pack is written.
    let _alone = tools.gates.exclusive(&project).await;
    if !wants_import {
        report["import"] = json!({"ran": false, "reason": "import false was passed"});
    } else if editor_imports {
        report["import"] = json!({
            "ran": false,
            "reason": "the editor has the project open and keeps its imports current"
        });
    } else {
        let run = match cli.import_project_within(&project, limit).await {
            Ok(run) => readable(run),
            Err(error) => return failed(&error),
        };
        report["import"] = import_report(&run);
        if run.timed_out || run.exit_code != Some(0) {
            let what = if run.timed_out {
                format!("did not finish within {}s", limit.as_secs())
            } else {
                format!("failed (exit code {})", exit_text(run.exit_code))
            };
            return failure(
                format!("The import before the export {what}, so nothing was exported"),
                &report,
                &[
                    "Read the import errors and log in the details; fix the asset they name and export again",
                    "Raise timeout_seconds for a large project",
                ],
            );
        }
    }

    let written_before: Vec<(PathBuf, Option<SystemTime>)> = export_outputs(&output, &platform)
        .into_iter()
        .map(|out| (out.path, out.newest))
        .collect();
    let run = match cli
        .export_project(&project, mode, preset_name, &output, limit)
        .await
    {
        Ok(run) => readable(run),
        Err(error) => return failed(&error),
    };
    // The first output the export wrote or rewrote, else the first one there.
    let mut candidates = export_outputs(&output, &platform);
    let is_fresh = |out: &ExportOutput| {
        out.newest.is_some()
            && !written_before
                .iter()
                .any(|(path, newest)| *path == out.path && *newest == out.newest)
    };
    let written = match candidates.iter().position(is_fresh) {
        Some(index) => Some(candidates.swap_remove(index)),
        None => candidates.into_iter().next(),
    };
    let fresh = written.as_ref().is_some_and(is_fresh);
    let size = written.as_ref().map(|out| out.size);
    let complete = written.as_ref().is_some_and(|out| out.complete);
    if let Some(out) = written.as_ref().filter(|out| out.kind != "file") {
        report["output_kind"] = json!(out.kind);
        if out.path != output {
            report[out.kind] = json!(out.path.display().to_string());
        }
    }
    let errors = messages(&run, "ERROR:");
    report["exit_code"] = json!(run.exit_code);
    report["timed_out"] = json!(run.timed_out);
    report["duration_seconds"] = json!((run.duration.as_secs_f64() * 10.0).round() / 10.0);
    report["size_bytes"] = json!(if fresh { size } else { None });
    report["errors"] = json!(errors);
    report["warnings"] = json!(messages(&run, "WARNING:"));
    report["log"] = json!(tail(&run.stdout));
    report["stderr"] = json!(tail(&run.stderr));

    let ok =
        !run.timed_out && run.exit_code == Some(0) && fresh && complete && size.unwrap_or(0) > 0;
    report["ok"] = json!(ok);
    if ok {
        return ToolResult::text(serde_json::to_string_pretty(&report).unwrap_or_default());
    }

    let log = format!("{}\n{}", run.stdout, run.stderr);
    let summary = if run.timed_out {
        format!(
            "The export with preset {preset_name:?} did not finish within {}s and was stopped",
            limit.as_secs()
        )
    } else if run.exit_code != Some(0) {
        format!(
            "The export with preset {preset_name:?} failed (exit code {})",
            exit_text(run.exit_code)
        )
    } else if let Some(out) = written.as_ref().filter(|out| fresh && !out.complete) {
        format!(
            "Godot reported no error, but the export with preset {preset_name:?} wrote an incomplete {} at {}: it has no {}",
            out.kind.replace('_', " "),
            res_display(&project, &out.path),
            if out.kind == "app_bundle" {
                "Contents/Info.plist"
            } else {
                "project.pbxproj"
            }
        )
    } else {
        format!(
            "Godot reported no error, but the export with preset {preset_name:?} wrote no file at {}",
            res_display(&project, &output)
        )
    };
    let hints: &[&str] = if log.contains("No export template found") {
        &[
            "Install the export templates of this exact Godot version (Editor > Manage Export Templates), or set the preset's custom_template/release or custom_template/debug option to a template binary with godot_set_export_preset",
            "Or export with mode pack, which needs no template",
        ]
    } else if log.contains("doesn't have a matching platform") {
        &[
            "The preset's platform is not available in this Godot build; check platform with godot_list_export_presets",
            "If only a custom engine build provides the platform, pass that editor executable as godot_path",
        ]
    } else if log.contains("configuration errors") {
        &[
            "Fix the configuration errors in the log with godot_set_export_preset (the option names are in the message)",
        ]
    } else if log.contains("doesn't end with a supported extension") {
        &["Use an output_path ending in .pck or .zip for mode pack"]
    } else if run.timed_out {
        &["Raise timeout_seconds for a large project, then export again"]
    } else {
        &["Read errors and the log in the details, fix what they name, and export again"]
    };
    failure(summary, &report, hints)
}

/// The JSON request a set call sends to the preset script, without `action` and `file`.
fn set_request(args: &Value) -> Result<Value, String> {
    let name = str_arg(args, "name").unwrap_or_default();
    check_name(name)?;
    let create = args.get("create").and_then(Value::as_bool).unwrap_or(false);
    let mut request = Map::new();
    request.insert("name".into(), json!(name));
    request.insert("create".into(), json!(create));
    match str_arg(args, "platform") {
        Some(platform) => {
            if platform.trim().is_empty()
                || platform.chars().count() > MAX_NAME_CHARS
                || platform.chars().any(char::is_control)
            {
                return Err(format!(
                    "platform {platform:?} is not a platform name, such as Linux or Android"
                ));
            }
            request.insert("platform".into(), json!(platform));
        }
        None if create => {
            return Err(
                "platform is required to create a preset: Linux, Windows Desktop, macOS, Android, iOS, Web or visionOS"
                    .into(),
            );
        }
        None => {}
    }
    for &field in TEXT_FIELDS {
        if let Some(text) = str_arg(args, field) {
            if text.chars().count() > MAX_FIELD_CHARS || text.chars().any(char::is_control) {
                return Err(format!(
                    "{field} must be at most {MAX_FIELD_CHARS} characters, without line breaks or control characters"
                ));
            }
            request.insert(field.into(), json!(text));
        }
    }
    if let Some(filter) = str_arg(args, "export_filter")
        && !EXPORT_FILTERS.contains(&filter)
    {
        return Err(format!(
            "export_filter {filter:?} is not one of Godot's filters: {}",
            EXPORT_FILTERS.join(", ")
        ));
    }
    if let Some(files) = args.get("export_files").filter(|value| !value.is_null()) {
        request.insert("export_files".into(), json!(export_files(files)?));
    }
    if let Some(options) = args.get("options").filter(|value| !value.is_null()) {
        let Some(options) = options.as_object() else {
            return Err("options must be an object of option names and values".into());
        };
        if options.len() > MAX_OPTIONS {
            return Err(format!("at most {MAX_OPTIONS} options per call"));
        }
        for (key, value) in options {
            if key.contains('\u{ff20}') {
                return Err(format!(
                    "option name {key:?} has a full-width \u{ff20}; Godot's names use the ASCII @, like storyboard/custom_image@2x"
                ));
            }
            if !is_option_key(key) {
                return Err(format!(
                    "option name {key:?} is not one Godot uses: letters, digits and _ / . - @ only, like binary_format/architecture"
                ));
            }
            if !(value.is_string() || value.is_number() || value.is_boolean()) {
                return Err(format!("option {key} must be a string, number or boolean"));
            }
            if value
                .as_str()
                .is_some_and(|text| text.chars().count() > MAX_FIELD_CHARS)
            {
                return Err(format!(
                    "option {key} is longer than {MAX_FIELD_CHARS} characters"
                ));
            }
        }
        request.insert("options".into(), Value::Object(options.clone()));
    }
    let changes_something = create
        || request.contains_key("options")
        || request.contains_key("export_files")
        || TEXT_FIELDS.iter().any(|field| request.contains_key(*field));
    if !changes_something {
        return Err(format!(
            "nothing to change for preset {name:?}: pass create, options, export_files or one of {}",
            TEXT_FIELDS.join(", ")
        ));
    }
    Ok(Value::Object(request))
}

/// The `export_files` of a set call as the `res://` paths Godot stores, in the given order
/// without repeats: a project-relative path gets `res://`, and `\\` becomes `/`.
fn export_files(files: &Value) -> Result<Vec<String>, String> {
    let Some(files) = files.as_array() else {
        return Err("export_files must be an array of res:// paths".into());
    };
    if files.len() > MAX_EXPORT_FILES {
        return Err(format!(
            "export_files holds {} paths; at most {MAX_EXPORT_FILES}",
            files.len()
        ));
    }
    let mut paths: Vec<String> = Vec::with_capacity(files.len());
    let mut seen = std::collections::HashSet::new();
    for file in files {
        let Some(text) = file.as_str() else {
            return Err(format!("export_files entry {file} is not a string"));
        };
        let relative = text
            .trim()
            .strip_prefix("res://")
            .unwrap_or(text.trim())
            .replace('\\', "/");
        let bad = relative.contains(':')
            || relative.chars().count() > MAX_FIELD_CHARS
            || relative.chars().any(char::is_control)
            || relative
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..");
        if bad {
            return Err(format!(
                "export_files entry {text:?} is not a file path inside the project, such as res://levels/one.tscn (no '..', no absolute path)"
            ));
        }
        let path = format!("res://{relative}");
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// A preset name travels to Godot as the argument after `--export-*`, so one that starts with
/// `-` could be read as an engine option; the Export dialog never makes such a name.
fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("The preset name is empty".into());
    }
    if name.starts_with('-') {
        return Err(format!(
            "Preset name {name:?} starts with '-', which Godot would read as a command-line option"
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(format!(
            "Preset name {name:?} must be at most {MAX_NAME_CHARS} characters, without control characters"
        ));
    }
    Ok(())
}

/// An option name as Godot spells them (`binary_format/architecture`,
/// `storyboard/custom_image@2x`): characters `ConfigFile` writes as a bare key.
pub(super) fn is_option_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with(['/', '.', '-', '@'])
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.' | '-' | '@'))
}

/// The absolute file an export writes: inside the project, not in `.godot/`, not a project
/// file, and with the extension `--export-pack` accepts in pack mode.
fn output_file(
    project: &Path,
    requested: &str,
    mode: ExportMode,
    platform: &str,
) -> Result<PathBuf, String> {
    let output = resolve_in_project(project, requested)?;
    let relative = output.strip_prefix(project).unwrap_or(&output);
    // A macOS export to a path ending in .app writes the bundle folder, and replaces it. No other
    // platform may name an existing folder, whatever its name ends in.
    if relative.as_os_str().is_empty() || (output.is_dir() && !is_macos_bundle(&output, platform)) {
        return Err(format!(
            "output_path {requested:?} is a folder; name the file to write, such as build/game.pck"
        ));
    }
    if relative
        .components()
        .next()
        .is_some_and(|first| first.as_os_str() == ".godot")
    {
        return Err(format!(
            "output_path {requested:?} is inside .godot/, Godot's own cache"
        ));
    }
    let extension = output
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if SOURCE_EXTENSIONS.contains(&extension.as_str()) {
        return Err(format!(
            "output_path {requested:?} would replace a project file (.{extension})"
        ));
    }
    if mode == ExportMode::Pack && extension != "pck" && extension != "zip" {
        return Err(format!(
            "output_path {requested:?} must end in .pck or .zip in pack mode"
        ));
    }
    // Godot gets an absolute path, which never starts with '-'.
    Ok(std::path::absolute(&output).unwrap_or(output))
}

async fn read_presets(cli: &CliRunner, project: &Path) -> Result<Value, ToolResult> {
    let request = json!({"action": "list", "file": presets_file(project)});
    let answer = cli
        .export_presets(&request)
        .await
        .map_err(|error| godot_failed(&error))?;
    match str_arg(&answer, "error") {
        None => Ok(answer),
        Some(code) => Err(presets_unusable(code, &answer, project)),
    }
}

/// The executable `godot_path` names: an absolute path (so it never reads as an engine option)
/// of an existing executable file that is `GODOT_PATH` or one of the executables the person
/// listed in `GODOT_MCP_GODOT_PATHS`. Paths are compared after links are resolved, and the
/// answer is the path as `GODOT_PATH` or the list holds it, never the requested one.
fn chosen_godot(
    requested: &str,
    configured: &Path,
    allowed: &[PathBuf],
) -> Result<PathBuf, ToolResult> {
    let bad_path = |problem: String| {
        ToolResult::error(
            problem,
            &[
                "Pass godot_path as the absolute path of a Godot editor executable, such as /path/to/godot/bin/godot.macos.editor.arm64",
                "Or leave godot_path out to export with GODOT_PATH",
            ],
        )
    };
    let path = PathBuf::from(requested);
    if !path.is_absolute() {
        return Err(bad_path(format!(
            "godot_path {requested:?} is not an absolute path to a Godot executable"
        )));
    }
    let meta = std::fs::metadata(&path).map_err(|err| {
        bad_path(format!("godot_path {requested:?} cannot be used: {err}; pass the absolute path of an existing Godot executable"))
    })?;
    if !meta.is_file() {
        return Err(bad_path(format!(
            "godot_path {requested:?} is not a file; pass the absolute path of the Godot executable itself (on macOS the binary inside the .app, Contents/MacOS/Godot)"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(bad_path(format!(
                "godot_path {requested:?} is not executable; pass the absolute path of a Godot executable (or make it executable)"
            )));
        }
    }
    let real = path.canonicalize().unwrap_or_else(|_| path.clone());
    // The listed executable runs, not the requested path: a link checked here could point
    // elsewhere by the time the engine starts.
    let permitted = std::iter::once(configured)
        .chain(allowed.iter().map(PathBuf::as_path))
        .find(|candidate| {
            candidate
                .canonicalize()
                .is_ok_and(|candidate| candidate == real)
        });
    let Some(permitted) = permitted else {
        return Err(ToolResult::error(
            format!(
                "godot_path {requested:?} is not one of the Godot executables the person allowed: only GODOT_PATH and the executables listed in GODOT_MCP_GODOT_PATHS may be run, so nothing was exported"
            ),
            &[
                "Ask the person to add this executable to GODOT_MCP_GODOT_PATHS (or --godot-paths) in their own settings file or the MCP client's env block, then reconnect the server; a project's .env cannot set it",
                "Or leave godot_path out to export with GODOT_PATH",
            ],
        ));
    };
    Ok(permitted.to_path_buf())
}

fn presets_file(project: &Path) -> String {
    project
        .join("export_presets.cfg")
        .to_string_lossy()
        .replace('\\', "/")
}

/// True when the connected editor reports `project` as the project it has open.
pub(super) async fn editor_has_project(tools: &ToolManager, project: &Path) -> bool {
    match tools
        .bridge
        .send_command("get_project_info", json!({}))
        .await
    {
        Ok(info) => info
            .get("project_dir")
            .and_then(Value::as_str)
            .is_some_and(|dir| same_directory(project, Path::new(dir))),
        Err(_) => false,
    }
}

fn presets_unusable(code: &str, answer: &Value, project: &Path) -> ToolResult {
    let detail = str_arg(answer, "message").unwrap_or(code);
    ToolResult::error(
        format!(
            "Godot could not use {}: {detail}",
            project.join("export_presets.cfg").display()
        ),
        &[
            "Check that the file is a valid export_presets.cfg (open Project > Export in the editor once) and that it is writable",
        ],
    )
}

pub(super) fn godot_failed(error: &crate::error::McpError) -> ToolResult {
    ToolResult::error(
        error.to_string(),
        &[
            "Verify GODOT_PATH points to a working Godot editor executable (exports need the editor build)",
        ],
    )
}

pub(super) fn failure(summary: String, report: &Value, hints: &[&str]) -> ToolResult {
    ToolResult::error(
        format!(
            "{summary}\n\nDetails:\n{}",
            serde_json::to_string_pretty(report).unwrap_or_default()
        ),
        hints,
    )
}

pub(super) fn import_report(run: &HeadlessRun) -> Value {
    json!({
        "ran": true,
        "exit_code": run.exit_code,
        "timed_out": run.timed_out,
        "duration_seconds": (run.duration.as_secs_f64() * 10.0).round() / 10.0,
        "errors": messages(run, "ERROR:"),
        "log": tail(&format!("{}\n{}", run.stdout, run.stderr)),
    })
}

/// The output without terminal colors and without the editor's progress lines
/// (`[  16% ] ...`, `[ DONE ] ...`), which would fill the quoted log of a large project.
pub(super) fn readable(mut run: HeadlessRun) -> HeadlessRun {
    let clean = |text: &str| {
        strip_ansi(text)
            .lines()
            .filter(|line| !is_progress(line))
            .collect::<Vec<_>>()
            .join("\n")
    };
    run.stdout = clean(&run.stdout);
    run.stderr = clean(&run.stderr);
    run
}

fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        // CSI: ESC [ parameters, ended by a letter.
        if chars.next() == Some('[') {
            for end in chars.by_ref() {
                if end.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    plain
}

fn is_progress(line: &str) -> bool {
    let Some(rest) = line.trim_start().strip_prefix('[') else {
        return false;
    };
    let Some((inside, _)) = rest.split_once(']') else {
        return false;
    };
    let inside = inside.trim();
    inside == "DONE"
        || inside
            .strip_suffix('%')
            .is_some_and(|number| number.trim().parse::<u8>().is_ok())
}

/// Each message of both streams that starts with `prefix` (such as `ERROR:`), with the lines
/// that continue it up to Godot's `at:` source line, at most [`MAX_LISTED_LINES`] of them.
/// Godot prints the reason an export failed on the lines after its `ERROR:` line.
pub(super) fn messages(run: &HeadlessRun, prefix: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for stream in [&run.stdout, &run.stderr] {
        let mut current: Option<String> = None;
        for line in stream.lines() {
            let trimmed = line.trim();
            let starts_message = ["ERROR:", "WARNING:", "SCRIPT ERROR:", "USER ERROR:"]
                .iter()
                .any(|start| trimmed.starts_with(start));
            if starts_message || trimmed.starts_with("at:") {
                found.extend(current.take());
                if trimmed.starts_with(prefix) {
                    current = Some(trimmed.to_string());
                }
            } else if let Some(message) = current.as_mut()
                && !trimmed.is_empty()
            {
                message.push('\n');
                message.push_str(trimmed);
            }
        }
        found.extend(current);
    }
    found.truncate(MAX_LISTED_LINES);
    found
}

/// The end of `text`, at most [`LOG_TAIL_BYTES`] bytes, cut at a line start.
pub(super) fn tail(text: &str) -> String {
    let text = text.trim();
    if text.len() <= LOG_TAIL_BYTES {
        return text.to_string();
    }
    let mut start = text.len() - LOG_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let rest = &text[start..];
    let rest = rest.split_once('\n').map_or(rest, |(_, after)| after);
    format!("[...]\n{rest}")
}

/// What an export left: the output file, or the folder Godot writes in its place.
struct ExportOutput {
    path: PathBuf,
    /// `file`, `app_bundle` (a macOS export to a `.app` path), `folder`, or `xcode_project`
    /// (an iOS, visionOS or watchOS export with `application/export_project_only`, or made on a
    /// host without Xcode: Godot leaves `<stem>.xcodeproj` next to the output and no package).
    kind: &'static str,
    /// The newest modification time in it, which an export moves forward.
    newest: Option<SystemTime>,
    /// The bytes of its regular files; links are not followed.
    size: u64,
    /// A bundle has `Contents/Info.plist`, an Xcode project `project.pbxproj`.
    complete: bool,
}

/// Platforms whose export builds an Xcode project first (Godot's Apple embedded exporter).
const XCODE_PLATFORMS: &[&str] = &["iOS", "visionOS", "watchOS"];
/// Entries an output folder is walked through at most, so a huge tree cannot stall the answer.
const MAX_OUTPUT_ENTRIES: usize = 500_000;

/// The outputs an export may have left, the requested path first.
fn export_outputs(output: &Path, platform: &str) -> Vec<ExportOutput> {
    let mut found = Vec::new();
    let meta = std::fs::symlink_metadata(output).ok();
    if let Some(meta) = meta.as_ref().filter(|meta| meta.is_file()) {
        found.push(ExportOutput {
            path: output.to_path_buf(),
            kind: "file",
            newest: meta.modified().ok(),
            size: meta.len(),
            complete: true,
        });
    } else if meta.is_some_and(|meta| meta.is_dir()) {
        let bundle = is_macos_bundle(output, platform);
        let (newest, size) = folder_stats(output);
        found.push(ExportOutput {
            path: output.to_path_buf(),
            kind: if bundle { "app_bundle" } else { "folder" },
            newest,
            size,
            complete: !bundle || output.join("Contents/Info.plist").is_file(),
        });
    }
    let stem = output.file_stem().and_then(|stem| stem.to_str());
    if let Some(stem) = stem
        && XCODE_PLATFORMS
            .iter()
            .any(|name| name.eq_ignore_ascii_case(platform))
    {
        let project = output.with_file_name(format!("{stem}.xcodeproj"));
        if project != output && std::fs::symlink_metadata(&project).is_ok_and(|meta| meta.is_dir())
        {
            let (newest, size) = folder_stats(&project);
            let complete = project.join("project.pbxproj").is_file();
            found.push(ExportOutput {
                path: project,
                kind: "xcode_project",
                newest,
                size,
                complete,
            });
        }
    }
    found
}

/// A path ending in `.app` that a macOS export writes as a bundle folder.
fn is_macos_bundle(path: &Path, platform: &str) -> bool {
    platform.eq_ignore_ascii_case("macOS")
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
}

/// The newest modification time and the total size of the regular files under `root`,
/// without following links.
fn folder_stats(root: &Path) -> (Option<SystemTime>, u64) {
    let mut newest = std::fs::symlink_metadata(root)
        .ok()
        .and_then(|meta| meta.modified().ok());
    let mut size = 0u64;
    let mut pending = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_OUTPUT_ENTRIES {
                return (newest, size);
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if let Ok(time) = meta.modified() {
                newest = newest.max(Some(time));
            }
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                size = size.saturating_add(meta.len());
            }
        }
    }
    (newest, size)
}

pub(super) fn exit_text(code: Option<i32>) -> String {
    code.map_or("none: killed by a signal".into(), |code| code.to_string())
}

fn mode_name(mode: ExportMode) -> &'static str {
    match mode {
        ExportMode::Pack => "pack",
        ExportMode::Release => "release",
        ExportMode::Debug => "debug",
    }
}

fn names_of(answer: &Value) -> String {
    let names: Vec<String> = answer
        .get("names")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(|name| format!("{name:?}"))
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

fn list_names(presets: &[Value]) -> String {
    names_of(&json!({
        "names": presets.iter().filter_map(|preset| preset.get("name")).collect::<Vec<_>>()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preset_name_cannot_become_an_engine_option() {
        for good in ["Linux", "webOS TV", "Web (threads)", "Προεπιλογή"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "  ", "-s", "--script", "a\nb"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn option_names_are_config_keys() {
        for good in [
            "binary_format/architecture",
            "texture_format/etc2_astc",
            "custom_template/release",
            "application/icon-path.x",
            "storyboard/custom_image@2x",
        ] {
            assert!(is_option_key(good), "{good}");
        }
        for bad in [
            "",
            "/x",
            "a=b",
            "a b",
            "a]b",
            "a\nb",
            "-a",
            "a\"b",
            "@a",
            "a;b",
            "a\u{ff20}2x",
        ] {
            assert!(!is_option_key(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_output_stays_inside_the_project_and_off_its_files() {
        let project = tempfile::tempdir().expect("project");
        std::fs::write(project.path().join("project.godot"), "").expect("project.godot");
        let pack =
            output_file(project.path(), "build/game.pck", ExportMode::Pack, "Linux").expect("pck");
        assert!(pack.is_absolute() && pack.ends_with("build/game.pck"));
        assert!(
            output_file(
                project.path(),
                "res://out/data.zip",
                ExportMode::Pack,
                "Linux"
            )
            .is_ok()
        );
        assert!(
            output_file(
                project.path(),
                "build/game.arm32",
                ExportMode::Release,
                "Linux"
            )
            .is_ok()
        );
        for (bad, mode) in [
            ("../game.pck", ExportMode::Pack),
            ("/elsewhere/game.pck", ExportMode::Pack),
            ("build/game.exe", ExportMode::Pack),
            ("project.godot", ExportMode::Release),
            ("scenes/main.tscn", ExportMode::Debug),
            (".godot/game.pck", ExportMode::Pack),
            ("res://", ExportMode::Release),
        ] {
            assert!(
                output_file(project.path(), bad, mode, "Linux").is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn only_a_macos_export_may_name_an_existing_app_folder() {
        let project = tempfile::tempdir().expect("project");
        std::fs::write(project.path().join("project.godot"), "").expect("project.godot");
        std::fs::create_dir_all(project.path().join("tools.app/data")).expect("folder");
        for platform in ["macOS", "macos"] {
            let output = output_file(project.path(), "tools.app", ExportMode::Release, platform)
                .expect("a macOS bundle");
            assert!(output.ends_with("tools.app"));
        }
        for platform in ["Linux", "Windows Desktop", "iOS", "Web", ""] {
            let refused = output_file(project.path(), "tools.app", ExportMode::Debug, platform);
            assert!(
                refused.is_err_and(|problem| problem.contains("is a folder")),
                "{platform}"
            );
        }
        // A folder that does not end in .app is never a bundle, and a new .app path is a file path.
        std::fs::create_dir_all(project.path().join("build")).expect("folder");
        assert!(output_file(project.path(), "build", ExportMode::Release, "macOS").is_err());
        assert!(output_file(project.path(), "new.app", ExportMode::Release, "Linux").is_ok());
    }

    #[test]
    fn a_set_request_needs_a_change_and_a_platform_to_create() {
        assert!(set_request(&json!({"name": "Linux"})).is_err());
        assert!(set_request(&json!({"name": "Linux", "create": true})).is_err());
        let request = set_request(&json!({
            "name": "webOS", "create": true, "platform": "Linux",
            "options": {"binary_format/architecture": "arm32", "texture_format/etc2_astc": true}
        }))
        .expect("request");
        assert_eq!(request["options"]["binary_format/architecture"], "arm32");
        assert!(
            set_request(&json!({"name": "webOS", "options": {"a=b": 1}})).is_err(),
            "a key that would break the file"
        );
        assert!(
            set_request(&json!({"name": "webOS", "export_path": "a\nb"})).is_err(),
            "a line break"
        );
    }

    #[test]
    fn export_files_become_res_paths_without_repeats() {
        let request = set_request(&json!({
            "name": "Data", "export_filter": "resources",
            "export_files": ["res://main.tscn", "levels\\one.tscn", " res://main.tscn "]
        }))
        .expect("request");
        assert_eq!(request["export_filter"], "resources");
        assert_eq!(
            request["export_files"],
            json!(["res://main.tscn", "res://levels/one.tscn"])
        );
        assert_eq!(
            set_request(&json!({"name": "Data", "export_files": []})).expect("empty")["export_files"],
            json!([]),
            "an empty list is a change: it clears the stored list"
        );
        for bad in [
            "",
            "res://",
            "res://levels/",
            "res://a//b.tscn",
            "res://./a.tscn",
            "res://a/../../b.tscn",
            "C:/game/a.tscn",
            "user://save.tres",
            "/abs/a.tscn",
            "a\nb.tscn",
        ] {
            assert!(
                set_request(&json!({"name": "Data", "export_files": [bad]})).is_err(),
                "{bad:?}"
            );
        }
        for filter in EXPORT_FILTERS {
            assert!(set_request(&json!({"name": "Data", "export_filter": filter})).is_ok());
        }
        assert!(set_request(&json!({"name": "Data", "export_filter": "Resources"})).is_err());
    }

    #[test]
    fn an_error_message_keeps_its_reason_and_drops_the_source_line() {
        let run = readable(HeadlessRun {
            exit_code: Some(1),
            timed_out: false,
            stdout: "\u{1b}[90m[  16% ] savepack | Storing File\u{1b}[0m\n\u{1b}[92m[ DONE ]\u{1b}[39m savepack\nkept".into(),
            stderr: "ERROR: Cannot export project with preset \"webOS\" due to configuration errors:\nNo export template found at the expected path:\n/templates/linux_release.arm32\n\n   at: _fs_changed (editor/editor_node.cpp:1471)\nWARNING: slow\n   at: x\nERROR: Project export for preset \"webOS\" failed.\n   at: _fs_changed (editor/editor_node.cpp:1487)".into(),
            duration: Duration::ZERO,
        });
        assert_eq!(run.stdout, "kept");
        assert_eq!(
            messages(&run, "ERROR:"),
            vec![
                "ERROR: Cannot export project with preset \"webOS\" due to configuration errors:\nNo export template found at the expected path:\n/templates/linux_release.arm32".to_string(),
                "ERROR: Project export for preset \"webOS\" failed.".to_string(),
            ]
        );
        assert_eq!(
            messages(&run, "WARNING:"),
            vec!["WARNING: slow".to_string()]
        );
    }

    #[test]
    fn the_log_tail_keeps_the_end() {
        let long = "line\n".repeat(LOG_TAIL_BYTES);
        let cut = tail(&long);
        assert!(cut.starts_with("[...]\nline") && cut.len() <= LOG_TAIL_BYTES + 8);
        assert_eq!(tail("short"), "short");
    }
}
