//! Tools that run the Godot binary without the editor: script validation, one-off scripts,
//! resource resaving and the headless import.

use super::exit_leaks::{EXIT_LEAK_HINT, collapse_exit_leaks};
use super::main_loop::main_loop_problem;
use super::project_gate::ScriptTurn;
use super::run::StaleImports;
use super::{ToolManager, bridge_error_result, code, missing_argument, str_arg, user_args_of};
use crate::bridge_protocol::for_editor;
use crate::cli_runner::{
    CliRunner, SET_RESOURCE_MARKER, ScriptErrorLoc, ScriptRun, binary_uid_limit,
    script_load_failure,
};
use crate::error::McpError;
use crate::godot::class_cache;
use crate::godot::{
    BinaryUidFix, IMPORTED_EXTENSIONS, ResourceDamage, ResourceRepair, TextResourceSnapshot,
    UidCacheUpdate, changed_imports, force_reimport, import_fingerprints, import_kind, record_uids,
    stale_reason, written_in,
};
use crate::paths::{res_display, resolve_in_project, same_directory};
use crate::protocol::ToolResult;
use crate::util::blocking;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DEFAULT_SCRIPT_TIMEOUT: u64 = 120;
const MAX_SCRIPT_TIMEOUT: u64 = 3600;
const MAX_SCRIPT_FIXED_FPS: u64 = 1000;
const STDOUT_BUFFERED: &str = "This project sets application/run/flush_stdout_on_print.debug to false, so Godot held print() lines in a buffer and the ones not yet written died with the process. Godot has no command-line flag to force a flush: use printerr(), which is never buffered, or set the setting back to true.";
const NOTHING_PRINTED: &str = "The script printed nothing before the kill. Godot writes each print() line as it is made and the server reads it at once, so what a script holds back for the end is lost when it is killed: print each result as it is made.";

fn script_timeout_seconds(args: &Value) -> std::result::Result<u64, ToolResult> {
    let Some(value) = args.get("timeout_seconds").filter(|value| !value.is_null()) else {
        return Ok(DEFAULT_SCRIPT_TIMEOUT);
    };
    let seconds = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|number| u64::try_from(number).ok()));
    let Some(seconds) = seconds else {
        return Err(ToolResult::error(
            "timeout_seconds must be a whole number of seconds",
            &["Use timeout_seconds: 120"],
        ));
    };
    if !(1..=MAX_SCRIPT_TIMEOUT).contains(&seconds) {
        return Err(ToolResult::error(
            format!("timeout_seconds must be from 1 to {MAX_SCRIPT_TIMEOUT}"),
            &["The default is 120"],
        ));
    }
    Ok(seconds)
}

/// `fixed_fps`: the value for Godot's `--fixed-fps`, when the caller asked for one.
fn script_fixed_fps(args: &Value) -> std::result::Result<Option<u32>, ToolResult> {
    let Some(value) = args.get("fixed_fps").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    value
        .as_u64()
        .filter(|fps| (1..=MAX_SCRIPT_FIXED_FPS).contains(fps))
        .and_then(|fps| u32::try_from(fps).ok())
        .map(Some)
        .ok_or_else(|| {
            ToolResult::error(
                format!("fixed_fps must be a whole number from 1 to {MAX_SCRIPT_FIXED_FPS}"),
                &["Use fixed_fps: 60, or omit it to run in real time"],
            )
        })
}

/// How many times the server starts Godot to write the binary uids a run dropped. A pass that
/// runs out of time keeps what it wrote, so the next one starts with the files still missing.
const BINARY_UID_PASSES: usize = 3;

/// Writes the uids of `plan` with `write`, which gets the fixes still missing, for up to
/// [`BINARY_UID_PASSES`] passes, stopping early once every file carries its uid (`carries`) or a
/// pass wrote none. Returns why some files still lack their uid, with what to do about it.
async fn write_binary_uids_in_passes<W, F>(
    plan: &[BinaryUidFix],
    mut write: W,
    carries: impl Fn(&BinaryUidFix) -> bool,
) -> Option<String>
where
    W: FnMut(Vec<BinaryUidFix>) -> F,
    F: std::future::Future<Output = crate::error::Result<()>>,
{
    let mut pending: Vec<BinaryUidFix> = plan.to_vec();
    let mut last_error = None;
    let mut passes = 0;
    while !pending.is_empty() && passes < BINARY_UID_PASSES {
        passes += 1;
        let before = pending.len();
        let outcome = write(pending.clone()).await;
        pending.retain(|fix| !carries(fix));
        match outcome {
            Err(error) => last_error = Some(error.to_string()),
            Ok(()) if !pending.is_empty() => {
                last_error = Some(
                    "Godot finished without writing them (ResourceSaver.set_uid failed)".into(),
                );
            }
            Ok(()) => {}
        }
        if pending.len() == before {
            break;
        }
    }
    if pending.is_empty() {
        return None;
    }
    let reason = last_error.unwrap_or_default();
    let paths = path_examples(pending.iter().map(|fix| fix.path.as_str()));
    Some(format!(
        "{} of {} rewritten binary scenes and resources still lack their uid after {passes} Godot {} ({paths}): {reason}. resource_damage lists the ones that lost a uid with the uid they had: write each back with ResourceSaver.set_uid(path, ResourceUID.text_to_id(uid)) in a godot_run_script, or restore them from version control; a file that never had a uid only needs a re-save in the editor (godot_resave_resources).",
        pending.len(),
        plan.len(),
        if passes == 1 { "pass" } else { "passes" },
    ))
}

/// What a headless save lost, as the run's answer reports it.
struct DamageReport {
    /// `resource_damage`: the uids and null shader parameters the repair could not fix.
    entries: Vec<Value>,
    /// `headless_data_loss`: data a headless Godot cannot save at all.
    data_loss: Vec<Value>,
    /// The warning that leads the answer, when either list is not empty.
    warning: Option<String>,
}

/// What a headless Godot cannot save: a `MultiMesh` keeps its instances in the rendering server.
const MULTIMESH_DATA_LOSS: &str = "A MultiMesh keeps its instance transforms, colors and custom data in the rendering server, which headless Godot replaces with a dummy, so the file holds instance_count but no buffer and every instance loads invisible (zero transform). godot_run_script is always headless: save the MultiMesh with the editor open (godot_set_resource_properties in editor mode), fill it at run time from a script, or place the instances as nodes";

/// The `resource_damage` and `headless_data_loss` entries of a run's answer and a sentence for
/// its summary.
fn damage_report(damage: &[ResourceDamage]) -> DamageReport {
    let unrepaired: Vec<&ResourceDamage> = damage
        .iter()
        .filter(|item| {
            item.lost_uid.is_some()
                || !item.ext_resources_without_uid.is_empty()
                || !item.null_shader_parameters.is_empty()
        })
        .collect();
    let lost: Vec<&ResourceDamage> = damage
        .iter()
        .filter(|item| !item.multimeshes_without_buffer.is_empty())
        .collect();
    let entries = unrepaired
        .iter()
        .map(|item| {
            json!({
                "path": item.path,
                "lost_uid": item.lost_uid,
                "ext_resources_without_uid": item.ext_resources_without_uid.iter().map(|(path, uid)| json!({
                    "path": path,
                    "uid": uid,
                })).collect::<Vec<_>>(),
                "null_shader_parameters": item.null_shader_parameters,
            })
        })
        .collect::<Vec<_>>();
    let data_loss = lost
        .iter()
        .map(|item| {
            json!({
                "path": item.path,
                "multimeshes_without_buffer": item.multimeshes_without_buffer.iter().map(|(id, count)| json!({
                    "id": id,
                    "instance_count": count,
                })).collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    let mut warnings = Vec::new();
    if !unrepaired.is_empty() {
        let paths = path_examples(unrepaired.iter().map(|item| item.path.as_str()));
        warnings.push(format!(
            "WARNING: the script rewrote {paths} without the editor, and the server could not repair them: resource_damage lists the uid:// references still missing and the shader parameters still written as null. Restore the files from version control, or put the listed uid=\"...\" back (for a .scn or .res, with ResourceSaver.set_uid in a godot_run_script) and delete the null shader_parameter lines; make sure the files are writable."
        ));
    }
    if !lost.is_empty() {
        let paths = path_examples(lost.iter().map(|item| item.path.as_str()));
        warnings.push(format!(
            "WARNING: {paths} saved a MultiMesh with instances but without their data (headless_data_loss). {MULTIMESH_DATA_LOSS}."
        ));
    }
    DamageReport {
        entries,
        data_loss,
        warning: (!warnings.is_empty()).then(|| warnings.join(" ")),
    }
}

/// What the run's answer says about the files the server repaired after the script.
struct RepairReport {
    repairs: Vec<ResourceRepair>,
    /// Every scene, resource, script and shader the script wrote, repaired or not.
    written: Vec<String>,
    /// The connected editor's answer to refreshing the written files, when it holds the project.
    editor: Option<Value>,
    /// Why the connected editor could not refresh them.
    editor_error: Option<String>,
    /// Why Godot could not write uids back into binary scenes and resources.
    binary_error: Option<String>,
    /// How many repaired uids the server added to `.godot/uid_cache.bin`.
    uid_cache_recorded: Option<usize>,
    /// Why `.godot/uid_cache.bin` may still lack the repaired uids, with the remedy.
    uid_cache_stale: Option<String>,
    /// Whether another script run worked in the project at the same time, so the repair waited
    /// for it and the lists may name its files.
    overlapped: bool,
}

impl RepairReport {
    /// The first `REPAIR_LIST_LIMIT` repairs, each with counts instead of the restored references:
    /// a script that saves a whole kit repairs hundreds of files, and the answer must stay readable.
    fn entries(&self) -> Vec<Value> {
        self.repairs
            .iter()
            .take(REPAIR_LIST_LIMIT)
            .map(|item| {
                json!({
                    "path": item.path,
                    "uid": item.uid,
                    "new_uid": item.new_uid,
                    "ext_resource_uids_restored": item.ext_resource_uids.len(),
                    "removed_null_shader_parameters": item.removed_null_shader_parameters,
                })
            })
            .collect()
    }

    /// The editor's refresh answer with each list cut to `REPAIR_LIST_LIMIT` paths and
    /// `<list>_total` beside a cut one.
    fn editor_refresh(&self) -> Option<Value> {
        let mut answer = self.editor.clone()?;
        if let Some(fields) = answer.as_object_mut() {
            let mut totals = Vec::new();
            for (key, value) in fields.iter_mut() {
                if let Some(items) = value.as_array_mut()
                    && items.len() > REPAIR_LIST_LIMIT
                {
                    totals.push((format!("{key}_total"), items.len()));
                    items.truncate(REPAIR_LIST_LIMIT);
                }
            }
            for (key, total) in totals {
                fields.insert(key, json!(total));
            }
        }
        Some(answer)
    }

    fn sentence(&self) -> Option<String> {
        let editor = match (&self.editor, &self.editor_error) {
            (Some(_), _) => Some(
                "The connected editor refreshed the files the script wrote and reloaded the shaders, scripts and resources it had loaded (editor_refresh); reload any scene it has open.",
            ),
            (None, Some(_)) => Some(
                "The connected editor could not refresh the files the script wrote (editor_refresh_error), so it may still use their old contents; call godot_resave_resources with those paths.",
            ),
            (None, None) => None,
        };
        let repaired = (!self.repairs.is_empty()).then(|| {
            let total = self.repairs.len();
            let files = if total == 1 {
                format!("1 file, {}", self.repairs[0].path)
            } else {
                format!(
                    "{total} files, among them {}",
                    path_examples(self.repairs.iter().map(|item| item.path.as_str()))
                )
            };
            let uids = self.repairs.iter().filter(|item| item.uid.is_some()).count();
            let new_uids = self.repairs.iter().filter(|item| item.new_uid).count();
            let ext_uids: usize = self
                .repairs
                .iter()
                .map(|item| item.ext_resource_uids.len())
                .sum();
            let nulls: usize = self
                .repairs
                .iter()
                .map(|item| item.removed_null_shader_parameters.len())
                .sum();
            let mut counts = Vec::new();
            if uids > 0 {
                let new = if new_uids > 0 {
                    format!(" ({new_uids} new)")
                } else {
                    String::new()
                };
                counts.push(format!("{} written back{new}", plural(uids, "uid")));
            }
            if ext_uids > 0 {
                counts.push(format!(
                    "{} restored",
                    plural(ext_uids, "ext_resource uid")
                ));
            }
            if nulls > 0 {
                counts.push(format!(
                    "{} removed",
                    plural(nulls, "null shader parameter")
                ));
            }
            let counts = counts.join(", ");
            let listed = if total > REPAIR_LIST_LIMIT {
                format!(
                    "resource_repairs lists the first {REPAIR_LIST_LIMIT} of {total} (resource_repairs_total)"
                )
            } else {
                "resource_repairs lists them".to_string()
            };
            format!(
                "Headless Godot saves without uids and writes unset shader uniforms as null, so the server repaired {files}: {counts}; {listed}."
            )
        });
        let cache = match (self.uid_cache_recorded, &self.uid_cache_stale) {
            (_, Some(stale)) => Some(stale.clone()),
            (Some(recorded), None) if recorded > 0 => Some(format!(
                "Recorded {} in .godot/uid_cache.bin (uid_cache), so the next run resolves them.",
                plural(recorded, "uid")
            )),
            _ => None,
        };
        let sentences: Vec<String> = [repaired, editor.map(str::to_string), cache]
            .into_iter()
            .flatten()
            .collect();
        (!sentences.is_empty()).then(|| sentences.join(" "))
    }

    fn uid_cache(&self) -> Option<Value> {
        self.uid_cache_recorded
            .map(|recorded| json!({"file": ".godot/uid_cache.bin", "recorded": recorded}))
    }
}

const UID_CACHE_REMEDY: &str = "Call godot_resave_resources with those paths, or open the project in the editor, so the uid cache learns them; until then a script or game that loads them prints \"ext_resource, invalid UID\" warnings and falls back to the text paths.";

/// Puts the uids the server wrote back into the project's uid cache, which only the editor
/// writes, so the next headless run or game resolves them without "invalid UID" warnings.
/// Called only when no connected editor holds the project: that editor keeps its own copy of the
/// cache, refreshes it from the files and would overwrite the file.
fn record_repaired_uids(
    project: &Path,
    repairs: &[ResourceRepair],
) -> (Option<usize>, Option<String>) {
    let entries: Vec<(String, String)> = repairs
        .iter()
        .filter_map(|item| Some((item.path.clone(), item.uid.clone()?)))
        .collect();
    if entries.is_empty() {
        return (None, None);
    }
    match record_uids(project, &entries) {
        Ok(UidCacheUpdate::Recorded(recorded)) => (Some(recorded), None),
        Ok(UidCacheUpdate::Missing) => (
            None,
            Some(format!(
                "uid_cache_stale: the project has no .godot/uid_cache.bin yet, so the repaired uids are not in it. {UID_CACHE_REMEDY}"
            )),
        ),
        Err(error) => (
            None,
            Some(format!(
                "uid_cache_stale: the server could not record the repaired uids in .godot/uid_cache.bin ({error}). {UID_CACHE_REMEDY}"
            )),
        ),
    }
}

/// How many repaired files, or stale imports, the run's answer lists one by one.
const REPAIR_LIST_LIMIT: usize = 20;
/// How many paths a summary sentence names before it counts the rest.
const EXAMPLE_PATHS: usize = 3;

/// "a, b, c and 12 more" for a summary sentence.
fn path_examples<'a>(paths: impl ExactSizeIterator<Item = &'a str>) -> String {
    let total = paths.len();
    let named = paths.take(EXAMPLE_PATHS).collect::<Vec<_>>().join(", ");
    if total > EXAMPLE_PATHS {
        format!("{named} and {} more", total - EXAMPLE_PATHS)
    } else {
        named
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Said when another script run worked in the same project at the same time.
const OVERLAP_NOTE: &str = "another godot_run_script worked in this project at the same time: this run's repair waited for it to finish writing, and resource_repairs, editor_refresh and resource_damage may name files that run wrote";

fn script_run_result(
    report: &ScriptRun,
    script_res: &str,
    timeout_seconds: u64,
    fixed_fps: Option<u32>,
    damage: &[ResourceDamage],
    repair: &RepairReport,
    imports: Option<&StaleImports>,
) -> ToolResult {
    let exit = report
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "none".into());
    // Godot repeats its shutdown leak reports hundreds of times, burying the errors that matter.
    let mut exit_leaks = BTreeMap::new();
    let stdout = collapse_exit_leaks(&report.stdout, &mut exit_leaks);
    let stderr = collapse_exit_leaks(&report.stderr, &mut exit_leaks);
    let load_error = script_load_failure(&report.stderr, script_res)
        .or_else(|| script_load_failure(&report.stdout, script_res));
    let mut script_errors = report.script_errors.clone();
    if let Some(message) = load_error.as_ref().filter(|_| script_errors.is_empty()) {
        script_errors.push(ScriptErrorLoc {
            message: message.clone(),
            file: script_res.to_string(),
            line: 0,
        });
    }
    let summary = if report.stopped_idle {
        let detail = script_errors.first().map_or_else(String::new, |error| {
            format!(" at {}:{}: {}", error.file, error.line, error.message)
        });
        format!(
            "Stopped after a SCRIPT ERROR while the main loop was idle{detail}. The process was still running, so it was stopped without waiting out the {timeout_seconds}s timeout."
        )
    } else if report.timed_out {
        let output = last_output_lines(&stdout, &stderr, 20).map_or_else(
            || NOTHING_PRINTED.to_string(),
            |lines| format!("Last output:\n{lines}"),
        );
        format!("Timed out after {timeout_seconds}s and killed the process tree.\n{output}")
    } else if let Some(message) = &load_error {
        let detail = script_errors
            .first()
            .filter(|error| error.line > 0)
            .map_or_else(
                || message.clone(),
                |error| format!("{} at {}:{}", error.message, error.file, error.line),
            );
        format!("The script did not run: Godot could not load it. {detail} (exit code {exit}).")
    } else if let Some(error) = script_errors.first() {
        format!(
            "Script error at {}:{}: {} (exit code {exit}).",
            error.file, error.line, error.message
        )
    } else {
        format!("Script finished with exit code {exit}.")
    };
    let killed = report.timed_out || report.stopped_idle;
    let summary = if killed && report.stdout_buffered {
        format!("{summary}\n{STDOUT_BUFFERED}")
    } else {
        summary
    };
    let summary = match output_log_sentence(report) {
        Some(sentence) => format!("{summary}\n{sentence}"),
        None => summary,
    };
    let DamageReport {
        entries: resource_damage,
        data_loss,
        warning,
    } = damage_report(damage);
    let summary = match repair.sentence() {
        Some(sentence) => format!("{summary} {sentence}"),
        None => summary,
    };
    let summary = match &warning {
        Some(warning) => format!("{summary} {warning}"),
        None => summary,
    };
    let import_sentence = imports.map(|stale| stale.sentence("script"));
    let import_warning = imports
        .filter(|stale| !stale.reimported())
        .and(import_sentence.clone());
    let summary = match &import_sentence {
        Some(sentence) => format!("{summary} {sentence}"),
        None => summary,
    };
    let body = json!({
        "summary": summary,
        "exit_code": report.exit_code,
        "timed_out": report.timed_out,
        "stopped_idle": report.stopped_idle,
        "fixed_fps": fixed_fps,
        "load_error": load_error,
        "stdout": stdout,
        "stderr": stderr,
        "stdout_bytes": report.stdout_bytes,
        "stderr_bytes": report.stderr_bytes,
        "stdout_log": report.stdout_log,
        "stderr_log": report.stderr_log,
        "output_log_error": report.log_error,
        "stdout_buffered": report.stdout_buffered,
        "exit_leaks": (!exit_leaks.is_empty()).then_some(&exit_leaks),
        "hint": (!exit_leaks.is_empty()).then_some(EXIT_LEAK_HINT),
        "script_errors": script_errors.iter().map(|error| json!({
            "message": error.message,
            "file": error.file,
            "line": error.line,
        })).collect::<Vec<_>>(),
        "resource_repairs": repair.entries(),
        "resource_repairs_total": repair.repairs.len(),
        "editor_refresh": repair.editor_refresh(),
        "editor_refresh_error": repair.editor_error,
        "binary_uid_error": repair.binary_error,
        "uid_cache": repair.uid_cache(),
        "uid_cache_stale": repair.uid_cache_stale,
        "resource_damage": resource_damage,
        "headless_data_loss": (!data_loss.is_empty()).then_some(&data_loss),
        "stale_imports": imports.map(|stale| json!({
            "paths": stale.paths.iter().take(REPAIR_LIST_LIMIT).collect::<Vec<_>>(),
            "total": stale.paths.len(),
            "reimported": stale.reimported(),
        })),
        "import_warning": import_warning,
        "overlapped": repair.overlapped.then_some(OVERLAP_NOTE),
    });
    let mut text = serde_json::to_string_pretty(&body).unwrap_or(summary);
    if let Some(warning) = import_warning {
        text = format!("{warning}\n{text}");
    }
    if let Some(warning) = warning {
        text = format!("{warning}\n{text}");
    }
    if report.timed_out {
        let raise = format!(
            "Make the script call quit(), or raise timeout_seconds up to {MAX_SCRIPT_TIMEOUT}"
        );
        let mut hints = vec![
            "The process tree was killed; stdout and stderr hold what it printed before that",
            raise.as_str(),
        ];
        if fixed_fps.is_none() {
            hints.push(
                "A script that waits on physics_frame or process_frame waits in real time: pass fixed_fps: 60 to run those frames as fast as the CPU allows",
            );
        }
        ToolResult::error(text, &hints)
    } else if load_error.is_some() {
        ToolResult::error(
            text,
            &[
                "The script must parse and extend SceneTree or MainLoop: start it with `extends SceneTree`, do the work in _initialize() and end with quit()",
                "Check the script with godot_validate_script, then run it again",
            ],
        )
    } else if report.exit_code != Some(0) || !script_errors.is_empty() {
        ToolResult::error(
            text,
            &["script_errors lists each SCRIPT ERROR with its file and line"],
        )
    } else {
        ToolResult::text(text)
    }
}

fn resave_paths(args: &Value) -> std::result::Result<Vec<String>, ToolResult> {
    let Some(value) = args.get("paths").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(ToolResult::error(
            "paths must be an array of res:// paths",
            &["Omit paths for a full import, or pass paths: [\"res://art/models/x.glb\"]"],
        ));
    };
    let mut paths = Vec::new();
    for item in items {
        let Some(path) = item.as_str() else {
            return Err(ToolResult::error(
                "paths must be an array of strings",
                &["Each path is a res:// path"],
            ));
        };
        if path.trim().is_empty() {
            return Err(ToolResult::error(
                "paths contains an empty string",
                &["Each path is a res:// path"],
            ));
        }
        paths.push(path.to_string());
    }
    Ok(paths)
}

/// Each imported `res://` path with its kind: the importer (`scene`, `texture`...) and the
/// resource class it imports as, read from the sidecar.
fn imported_with_kind(project: &Path, paths: &[String]) -> Vec<Value> {
    paths
        .iter()
        .map(|path| {
            let kind = resolve_in_project(project, path)
                .ok()
                .and_then(|file| import_kind(&file));
            let (importer, class) = kind.unwrap_or_default();
            json!({
                "path": path,
                "kind": (!importer.is_empty()).then_some(importer),
                "type": class,
            })
        })
        .collect()
}

/// The requested `res://` paths whose imported data still does not match their bytes, with why.
fn still_stale(project: &Path, paths: &[String]) -> Vec<Value> {
    paths
        .iter()
        .filter_map(|path| {
            let file = resolve_in_project(project, path).ok()?;
            let (reason, detail) = stale_reason(project, &file)?;
            Some(json!({"path": path, "reason": reason, "detail": detail}))
        })
        .collect()
}

const STILL_STALE_HINTS: &[&str] = &[
    "still_stale lists the requested paths whose .godot/imported data is older than the source, with the reason",
    "Call godot_resave_resources again with those paths and force: true, which makes Godot reimport them whatever its cache says",
];

const STILL_STALE_FORCED_HINTS: &[&str] = &[
    "still_stale lists the requested paths whose .godot/imported data is older than the source, with the reason",
    "The import was forced and still did not match: read the import errors in the output, and check that nothing rewrote the source during the import",
];

/// What to do about classes the project's class cache lacks.
const UNREGISTERED_RECOVERY: &str = "Register the classes with godot_resave_resources (without the editor it runs `godot --headless --path <project> --import`, which rewrites the class cache), or open the project in the editor, then validate again";

/// [`TextResourceSnapshot::damage_since`], off the async workers.
async fn damage_since(snapshot: &Arc<TextResourceSnapshot>, project: &Path) -> Vec<ResourceDamage> {
    let (snapshot, project) = (snapshot.clone(), project.to_path_buf());
    blocking(move || snapshot.damage_since(&project)).await
}

/// What `godot_validate_script` adds about classes the project's class cache lacks.
struct CacheReport {
    text: String,
    /// The script uses a class another script declares, so loading it outside the editor fails.
    used: bool,
}

/// Classes declared in the project but missing from `.godot/global_script_class_cache.cfg`
/// that the validated script declares or uses, or `None` when there are none. `scripts` is a
/// scan of the project's scripts already made, else the project is scanned here.
async fn cache_report(
    project: &Path,
    file: &Path,
    script_path: &str,
    scripts: Option<Vec<code::ScannedScript>>,
) -> Option<CacheReport> {
    let project = project.to_path_buf();
    let file = file.to_path_buf();
    let script_path = script_path.to_string();
    tokio::task::spawn_blocking(move || {
        let text = std::fs::read_to_string(&file).ok()?;
        let own = file
            .strip_prefix(&project)
            .ok()
            .map(|relative| format!("res://{}", relative.to_string_lossy().replace('\\', "/")));
        let scripts = scripts.unwrap_or_else(|| code::scan_scripts(&project));
        let declared = scripts.iter().filter_map(|script| {
            Some((script.file.as_path(), script.header_class.as_deref()?))
        });
        let mut lines = Vec::new();
        let mut used = false;
        for class in class_cache::unregistered_among(&project, declared) {
            if Some(&class.path) == own.as_ref() {
                lines.push(format!(
                    "Warning: {script_path} declares class_name {}, which the project's class cache ({}) does not list yet, so headless runs and process runs cannot find it.",
                    class.class,
                    class_cache::CACHE_FILE
                ));
            } else if class_cache::mentions(&text, &class.class) {
                used = true;
                lines.push(format!(
                    "Error: {script_path} uses {} ({}), a class the project's class cache ({}) does not list yet: headless runs and process runs fail with Could not find type \"{}\" until it is registered.",
                    class.class,
                    class.path,
                    class_cache::CACHE_FILE,
                    class.class
                ));
            }
        }
        if lines.is_empty() {
            return None;
        }
        lines.push(format!("To register them, {}.", class_cache::REGISTER_STEP));
        Some(CacheReport {
            text: lines.join("\n"),
            used,
        })
    })
    .await
    .ok()
    .flatten()
}

/// `result` with the class cache report added: before its recovery suggestions, and failing a
/// script that uses an unregistered class.
fn with_cache_report(result: ToolResult, report: Option<&CacheReport>) -> ToolResult {
    let Some(report) = report else {
        return result;
    };
    const HINTS: &str = "\n\nActionable recovery suggestions:\n";
    let mut text: String = result
        .content
        .iter()
        .filter_map(|content| match content {
            crate::protocol::ToolContent::Text { text } => Some(text.as_str()),
            crate::protocol::ToolContent::Image { .. } => None,
        })
        .collect();
    if !result.is_error && !report.used {
        return ToolResult::text(format!("{text}\n{}", report.text));
    }
    if !result.is_error {
        return ToolResult::error(format!("{text}\n{}", report.text), &[UNREGISTERED_RECOVERY]);
    }
    match text.find(HINTS) {
        Some(at) => {
            text.insert_str(at, &format!("\n{}", report.text));
            if !text.ends_with('\n') {
                text.push('\n');
            }
            if report.used {
                text.push_str(&format!("- {UNREGISTERED_RECOVERY}\n"));
            }
        }
        None => text.push_str(&format!("\n{}", report.text)),
    }
    ToolResult {
        content: vec![crate::protocol::ToolContent::Text { text }],
        is_error: true,
        structured_content: None,
    }
}

/// The last `count` lines of the output, or `None` when the process printed nothing.
fn last_output_lines(stdout: &str, stderr: &str, count: usize) -> Option<String> {
    let mut lines: Vec<&str> = stdout.lines().chain(stderr.lines()).collect();
    if lines.len() > count {
        lines = lines.split_off(lines.len() - count);
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Says where a stream that outgrew the answer is, or why it could not be kept.
fn output_log_sentence(report: &ScriptRun) -> Option<String> {
    let name = |stream: &str, log: Option<&PathBuf>, bytes: u64| {
        log.map(|path| format!("{stream} ({bytes} bytes): {}", path.display()))
    };
    let logs: Vec<String> = [
        name("stdout", report.stdout_log.as_ref(), report.stdout_bytes),
        name("stderr", report.stderr_log.as_ref(), report.stderr_bytes),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !logs.is_empty() {
        return Some(format!(
            "The answer holds the last 64 KiB of each stream. The first 256 MiB of what outgrew it are in {}.",
            logs.join(", ")
        ));
    }
    report
        .log_error
        .as_ref()
        .map(|problem| format!("The answer holds the last 64 KiB of each stream, and {problem}."))
}

/// The outcome of godot_validate_script's check.
pub(super) enum ScriptCheck {
    /// The script was checked (or refused before a check); an error result means it failed.
    Checked(ToolResult),
    /// The engine could not be run, so nothing is known about the script.
    NoEngine(ToolResult),
}

impl From<ToolResult> for ScriptCheck {
    fn from(result: ToolResult) -> Self {
        Self::Checked(result)
    }
}

impl ToolManager {
    pub(super) async fn handle_validate_script(&self, args: Value) -> ToolResult {
        match self.check_script(&args).await {
            ScriptCheck::Checked(result) | ScriptCheck::NoEngine(result) => result,
        }
    }

    /// godot_validate_script's check, telling a script that fails apart from an engine that
    /// could not be run to check it.
    pub(super) async fn check_script(&self, args: &Value) -> ScriptCheck {
        let Some(script_path) = str_arg(args, "script_path") else {
            return missing_argument("script_path").into();
        };
        if !script_path.ends_with(".gd") {
            return ToolResult::error(
                format!("Only .gd scripts can be validated: {script_path}"),
                &["Use a path such as res://scripts/player.gd"],
            )
            .into();
        }

        // Only a script of a project is checked, as every other tool reads only project files:
        // the engine is never pointed at an arbitrary file on disk.
        let (project_dir, from_editor) = match self.resolve_project(args).await {
            Ok(project) => (Some(project.dir), project.from_editor),
            Err(result) => return result.into(),
        };

        let file = match &project_dir {
            Some(dir) => match resolve_in_project(dir, script_path) {
                Ok(file) => file,
                Err(problem) => {
                    return ToolResult::error(
                        problem,
                        &["Use a res:// path or a path inside the project directory"],
                    )
                    .into();
                }
            },
            None => PathBuf::from(script_path),
        };
        // Godot gets the checked file, named by its res:// path, never the caller's string.
        let engine_path = match &project_dir {
            Some(dir) => res_display(dir, &file),
            None => file.display().to_string(),
        };
        if !file.is_file() {
            return ToolResult::error(
                format!("Script file not found: {engine_path}"),
                &["Check the path; res:// paths are resolved against the project directory"],
            )
            .into();
        }

        // Set when a language server was reached but did not answer; the headless check runs instead.
        let mut lsp_problem = None;
        if let Some(dir) = &project_dir {
            let external_ok = from_editor || self.editor_may_serve(dir).await;
            match self
                .lsp
                .diagnostics_if_reachable(dir, external_ok, &file)
                .await
            {
                Ok(Some(mut value)) => {
                    // One read of the project's scripts serves both class checks below.
                    let mut scripts = code::scan_scripts_off_executor(dir).await;
                    let mut unregistered =
                        code::unregistered_classes_in(dir, &scripts, &file, &value);
                    // A script written outside the editor is unknown to its class list until
                    // the editor rescans; registering the declaring scripts and asking again
                    // tells a stale class list apart from a real error.
                    if !unregistered.is_empty()
                        && external_ok
                        && self.register_scripts(&unregistered).await
                    {
                        // The editor may have saved the scripts again: read them anew.
                        scripts = code::scan_scripts_off_executor(dir).await;
                        if let Ok(Some(again)) = self
                            .lsp
                            .diagnostics_if_reachable(dir, external_ok, &file)
                            .await
                        {
                            value = again;
                            unregistered =
                                code::unregistered_classes_in(dir, &scripts, &file, &value);
                        }
                    }
                    // The class cache is what headless runs and process runs know; the language
                    // server scans the project itself, so it can know classes they do not.
                    let classes = cache_report(dir, &file, script_path, Some(scripts)).await;
                    let finish = |result: ToolResult| with_cache_report(result, classes.as_ref());
                    let mut report = code::report_diagnostics(script_path, &value);
                    if code::addon_warnings_hidden(dir, &file) {
                        report.text = format!("{}\n{}", report.text, code::ADDON_WARNINGS_HIDDEN);
                    }
                    if report.failed && !unregistered.is_empty() {
                        let scripts: Vec<&str> = unregistered
                            .iter()
                            .map(|class| class.script.as_str())
                            .collect();
                        let refresh = format!(
                            "Register the declaring script with godot_resave_resources (paths: {}), or focus the editor so it rescans, then validate again",
                            scripts.join(", ")
                        );
                        return ScriptCheck::Checked(finish(ToolResult::error(
                            format!(
                                "{}\n{}",
                                report.text,
                                code::unregistered_classes_note(&unregistered)
                            ),
                            &[
                                refresh.as_str(),
                                "godot_run_script compiles scripts with the project's own class list, without the language server",
                                "Fix the other error lines. A warning is listed and does not by itself fail this check",
                            ],
                        )));
                    }
                    return ScriptCheck::Checked(finish(if report.failed {
                        ToolResult::error(
                            report.text,
                            &[
                                "Fix the error lines. A warning is listed and does not by itself fail this check",
                                "godot_code_diagnostics returns the same diagnostics",
                            ],
                        )
                    } else {
                        ToolResult::text(report.text)
                    }));
                }
                Ok(None) => {}
                Err(error) => lsp_problem = Some(error),
            }
        }

        let classes = match &project_dir {
            Some(dir) => cache_report(dir, &file, script_path, None).await,
            None => None,
        };
        let finish = |result: ToolResult| with_cache_report(result, classes.as_ref());
        match self
            .cli
            .validate_script(project_dir.as_deref(), Path::new(&engine_path))
            .await
        {
            Ok(msg) => ScriptCheck::Checked(finish(match lsp_problem {
                // Keeps what the check added after its clean line (autoloads it could not compile).
                Some(error) => ToolResult::text(format!(
                    "No parse errors (headless check). Analyzer warnings were not checked: the language server was reached but did not answer ({error}); retry, or use godot_code_diagnostics.{}",
                    msg.strip_prefix(CliRunner::HEADLESS_PARSE_CLEAN)
                        .unwrap_or_default()
                )),
                None => ToolResult::text(msg),
            })),
            // The engine could not be run at all: that is a path problem, not a script problem.
            Err(e @ McpError::Process(_)) => ScriptCheck::NoEngine(ToolResult::error(
                format!("Script validation failed: {e}"),
                &[
                    "Verify GODOT_PATH points to a working Godot executable",
                    "Run the executable with --version to see whether it starts",
                ],
            )),
            Err(e) => ScriptCheck::Checked(finish(ToolResult::error(
                format!("Script validation failed: {e}"),
                &[
                    "Check GDScript syntax line numbers",
                    "Ensure base class and node types exist in the engine",
                ],
            ))),
        }
    }

    /// Asks the connected editor to register the scripts that declare `classes`, waiting for its
    /// file system. False when no editor answered, so nothing changed.
    async fn register_scripts(&self, classes: &[code::UnregisteredClass]) -> bool {
        let paths: Vec<&str> = classes.iter().map(|class| class.script.as_str()).collect();
        self.bridge
            .clone()
            .with_timeout(Self::RESAVE_BRIDGE_WAIT)
            .send_command("resave_resources", json!({"paths": paths, "wait": true}))
            .await
            .is_ok()
    }

    /// The editor answers a scan-and-wait within 60s, which is the addon's limit.
    /// This waits a little longer so the addon's own timeout is the one the caller sees.
    const RESAVE_BRIDGE_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

    pub(super) async fn handle_resave_resources(&self, args: Value) -> ToolResult {
        if let Some(wait) = args.get("wait")
            && !wait.is_null()
            && !wait.is_boolean()
        {
            return ToolResult::error(
                "wait must be a boolean",
                &["Use wait: true to block until the scan and import finish"],
            );
        }
        if let Some(force) = args.get("force")
            && !force.is_null()
            && !force.is_boolean()
        {
            return ToolResult::error(
                "force must be a boolean",
                &["Use force: true with paths to reimport them whatever Godot's cache says"],
            );
        }
        let named = str_arg(&args, "project_path");
        if let Some(named) = named
            && !self.editor_may_serve(Path::new(named)).await
        {
            return self.import_headless(&args).await;
        }
        let bridge = self.bridge.clone().with_timeout(Self::RESAVE_BRIDGE_WAIT);
        match bridge
            .send_command("resave_resources", for_editor(&args, &["force"]))
            .await
        {
            Ok(result) => {
                let text = serde_json::to_string_pretty(&result).unwrap_or_default();
                if result.get("timed_out").and_then(Value::as_bool) == Some(true) {
                    return ToolResult::error(
                        text,
                        &[
                            "The editor was still scanning or importing when the wait timed out",
                            "Retry godot_resave_resources with wait: true",
                        ],
                    );
                }
                self.editor_resave_result(&args, result).await
            }
            Err(McpError::BridgeUnavailable(_)) => self.import_headless(&args).await,
            Err(error) => bridge_error_result(&error),
        }
    }

    /// The editor's answer with the kind of each reimported file under imported, and the
    /// requested files whose imported data still does not match under still_stale, when the
    /// editor's project is on this machine. The editor's reimport_files always imports, so force
    /// changes nothing there.
    async fn editor_resave_result(&self, args: &Value, mut result: Value) -> ToolResult {
        let project = self
            .resolve_project(args)
            .await
            .ok()
            .map(|project| project.dir)
            .filter(|dir| dir.is_dir());
        let mut stale = Vec::new();
        if let (Some(project), Some(answer)) = (project, result.as_object_mut()) {
            let reimported: Vec<String> = answer
                .get("reimported")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if answer.contains_key("reimported") {
                answer.insert(
                    "imported".into(),
                    Value::Array(imported_with_kind(&project, &reimported)),
                );
                stale = still_stale(&project, &reimported);
                answer.insert("still_stale".into(), Value::Array(stale.clone()));
            }
        }
        let text = serde_json::to_string_pretty(&result).unwrap_or_default();
        if stale.is_empty() {
            ToolResult::text(text)
        } else {
            ToolResult::error(text, STILL_STALE_FORCED_HINTS)
        }
    }

    /// `godot --headless --path <project> --import`, used when the editor bridge is closed.
    async fn import_headless(&self, args: &Value) -> ToolResult {
        let project = match self.host_project(args) {
            Ok(project) => project,
            Err(_) => {
                return ToolResult::error(
                    "The editor bridge is not reachable, and no project was found for `godot --headless --path <project> --import`.",
                    &[
                        "Pass project_path: the directory that contains project.godot",
                        "Or start the MCP server from the project directory",
                        "Or open the project in the editor and enable the Godot MCP Bridge plugin",
                    ],
                );
            }
        };
        let requested = match resave_paths(args) {
            Ok(paths) => paths,
            Err(result) => return result,
        };
        let mut skipped_missing = Vec::new();
        let mut skipped_invalid = Vec::new();
        let mut wanted: Vec<String> = Vec::new();
        for path in &requested {
            match resolve_in_project(&project, path) {
                Ok(file) if file.is_file() => wanted.push(res_display(&project, &file)),
                Ok(_) => skipped_missing.push(path.clone()),
                Err(_) => skipped_invalid.push(path.clone()),
            }
        }
        if !requested.is_empty() && wanted.is_empty() {
            return ToolResult::error(
                format!(
                    "None of the given paths exist inside the project: {}",
                    skipped_missing
                        .iter()
                        .chain(skipped_invalid.iter())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &["Pass res:// paths of files that exist in the project"],
            );
        }
        let force = args.get("force").and_then(Value::as_bool) == Some(true);
        // The import rewrites .godot and the imported files: it waits for the script runs working
        // in the project and keeps new ones from starting until it is done.
        let alone = self.gates.exclusive(&project).await;
        let mut forced = Vec::new();
        if force {
            for path in &wanted {
                let Ok(file) = resolve_in_project(&project, path) else {
                    continue;
                };
                match force_reimport(&project, &file) {
                    Ok(true) => forced.push(path.clone()),
                    Ok(false) => {}
                    Err(error) => {
                        return ToolResult::error(
                            format!("Could not prepare {path} for a forced reimport: {error}"),
                            &[
                                "Check that the .import file and .godot/imported are writable",
                                "Or open the project in the editor and reimport the file from the Import dock",
                            ],
                        );
                    }
                }
            }
        }
        let before = import_fingerprints(&project);
        let command = format!("godot --headless --path {} --import", project.display());
        let report = match self.cli.import_project(&project).await {
            Ok(report) => report,
            Err(error) => {
                return ToolResult::error(
                    format!("Failed to import resources with `{command}`: {error}"),
                    &[
                        "Verify GODOT_PATH points to a working Godot executable",
                        "The same command is `godot --headless --path <project> --import`",
                    ],
                );
            }
        };
        let imported = changed_imports(&before, &import_fingerprints(&project));
        drop(alone);
        let mut not_scanned = Vec::new();
        for path in &wanted {
            if imported.iter().any(|item| item == path) {
                continue;
            }
            let extension = Path::new(path)
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let sidecar = resolve_in_project(&project, &format!("{path}.import")).ok();
            let has_sidecar = sidecar.as_ref().is_some_and(|file| file.is_file());
            if IMPORTED_EXTENSIONS.contains(&extension.as_str()) && !has_sidecar {
                not_scanned.push(path.clone());
            }
        }
        let stale = still_stale(&project, &wanted);
        let body = json!({
            "mode": "headless_import",
            "command": command,
            "imported": imported_with_kind(&project, &imported),
            "imported_count": imported.len(),
            "still_stale": stale,
            "forced": forced,
            "not_scanned": not_scanned,
            "skipped_missing": skipped_missing,
            "skipped_invalid": skipped_invalid,
            "exit_code": report.exit_code,
            "timed_out": report.timed_out,
        });
        let text = serde_json::to_string_pretty(&body).unwrap_or_default();
        if report.timed_out || report.exit_code != Some(0) {
            let tail = last_output_lines(&report.stdout, &report.stderr, 20)
                .unwrap_or_else(|| "(no output)".to_string());
            return ToolResult::error(
                format!("{text}\n`{command}` did not finish cleanly.\n{tail}"),
                &[
                    "The command is `godot --headless --path <project> --import`",
                    "A path in not_scanned has no .import file, so load() will not find a loader",
                ],
            );
        }
        if !stale.is_empty() {
            let hints = if force {
                STILL_STALE_FORCED_HINTS
            } else {
                STILL_STALE_HINTS
            };
            return ToolResult::error(text, hints);
        }
        ToolResult::text(text)
    }

    /// Repairs the text scenes and resources the script rewrote, then has the editor refresh
    /// every scene, resource, script and shader the script wrote when it holds the same project,
    /// so its file system, uid cache and loaded resources follow the files: a material that uses
    /// a rewritten shader sees its new uniforms and defaults before the next scene save.
    ///
    /// The files are repaired and the uid cache written while no other Godot process works in
    /// the project (another script run may still be writing its files); the editor is asked with
    /// no guard held.
    async fn repair_resources(&self, project: &Path, turn: &ScriptTurn) -> RepairReport {
        let snapshot = turn.snapshot();
        let mut report = {
            let _alone = turn.exclusive().await;
            self.repair_files(project, snapshot).await
        };
        if report.written.is_empty() {
            return report;
        }
        let holds_project = match self
            .bridge
            .send_command("get_project_info", json!({}))
            .await
        {
            Ok(info) => info
                .get("project_dir")
                .and_then(Value::as_str)
                .is_some_and(|dir| same_directory(project, Path::new(dir))),
            Err(_) => false,
        };
        if !holds_project {
            let _alone = turn.exclusive().await;
            (report.uid_cache_recorded, report.uid_cache_stale) =
                record_repaired_uids(project, &report.repairs);
            return report;
        }
        let bridge = self.bridge.clone().with_timeout(Self::RESAVE_BRIDGE_WAIT);
        match bridge
            .send_command("resave_resources", json!({"paths": report.written}))
            .await
        {
            Ok(answer) => report.editor = Some(answer),
            Err(error) => {
                report.editor_error = Some(error.to_string());
                if report.repairs.iter().any(|item| item.uid.is_some()) {
                    report.uid_cache_stale = Some(format!(
                        "uid_cache_stale: the editor holding the project did not refresh the repaired files, so its uid cache may lack their uids. {UID_CACHE_REMEDY}"
                    ));
                }
            }
        }
        report
    }

    /// The file part of [`Self::repair_resources`]: binary uids first, so a rewritten text scene
    /// that refers to one finds its uid again, then the text scenes and resources.
    ///
    /// The project is walked once for what the run changed, off the async workers; only when
    /// Godot rewrote binary files in between is it walked again, so the text repair and the list
    /// of written files see what that Godot process left.
    async fn repair_files(
        &self,
        project: &Path,
        snapshot: &Arc<TextResourceSnapshot>,
    ) -> RepairReport {
        let (changes, plan) = {
            let (snapshot, project) = (snapshot.clone(), project.to_path_buf());
            blocking(move || {
                let changes = snapshot.changes_since(&project);
                let plan = snapshot.binary_uid_plan_of(&changes);
                (changes, plan)
            })
            .await
        };
        let mut binary_error = None;
        let changes = if plan.is_empty() {
            Some(changes)
        } else {
            let carries = |fix: &BinaryUidFix| {
                !snapshot
                    .binary_repairs(project, std::slice::from_ref(fix))
                    .is_empty()
            };
            let write = |pending: Vec<BinaryUidFix>| async move {
                let bytes = pending
                    .iter()
                    .filter_map(|fix| {
                        std::fs::metadata(resolve_in_project(project, &fix.path).ok()?).ok()
                    })
                    .map(|meta| meta.len())
                    .sum();
                let limit = binary_uid_limit(pending.len(), bytes);
                let uids: Vec<(String, String)> = pending
                    .iter()
                    .map(|fix| (fix.path.clone(), fix.uid.clone()))
                    .collect();
                self.cli.set_binary_uids(project, &uids, limit).await
            };
            binary_error = write_binary_uids_in_passes(&plan, write, carries).await;
            None
        };
        let (repairs, written) = {
            let (snapshot, project) = (snapshot.clone(), project.to_path_buf());
            blocking(move || {
                let changes = changes.unwrap_or_else(|| snapshot.changes_since(&project));
                let mut repairs = if plan.is_empty() {
                    Vec::new()
                } else {
                    snapshot.binary_repairs(&project, &plan)
                };
                let texts = changes.read_texts();
                repairs.extend(snapshot.repair_texts(&project, &texts));
                repairs.sort_by(|a, b| a.path.cmp(&b.path));
                (repairs, written_in(&changes, &texts))
            })
            .await
        };
        RepairReport {
            repairs,
            written,
            editor: None,
            editor_error: None,
            binary_error,
            uid_cache_recorded: None,
            uid_cache_stale: None,
            overlapped: false,
        }
    }

    /// Changes and saves a resource file without the editor (`godot_set_resource_properties`),
    /// in one headless Godot run ordered with the project's script runs, then repairs the file
    /// the way a `godot_run_script` save is repaired: its uid, its ext_resource uids, no null
    /// shader parameters, and the uid cache or the connected editor told about it.
    pub(super) async fn set_resource_without_editor(
        &self,
        project: &Path,
        res_path: &str,
        properties: &Value,
    ) -> ToolResult {
        let request = json!({"resource_path": res_path, "properties": properties});
        let (turn, running) = self.gates.begin_script(project).await;
        let run = self
            .cli
            .set_resource_properties(project, &request, DEFAULT_SCRIPT_TIMEOUT)
            .await;
        drop(running);
        let run = match run {
            Ok(run) => run,
            Err(error) => {
                return ToolResult::error(
                    format!("Failed to run Godot to change {res_path}: {error}"),
                    &["Verify GODOT_PATH points to a working Godot executable"],
                );
            }
        };
        let mut repair = self.repair_resources(project, &turn).await;
        repair.overlapped = turn.overlapped();
        let damage = {
            let _alone = turn.exclusive().await;
            damage_since(turn.snapshot(), project).await
        };
        let answer: Option<Value> =
            crate::godot::json_text::marked(&run.stdout, SET_RESOURCE_MARKER);
        let Some(mut answer) = answer else {
            let tail = last_output_lines(&run.stdout, &run.stderr, 20)
                .unwrap_or_else(|| "(no output)".to_string());
            return ToolResult::error(
                format!(
                    "Godot gave no answer about {res_path} (exit {:?}{}), so it may not have been changed.\n{tail}",
                    run.exit_code,
                    if run.timed_out { ", timed out" } else { "" }
                ),
                &[
                    "Check that the file and the resources it uses load without errors",
                    "Or open the project in the editor with the Godot MCP Bridge plugin and call the tool again",
                ],
            );
        };
        if let Some(problem) = answer.get("error").and_then(Value::as_str) {
            return ToolResult::error(
                problem.to_string(),
                &[
                    "Read the resource with godot_run_script or open it in the editor to see its property names and types",
                    "A shader parameter is named shader_parameter/<uniform>, as the inspector lists it",
                ],
            );
        }
        let DamageReport {
            entries: damage_entries,
            data_loss,
            warning,
        } = damage_report(&damage);
        if let Some(fields) = answer.as_object_mut() {
            fields.insert("mode".into(), json!("headless"));
            fields.insert("undoable".into(), json!(false));
            fields.insert("resource_repairs".into(), json!(repair.entries()));
            if let Some(sentence) = repair.sentence() {
                fields.insert("repair_summary".into(), json!(sentence));
            }
            if let Some(refresh) = repair.editor_refresh() {
                fields.insert("editor_refresh".into(), refresh);
            }
            if let Some(error) = &repair.editor_error {
                fields.insert("editor_refresh_error".into(), json!(error));
            }
            if let Some(error) = &repair.binary_error {
                fields.insert("binary_uid_error".into(), json!(error));
            }
            if let Some(cache) = repair.uid_cache() {
                fields.insert("uid_cache".into(), cache);
            }
            if let Some(stale) = &repair.uid_cache_stale {
                fields.insert("uid_cache_stale".into(), json!(stale));
            }
            if repair.overlapped {
                fields.insert("overlapped".into(), json!(OVERLAP_NOTE));
            }
            if !damage_entries.is_empty() {
                fields.insert("resource_damage".into(), json!(damage_entries));
            }
            if !data_loss.is_empty() {
                fields.insert("headless_data_loss".into(), json!(data_loss));
            }
        }
        let text = serde_json::to_string_pretty(&answer).unwrap_or_default();
        match warning {
            Some(warning) => ToolResult::error(
                format!("{text}\n{warning}"),
                &[if data_loss.is_empty() {
                    "Restore the file from version control, or put the listed uids back"
                } else {
                    "Open the project in the editor with the Godot MCP Bridge plugin and set the MultiMesh there, or place the instances as nodes"
                }],
            ),
            None => ToolResult::text(text),
        }
    }

    pub(super) async fn handle_run_script(&self, args: Value) -> ToolResult {
        let Some(script) = str_arg(&args, "script") else {
            return missing_argument("script");
        };
        if !script.ends_with(".gd") {
            return ToolResult::error(
                format!("Only .gd scripts can be run: {script}"),
                &["Use a SceneTree script such as res://tests/check.gd"],
            );
        }
        let project = match self.resolve_project(&args).await {
            Ok(project) => project,
            Err(result) => return result,
        };
        let file = match resolve_in_project(&project.dir, script) {
            Ok(file) => file,
            Err(problem) => {
                return ToolResult::error(
                    problem,
                    &["Use a res:// path or a path inside the project directory"],
                );
            }
        };
        if !file.is_file() {
            return ToolResult::error(
                format!(
                    "Script file not found: {}",
                    res_display(&project.dir, &file)
                ),
                &["Check the path; res:// paths are resolved against the project directory"],
            );
        }
        let script_res = res_display(&project.dir, &file);
        if let Some(problem) = main_loop_problem(&project.dir, &file) {
            return ToolResult::error(
                problem,
                &[
                    "Start the script with `extends SceneTree`, do the work in _initialize() and end with quit()",
                    "To change a scene or resource with the editor open, use the editor tools instead of a script",
                ],
            );
        }
        let user_args = match user_args_of(&args) {
            Ok(values) => values.unwrap_or_default(),
            Err(result) => return result,
        };
        let timeout_seconds = match script_timeout_seconds(&args) {
            Ok(seconds) => seconds,
            Err(result) => return result,
        };
        let fixed_fps = match script_fixed_fps(&args) {
            Ok(fps) => fps,
            Err(result) => return result,
        };
        // A headless script loads the .godot/imported cache as it is, so stale imports are
        // reimported (or reported) before it starts, and before the snapshot, so a reimport is
        // not taken for the script's own writes.
        let imports = self.check_imports(&project.dir).await;
        // Other script runs in the project may work at the same time; a repair or an import
        // waits for them, and they wait for it.
        let (turn, running) = self.gates.begin_script(&project.dir).await;
        let run = self
            .cli
            .run_script(&project.dir, &file, &user_args, timeout_seconds, fixed_fps)
            .await;
        drop(running);
        match run {
            Ok(report) => {
                let mut repair = self.repair_resources(&project.dir, &turn).await;
                repair.overlapped = turn.overlapped();
                let damage = {
                    let _alone = turn.exclusive().await;
                    damage_since(turn.snapshot(), &project.dir).await
                };
                script_run_result(
                    &report,
                    &script_res,
                    timeout_seconds,
                    fixed_fps,
                    &damage,
                    &repair,
                    imports.as_ref(),
                )
            }
            Err(error) => ToolResult::error(
                format!("Failed to run the script: {error}"),
                &["Verify GODOT_PATH points to a working Godot executable"],
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_refresh_cuts_long_lists_and_names_their_totals() {
        let paths: Vec<String> = (0..30)
            .map(|index| format!("res://kit/{index}.tscn"))
            .collect();
        let report = RepairReport {
            repairs: Vec::new(),
            written: paths.clone(),
            editor: Some(json!({
                "mode": "refresh",
                "refreshed": paths,
                "not_scanned": ["res://kit/odd.bin"],
            })),
            editor_error: None,
            binary_error: None,
            uid_cache_recorded: None,
            uid_cache_stale: None,
            overlapped: false,
        };
        let answer = report.editor_refresh().expect("answer");
        assert_eq!(answer["mode"], "refresh");
        assert_eq!(answer["refreshed"].as_array().map(Vec::len), Some(20));
        assert_eq!(answer["refreshed"][0], "res://kit/0.tscn");
        assert_eq!(answer["refreshed_total"], 30);
        assert_eq!(answer["not_scanned"], json!(["res://kit/odd.bin"]));
        assert!(answer.get("not_scanned_total").is_none(), "{answer}");
    }

    #[test]
    fn path_examples_names_three_and_counts_the_rest() {
        assert_eq!(path_examples(["res://a"].into_iter()), "res://a");
        assert_eq!(
            path_examples(["res://a", "res://b", "res://c", "res://d", "res://e"].into_iter()),
            "res://a, res://b, res://c and 2 more"
        );
    }

    fn fixes(count: usize) -> Vec<BinaryUidFix> {
        (0..count)
            .map(|index| BinaryUidFix {
                path: format!("res://zones/zone_{index}_mesh.res"),
                uid: format!("uid://zone{index}"),
                new_uid: false,
            })
            .collect()
    }

    /// The frog-world run: one Godot process wrote 77 of 97 uids before its time ran out. Each
    /// further pass gets only the files still missing, until all of them carry their uid.
    #[tokio::test]
    async fn binary_uids_left_by_a_timed_out_pass_are_written_by_the_next() {
        let plan = fixes(100);
        let written = std::sync::Mutex::new(std::collections::BTreeSet::new());
        let sizes = std::sync::Mutex::new(Vec::new());
        let error = write_binary_uids_in_passes(
            &plan,
            |pending: Vec<BinaryUidFix>| {
                sizes.lock().expect("sizes").push(pending.len());
                let mut written = written.lock().expect("written");
                for fix in pending.iter().take(77) {
                    written.insert(fix.path.clone());
                }
                let timed_out = pending.len() > 77;
                async move {
                    if timed_out {
                        Err(McpError::Process(
                            "Godot did not write them within 30s".into(),
                        ))
                    } else {
                        Ok(())
                    }
                }
            },
            |fix| written.lock().expect("written").contains(&fix.path),
        )
        .await;
        assert_eq!(error, None);
        assert_eq!(*sizes.lock().expect("sizes"), vec![100, 23]);
        assert_eq!(written.lock().expect("written").len(), 100);
    }

    /// A pass that writes nothing ends the passes, and the error says how many files are left,
    /// why, and how to put the uids back.
    #[tokio::test]
    async fn binary_uids_still_missing_are_counted_with_the_remedy() {
        let plan = fixes(5);
        let written = std::sync::Mutex::new(std::collections::BTreeSet::new());
        let calls = std::sync::Mutex::new(0);
        let error = write_binary_uids_in_passes(
            &plan,
            |pending: Vec<BinaryUidFix>| {
                let mut count = calls.lock().expect("calls");
                *count += 1;
                if *count == 1 {
                    let mut written = written.lock().expect("written");
                    for fix in pending.iter().take(1) {
                        written.insert(fix.path.clone());
                    }
                }
                async {
                    Err(McpError::Process(
                        "Godot did not write them within 30s".into(),
                    ))
                }
            },
            |fix| written.lock().expect("written").contains(&fix.path),
        )
        .await
        .expect("error");
        assert_eq!(*calls.lock().expect("calls"), 2);
        assert!(
            error.starts_with("4 of 5 rewritten binary scenes and resources still lack their uid after 2 Godot passes (res://zones/zone_1_mesh.res, "),
            "{error}"
        );
        assert!(error.contains("within 30s"), "{error}");
        assert!(
            error.contains("ResourceSaver.set_uid(path, ResourceUID.text_to_id(uid))"),
            "{error}"
        );
    }
}
