//! Batch mode of `godot_set_import_params`: the same change on every imported file that `paths`
//! (or a folder or a pattern given as `path`) names, then one reimport.
//!
//! Everything that can be checked before a file is written is checked for the whole set first:
//! a match that is empty, a matched file Godot has not imported yet, an importer that does not
//! fit a file, files of different importers when `importer` does not say which one to use, and a
//! `copy_from` of another importer. A refusal changes nothing. After that, a file whose change
//! Godot refuses (an option of another type) is listed under failures and the others go ahead.
//!
//! Without the editor, one headless Godot run changes every `.import` file and one
//! `godot --headless --import` imports them. With the editor, each file is changed through the
//! bridge without a reimport, and one `resave_resources` reimports them all, the way the
//! FileSystem dock's Reimport does for a selection. The answer carries counts and capped lists,
//! never the parameters of each file.

use super::{
    IMAGES, Imported, check_importer, editor_has_project, exit_text, godot_failed, import_limit,
    import_report, imported, modified, newer_than, readable, refusal, refusal_parts, slashes,
    wants_reimport,
};
use crate::paths::{res_display, resolve_in_project, skipped_by_godot};
use crate::protocol::ToolResult;
use crate::tools::world_map::wildcard_match;
use crate::tools::{ToolManager, bridge_error_result, str_arg};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How many entries `paths` may hold.
pub(super) const MAX_ENTRIES: usize = 256;
/// How many files one call may change.
const MAX_FILES: usize = 2000;
/// How many paths a list in the answer shows.
const LISTED: usize = 50;
const MAX_PATTERN_CHARS: usize = 512;

/// Whether `path` names several files: a pattern, or a folder of the project.
pub(super) fn names_several(project: &Path, path: &str) -> bool {
    let path = path.trim();
    !path.is_empty()
        && (is_pattern(path) || resolve_in_project(project, path).is_ok_and(|dir| dir.is_dir()))
}

fn is_pattern(entry: &str) -> bool {
    entry.contains(['*', '?'])
}

/// The files a batch call names.
#[derive(Default)]
struct Matched {
    /// Imported files, by res:// path.
    files: BTreeMap<String, Imported>,
    /// Matched files Godot imports but has not imported yet (no `.import`).
    not_imported: BTreeSet<String>,
    /// Entries that matched nothing.
    unmatched: Vec<String>,
}

/// The entries of the call: `path` when it names several files, and every entry of `paths`.
fn entries(args: &Value) -> Result<Vec<String>, String> {
    let mut entries = Vec::new();
    if let Some(path) = str_arg(args, "path").filter(|path| !path.trim().is_empty()) {
        entries.push(path.trim().to_string());
    }
    match args.get("paths") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            if items.len() > MAX_ENTRIES {
                return Err(format!("paths holds at most {MAX_ENTRIES} entries"));
            }
            for item in items {
                match item.as_str().map(str::trim) {
                    Some(entry) if !entry.is_empty() => entries.push(entry.to_string()),
                    _ => {
                        return Err(format!(
                            "every entry of paths must be a non-empty string; got {item}"
                        ));
                    }
                }
            }
        }
        Some(other) => return Err(format!("paths must be an array of strings; got {other}")),
    }
    if entries.is_empty() {
        return Err("paths is empty".into());
    }
    Ok(entries)
}

fn matched(project: &Path, entries: &[String]) -> Result<Matched, ToolResult> {
    let mut found = Matched::default();
    for entry in entries {
        let before = found.files.len() + found.not_imported.len();
        if is_pattern(entry) {
            let (base, pattern) = pattern_parts(project, entry).map_err(|problem| {
                ToolResult::error(
                    problem,
                    &["Pass a res:// or project-relative pattern, such as res://art/**/*.png"],
                )
            })?;
            for file in walk(&base) {
                let relative = res_display(project, &file);
                let relative = relative.strip_prefix("res://").unwrap_or(&relative);
                let segments: Vec<&str> = relative.split('/').collect();
                if glob_match(&pattern, &segments) {
                    classify(project, file, false, &mut found)?;
                }
            }
        } else {
            let fix =
                ["Pass files, folders or patterns inside the project, such as res://art/**/*.png"];
            let target = resolve_in_project(project, entry)
                .map_err(|problem| ToolResult::error(problem, &fix))?;
            if target.is_dir() {
                for file in walk(&target) {
                    classify(project, file, false, &mut found)?;
                }
            } else if target.is_file() {
                classify(project, target, true, &mut found)?;
            } else {
                return Err(ToolResult::error(
                    format!(
                        "{} is not a file or folder of the project",
                        res_display(project, &target)
                    ),
                    &fix,
                ));
            }
        }
        if found.files.len() + found.not_imported.len() == before {
            found.unmatched.push(entry.clone());
        }
    }
    Ok(found)
}

/// Sorts a matched file into the imported ones or the ones without a `.import`. A file found by
/// a folder or a pattern that Godot does not import (a script, a scene, a sidecar) is left out;
/// one named on its own is checked as the single-file call checks it.
fn classify(
    project: &Path,
    file: PathBuf,
    named: bool,
    found: &mut Matched,
) -> Result<(), ToolResult> {
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !named && (name.ends_with(".import") || name.ends_with(".uid")) {
        return Ok(());
    }
    let mut sidecar_name = file.file_name().unwrap_or_default().to_os_string();
    sidecar_name.push(".import");
    let has_sidecar = file.with_file_name(sidecar_name).is_file();
    let res = res_display(project, &file);
    if named || has_sidecar {
        if !has_sidecar && !name.ends_with(".import") {
            found.not_imported.insert(res);
            return Ok(());
        }
        let imported = imported(project, &res, "paths")?;
        found.files.insert(imported.res.clone(), imported);
    } else if imports(&name) {
        found.not_imported.insert(res);
    }
    Ok(())
}

/// Whether Godot imports a file of this name by default.
fn imports(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or_default();
    IMAGES.contains(&extension)
        || super::IMPORTERS.iter().any(|(importer, extensions, _)| {
            !matches!(*importer, "keep" | "skip") && extensions.contains(&extension)
        })
}

/// The folder a pattern's walk starts from (its leading names without wildcards) and the
/// pattern's names from the project root.
fn pattern_parts(project: &Path, entry: &str) -> Result<(PathBuf, Vec<String>), String> {
    if entry.chars().count() > MAX_PATTERN_CHARS {
        return Err(format!(
            "pattern {entry:?} is longer than {MAX_PATTERN_CHARS} characters"
        ));
    }
    let relative = entry
        .strip_prefix("res://")
        .unwrap_or(entry)
        .replace('\\', "/");
    if relative.starts_with('/') || relative.chars().nth(1) == Some(':') {
        return Err(format!(
            "pattern {entry:?} is not a res:// or project-relative path"
        ));
    }
    let segments: Vec<String> = relative
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .map(str::to_string)
        .collect();
    if segments.iter().any(|segment| segment == "..") {
        return Err(format!(
            "Parent directory segments ('..') are not allowed: {entry}"
        ));
    }
    let literal: Vec<&str> = segments
        .iter()
        .take_while(|segment| !is_pattern(segment))
        .map(String::as_str)
        .collect();
    let base = if literal.is_empty() {
        project.to_path_buf()
    } else {
        resolve_in_project(project, &literal.join("/"))?
    };
    Ok((base, segments))
}

/// Whether the names of a path match the names of a pattern, where `**` stands for any number
/// of folders and `*` and `?` work inside one name.
///
/// Filled from the ends, one cell per pair of positions: trying each way to share the path among
/// several `**` would take time exponential in their number.
fn glob_match(pattern: &[String], path: &[&str]) -> bool {
    let width = path.len() + 1;
    // rest[p * width + n]: whether pattern[p..] matches path[n..].
    let mut rest = vec![false; (pattern.len() + 1) * width];
    rest[pattern.len() * width + path.len()] = true;
    for p in (0..pattern.len()).rev() {
        for n in (0..=path.len()).rev() {
            rest[p * width + n] = if pattern[p] == "**" {
                rest[(p + 1) * width + n] || (n < path.len() && rest[p * width + n + 1])
            } else {
                n < path.len()
                    && rest[(p + 1) * width + n + 1]
                    && wildcard_match(&pattern[p], path[n])
            };
        }
    }
    rest[0]
}

/// The files under `dir`, as Godot's file system sees them: hidden entries, folders with a
/// `.gdignore` or their own `project.godot`, and links are left out.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return files;
    }
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if !skipped_by_godot(&path, true) {
                    pending.push(path);
                }
            } else if kind.is_file() && !skipped_by_godot(&path, false) {
                files.push(path);
            }
        }
    }
    files
}

/// The importer a `.import` file names in its `[remap]` section.
fn sidecar_importer(sidecar: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(sidecar) else {
        return String::new();
    };
    let mut in_remap = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_remap = line == "[remap]";
        } else if in_remap && let Some(value) = line.strip_prefix("importer=") {
            return value.trim().trim_matches('"').to_string();
        }
    }
    String::new()
}

/// What happened to one file.
struct Outcome {
    res: String,
    sidecar: PathBuf,
    /// The change answer, or why the file was not changed.
    answer: Result<Value, String>,
}

impl Outcome {
    fn changed(&self) -> bool {
        self.answer.as_ref().is_ok_and(|answer| {
            answer.get("importer_changed") == Some(&json!(true))
                || answer
                    .get("changed")
                    .and_then(Value::as_array)
                    .is_some_and(|changed| !changed.is_empty())
        })
    }
}

fn shown(items: &[String], what: &str) -> String {
    let mut text = items
        .iter()
        .take(20)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > 20 {
        text.push_str(&format!(" and {} more {what}", items.len() - 20));
    }
    text
}

fn capped(items: &[String]) -> Value {
    json!(items.iter().take(LISTED).collect::<Vec<_>>())
}

pub(super) async fn set_many(
    tools: &ToolManager,
    args: &Value,
    project: &Path,
    params: Map<String, Value>,
) -> ToolResult {
    let entries = match entries(args) {
        Ok(entries) => entries,
        Err(problem) => {
            return ToolResult::error(
                problem,
                &["Pass paths: files, folders or patterns such as [\"res://art/**/*.png\"]"],
            );
        }
    };
    let mut found = match matched(project, &entries) {
        Ok(found) => found,
        Err(result) => return result,
    };
    if !found.not_imported.is_empty() {
        let missing: Vec<String> = found.not_imported.iter().cloned().collect();
        return ToolResult::error(
            format!(
                "{} matched file(s) have no .import file yet, so Godot has not imported them and they have no import parameters: {}; nothing was changed",
                missing.len(),
                shown(&missing, "files")
            ),
            &[
                "Import them first with godot_resave_resources (paths: the files listed), then call again",
                "Or narrow paths to files Godot has imported; a file Godot does not import (a script, a scene, a .tres) has no import parameters",
            ],
        );
    }
    if found.files.is_empty() {
        return ToolResult::error(
            format!(
                "No imported file of the project matches {}; nothing was changed",
                entries.join(", ")
            ),
            &[
                "Check the pattern: * and ? match inside one name, ** any number of folders (res://art/**/*.png)",
                "Paths are res:// or project-relative; hidden folders and folders with a .gdignore are not searched",
            ],
        );
    }

    let copy_from = match str_arg(args, "copy_from").filter(|path| !path.trim().is_empty()) {
        None => None,
        Some(path) => match imported(project, path, "copy_from") {
            Ok(other) => Some(other),
            Err(result) => return result,
        },
    };
    // The file copied from is the model, not a target.
    let copy_source_skipped = copy_from
        .as_ref()
        .is_some_and(|other| found.files.remove(&other.res).is_some());
    if found.files.is_empty() {
        return ToolResult::error(
            "The only matched file is copy_from itself; nothing was changed",
            &["Pass other files in paths, or another file as copy_from"],
        );
    }
    if found.files.len() > MAX_FILES {
        return ToolResult::error(
            format!(
                "{} files match, more than the {MAX_FILES} one call changes; nothing was changed",
                found.files.len()
            ),
            &["Narrow the patterns, such as one folder per call"],
        );
    }

    let importer = str_arg(args, "importer")
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    if let Some(name) = &importer {
        let unfit: Vec<String> = found
            .files
            .values()
            .filter_map(|file| {
                check_importer(name, &file.source)
                    .err()
                    .map(|problem| format!("{}: {problem}", file.res))
            })
            .collect();
        if !unfit.is_empty() {
            return ToolResult::error(
                format!(
                    "The {name} importer does not fit {} matched file(s); nothing was changed: {}",
                    unfit.len(),
                    unfit.iter().take(5).cloned().collect::<Vec<_>>().join("; ")
                ),
                &[
                    "Narrow paths to files that importer takes, such as *.png for a texture importer",
                    "Pass one of the importers the message lists",
                ],
            );
        }
    }
    let mut importers: BTreeMap<String, usize> = BTreeMap::new();
    for file in found.files.values() {
        *importers
            .entry(sidecar_importer(&file.sidecar))
            .or_default() += 1;
    }
    if importer.is_none() && importers.len() > 1 {
        let counts: Vec<String> = importers
            .iter()
            .map(|(name, count)| {
                let name = if name.is_empty() { "none" } else { name };
                format!("{name} ({count})")
            })
            .collect();
        return ToolResult::error(
            format!(
                "The matched files are imported by different importers: {}; their options differ, so nothing was changed",
                counts.join(", ")
            ),
            &[
                "Narrow paths to one kind of file, such as res://art/**/*.png",
                "Or pass importer to import every matched file with it (a new importer starts from its defaults)",
            ],
        );
    }
    let target_importer = importer
        .clone()
        .or_else(|| importers.keys().next().cloned())
        .unwrap_or_default();
    if let Some(other) = &copy_from {
        let source_importer = sidecar_importer(&other.sidecar);
        if source_importer != target_importer {
            return ToolResult::error(
                format!(
                    "copy_from {} is imported by the {source_importer} importer and the files by the {target_importer} importer, so their parameters do not match; nothing was changed",
                    other.res
                ),
                &["Copy from a file of the same kind (a texture from a texture)"],
            );
        }
    }

    let files: Vec<Imported> = std::mem::take(&mut found.files).into_values().collect();
    let wants_reimport = wants_reimport(args);
    let run = Run {
        tools,
        args,
        project,
        params: &params,
        copy_from: copy_from.as_ref(),
        importer: importer.as_deref(),
        wants_reimport,
    };
    let done = if editor_has_project(tools, project).await {
        run.through_editor(&files).await
    } else {
        run.headless(&files).await
    };
    let (mut report, mut outcomes, afters) = match done {
        Ok(done) => done,
        Err(result) => return result,
    };

    // After the reimport: an importer Godot does not have for a file, and options it dropped.
    let mut ignored: BTreeSet<String> = BTreeSet::new();
    for outcome in &mut outcomes {
        let Some(after) = afters.get(&outcome.res) else {
            continue;
        };
        if let Some(name) = &importer {
            let used = after.get("importer").and_then(Value::as_str).unwrap_or("");
            if used != name {
                outcome.answer = Err(format!(
                    "Godot has no {name} importer for this file, so the reimport imported it with {used}"
                ));
                continue;
            }
        }
        if let Some(Value::Object(stored)) = after.get("params") {
            ignored.extend(
                params
                    .keys()
                    .filter(|key| !stored.contains_key(*key))
                    .cloned(),
            );
        }
    }

    let mut changed_paths = Vec::new();
    let mut failures = Vec::new();
    let mut unchanged = 0usize;
    let mut options_changed: BTreeSet<String> = BTreeSet::new();
    let mut new_options: BTreeSet<String> = BTreeSet::new();
    for outcome in &outcomes {
        match &outcome.answer {
            Err(reason) => failures.push(json!({"path": outcome.res, "reason": reason})),
            Ok(answer) => {
                let names = |key: &str| {
                    answer
                        .get(key)
                        .and_then(Value::as_array)
                        .map(|names| {
                            names
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                };
                options_changed.extend(names("changed"));
                new_options.extend(names("new_options"));
                if outcome.changed() {
                    changed_paths.push(outcome.res.clone());
                } else {
                    unchanged += 1;
                }
            }
        }
    }

    report["matched"] = json!(outcomes.len());
    report["changed"] = json!(changed_paths.len());
    report["unchanged"] = json!(unchanged);
    report["failed"] = json!(failures.len());
    report["changed_paths"] = capped(&changed_paths);
    if changed_paths.len() > LISTED {
        report["changed_paths_more"] = json!(changed_paths.len() - LISTED);
    }
    report["failures"] = json!(failures.iter().take(LISTED).collect::<Vec<_>>());
    if failures.len() > LISTED {
        report["failures_more"] = json!(failures.len() - LISTED);
    }
    report["importer"] = json!(target_importer);
    report["options_changed"] = json!(options_changed);
    report["new_options"] = json!(new_options);
    let ignored: Vec<String> = ignored.into_iter().collect();
    if !ignored.is_empty() {
        report["warning"] = json!(format!(
            "The {target_importer} importer has no option named {}, so the reimport dropped it; godot_get_import_params lists the options it has",
            ignored.join(", ")
        ));
    }
    report["ignored_options"] = json!(ignored);
    if let Some(other) = &copy_from {
        report["copy_from"] = json!(other.res);
    }
    let mut notes: Vec<String> = Vec::new();
    if copy_source_skipped {
        notes.push("copy_from matched too and was left as it is".into());
    }
    if !found.unmatched.is_empty() {
        notes.push(format!(
            "Matched nothing: {}",
            shown(&found.unmatched, "entries")
        ));
    }
    if report["reimported"] != json!(true) && !changed_paths.is_empty() && !wants_reimport {
        notes.push(
            "reimport false: the editor reimports the files on its next scan; godot_resave_resources does it now"
                .into(),
        );
    }
    if changed_paths.is_empty() && failures.is_empty() {
        notes.push("Nothing changed, so nothing was reimported".into());
    }
    if let Some(Value::String(note)) = report.get("note") {
        notes.insert(0, note.clone());
    }
    if notes.is_empty() {
        if let Some(object) = report.as_object_mut() {
            object.remove("note");
        }
    } else {
        report["note"] = json!(notes.join(". "));
    }
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    if !failures.is_empty() && changed_paths.is_empty() && unchanged == 0 {
        return ToolResult::error(
            format!("No matched file could be changed\n\nDetails:\n{text}"),
            &[
                "Read the reason of each failure and fix it; godot_get_import_params shows a file's options and their types",
            ],
        );
    }
    ToolResult::text(text)
}

/// The report so far, every file's outcome, and each changed file's parameters after the
/// reimport by res:// path (empty when nothing was reimported).
type Done = (Value, Vec<Outcome>, BTreeMap<String, Value>);

struct Run<'a> {
    tools: &'a ToolManager,
    args: &'a Value,
    project: &'a Path,
    params: &'a Map<String, Value>,
    copy_from: Option<&'a Imported>,
    importer: Option<&'a str>,
    wants_reimport: bool,
}

impl Run<'_> {
    fn reason(&self, answer: &Value) -> Option<String> {
        refusal_parts(answer, self.project).map(|(message, _)| message)
    }

    /// The parameters stored, but the reimport failed: an error that names what was changed.
    fn import_failed(&self, what: &str, changed: &[&Outcome], mut report: Value) -> ToolResult {
        let paths: Vec<String> = changed.iter().map(|outcome| outcome.res.clone()).collect();
        report["changed"] = json!(paths.len());
        report["changed_paths"] = capped(&paths);
        report["reimported"] = json!(false);
        ToolResult::error(
            format!(
                "The parameters of {} file(s) were stored, but the import {what}\n\nDetails:\n{}",
                paths.len(),
                serde_json::to_string_pretty(&report).unwrap_or_default()
            ),
            &[
                "Read the import errors in the details and fix what they name; godot_resave_resources imports again",
                "Raise timeout_seconds for many or large files",
            ],
        )
    }

    async fn headless(&self, files: &[Imported]) -> Result<Done, ToolResult> {
        let sidecars: Vec<String> = files.iter().map(|file| slashes(&file.sidecar)).collect();
        let mut request = json!({"action": "set_many", "files": sidecars, "params": self.params});
        if let Some(other) = self.copy_from {
            request["copy_from"] = json!(slashes(&other.sidecar));
        }
        if let Some(name) = self.importer {
            request["importer"] = json!(name);
        }
        let written_before: Vec<Option<SystemTime>> =
            files.iter().map(|file| modified(&file.sidecar)).collect();
        let answer = self
            .tools
            .cli
            .import_params(&request)
            .await
            .map_err(|error| godot_failed(&error))?;
        if let Some(result) = refusal(&answer, self.project) {
            return Err(result);
        }
        let results = answer
            .get("results")
            .and_then(Value::as_array)
            .filter(|results| results.len() == files.len())
            .ok_or_else(|| {
                ToolResult::error(
                    format!("Godot answered the batch change with something unexpected: {answer}"),
                    &["Verify GODOT_PATH points to a working Godot editor executable, then retry"],
                )
            })?;
        let outcomes: Vec<Outcome> = files
            .iter()
            .zip(results)
            .map(|(file, result)| Outcome {
                res: file.res.clone(),
                sidecar: file.sidecar.clone(),
                answer: match self.reason(result) {
                    Some(reason) => Err(reason),
                    None => Ok(result.clone()),
                },
            })
            .collect();
        let mut report = json!({"source": "headless", "reimported": false});
        let changed: Vec<&Outcome> = outcomes
            .iter()
            .filter(|outcome| outcome.changed())
            .collect();
        let mut afters = BTreeMap::new();
        if self.wants_reimport && !changed.is_empty() {
            for (file, before) in files.iter().zip(&written_before) {
                if let Some(before) = before
                    && changed.iter().any(|outcome| outcome.res == file.res)
                {
                    newer_than(&file.sidecar, *before);
                }
            }
            let limit = import_limit(self.args);
            let alone = self.tools.gates.exclusive(self.project).await;
            let run = match self
                .tools
                .cli
                .import_project_within(self.project, limit)
                .await
            {
                Ok(run) => readable(run),
                Err(error) => return Err(godot_failed(&error)),
            };
            drop(alone);
            let errors = import_report(&run)["errors"].clone();
            report["import"] = json!({
                "exit_code": run.exit_code,
                "duration_seconds": (run.duration.as_secs_f64() * 10.0).round() / 10.0,
                "errors": errors,
            });
            if run.timed_out || run.exit_code != Some(0) {
                report["import"] = import_report(&run);
                let what = if run.timed_out {
                    format!("did not finish within {}s", limit.as_secs())
                } else {
                    format!("failed (exit code {})", exit_text(run.exit_code))
                };
                return Err(self.import_failed(&what, &changed, report));
            }
            report["reimported"] = json!(true);
            let sidecars: Vec<String> = changed
                .iter()
                .map(|outcome| slashes(&outcome.sidecar))
                .collect();
            let read = json!({"action": "get_many", "files": sidecars});
            if let Ok(answer) = self.tools.cli.import_params(&read).await
                && let Some(results) = answer.get("results").and_then(Value::as_array)
            {
                for (outcome, after) in changed.iter().zip(results) {
                    if after.get("error").is_none() {
                        afters.insert(outcome.res.clone(), after.clone());
                    }
                }
            }
        }
        Ok((report, outcomes, afters))
    }

    async fn through_editor(&self, files: &[Imported]) -> Result<Done, ToolResult> {
        let bridge = self
            .tools
            .bridge
            .clone()
            .with_timeout(Duration::from_secs(90));
        let mut outcomes = Vec::with_capacity(files.len());
        for file in files {
            let mut command = json!({
                "action": "set", "path": file.res, "params": self.params, "reimport": false
            });
            if let Some(other) = self.copy_from {
                command["copy_from"] = json!(other.res);
            }
            if let Some(name) = self.importer {
                command["importer"] = json!(name);
            }
            let answer = match bridge.send_command("import_params", command).await {
                Ok(answer) => match self.reason(&answer) {
                    Some(reason) => Err(reason),
                    None => Ok(answer),
                },
                // The editor went away before anything was written: nothing to report but that.
                Err(error) if outcomes.is_empty() => return Err(bridge_error_result(&error)),
                Err(error) => Err(error.to_string()),
            };
            outcomes.push(Outcome {
                res: file.res.clone(),
                sidecar: file.sidecar.clone(),
                answer,
            });
        }
        let mut report = json!({"source": "editor", "reimported": false});
        let changed: Vec<&Outcome> = outcomes
            .iter()
            .filter(|outcome| outcome.changed())
            .collect();
        let mut afters = BTreeMap::new();
        if self.wants_reimport && !changed.is_empty() {
            let paths: Vec<&str> = changed.iter().map(|outcome| outcome.res.as_str()).collect();
            let limit = import_limit(self.args);
            let reimport = self.tools.bridge.clone().with_timeout(limit);
            let answer = match reimport
                .send_command("resave_resources", json!({"paths": paths}))
                .await
            {
                Ok(answer) => answer,
                Err(error) => {
                    return Err(self.import_failed(
                        &format!("through the editor failed: {error}"),
                        &changed,
                        report,
                    ));
                }
            };
            if answer.get("timed_out").and_then(Value::as_bool) == Some(true) {
                return Err(self.import_failed(
                    "through the editor did not finish in time",
                    &changed,
                    report,
                ));
            }
            report["reimported"] = json!(true);
            if let Some(unseen) = answer
                .get("not_scanned")
                .and_then(Value::as_array)
                .filter(|unseen| !unseen.is_empty())
            {
                report["not_scanned"] = json!(unseen);
            }
            if self.importer.is_some() {
                report["note"] = json!(
                    "An open scene that holds a file's resource of the old type keeps it until the scene is reopened"
                );
            }
            for outcome in &changed {
                let read = json!({"action": "get", "path": outcome.res});
                if let Ok(after) = bridge.send_command("import_params", read).await
                    && after.get("error").is_none()
                {
                    afters.insert(outcome.res.clone(), after);
                }
            }
        }
        Ok((report, outcomes, afters))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> Vec<String> {
        text.split('/').map(str::to_string).collect()
    }

    #[test]
    fn patterns_match_names_and_any_number_of_folders() {
        let path = |text: &'static str| text.split('/').collect::<Vec<_>>();
        assert!(glob_match(&pattern("art/**/*.png"), &path("art/a.png")));
        assert!(glob_match(&pattern("art/**/*.png"), &path("art/x/y/a.png")));
        assert!(!glob_match(&pattern("art/**/*.png"), &path("art/x/a.webp")));
        assert!(!glob_match(&pattern("art/*.png"), &path("art/x/a.png")));
        assert!(glob_match(&pattern("**/icon?.svg"), &path("ui/icon1.svg")));
        assert!(glob_match(&pattern("**"), &path("a/b/c")));
        assert!(!glob_match(&pattern("art/*.png"), &path("other/a.png")));
        assert!(glob_match(&pattern("**/**/a.png"), &path("a.png")));
        assert!(glob_match(
            &pattern("a/**/**/b/*.png"),
            &path("a/x/b/c.png")
        ));
        assert!(!glob_match(&pattern("a/**/b/**/c"), &path("a/b/x/d")));
    }

    #[test]
    fn many_double_stars_do_not_backtrack_without_end() {
        // A pattern may hold about 170 `**` names; trying every way to share a deep path among
        // them would not end, and a call that never awaits cannot be cancelled.
        let stars = vec!["**".to_string(); 170];
        let mut many = stars.clone();
        many.push("missing.png".into());
        let mut interleaved: Vec<String> = Vec::new();
        for _ in 0..80 {
            interleaved.push("**".into());
            interleaved.push("*".into());
        }
        interleaved.push("missing.png".into());
        let deep: Vec<String> = (0..40).map(|index| format!("d{index}")).collect();
        let mut path: Vec<&str> = deep.iter().map(String::as_str).collect();
        path.push("a.png");
        let started = std::time::Instant::now();
        assert!(!glob_match(&many, &path));
        assert!(!glob_match(&interleaved, &path));
        let mut found = stars;
        found.push("a.png".into());
        assert!(glob_match(&found, &path));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    fn project() -> tempfile::TempDir {
        let project = tempfile::tempdir().expect("project");
        let root = project.path();
        std::fs::write(root.join("project.godot"), "").expect("project.godot");
        for dir in ["art/ui", "art/.hidden", "art/ignored", "sounds"] {
            std::fs::create_dir_all(root.join(dir)).expect("dir");
        }
        std::fs::write(root.join("art/ignored/.gdignore"), "").expect(".gdignore");
        let texture = "[remap]\n\nimporter=\"texture\"\n\n[params]\n\ncompress/mode=0\n";
        for file in [
            "art/a.png",
            "art/ui/b.png",
            "art/.hidden/c.png",
            "art/ignored/d.png",
        ] {
            std::fs::write(root.join(file), b"png").expect("png");
            std::fs::write(root.join(format!("{file}.import")), texture).expect("sidecar");
        }
        std::fs::write(root.join("art/ui/b.png.uid"), "uid://b").expect("uid");
        std::fs::write(root.join("art/player.gd"), "extends Node\n").expect("script");
        std::fs::write(root.join("sounds/hit.wav"), b"wav").expect("wav");
        std::fs::write(
            root.join("sounds/hit.wav.import"),
            "[remap]\nimporter=\"wav\"\n",
        )
        .expect("wav sidecar");
        project
    }

    fn res_paths(found: &Matched) -> Vec<&str> {
        found.files.keys().map(String::as_str).collect()
    }

    #[test]
    fn folders_and_patterns_find_the_imported_files_godot_sees() {
        let project = project();
        let root = project.path();
        let found = matched(root, &["res://art/**/*.png".into()]).expect("matched");
        assert_eq!(res_paths(&found), ["res://art/a.png", "res://art/ui/b.png"]);
        let found = matched(root, &["art".into()]).expect("folder");
        assert_eq!(res_paths(&found), ["res://art/a.png", "res://art/ui/b.png"]);
        let found =
            matched(root, &["res://**/*.wav".into(), "res://none/*.png".into()]).expect("wav");
        assert_eq!(res_paths(&found), ["res://sounds/hit.wav"]);
        assert_eq!(found.unmatched, ["res://none/*.png"]);
        assert!(names_several(root, "res://art"));
        assert!(names_several(root, "art/*.png"));
        assert!(!names_several(root, "res://art/a.png"));
        assert!(pattern_parts(root, "res://../*.png").is_err());
        assert!(pattern_parts(root, "/etc/*.png").is_err());
    }

    #[test]
    fn files_godot_has_not_imported_yet_are_set_apart() {
        let project = project();
        let root = project.path();
        std::fs::write(root.join("art/new.png"), b"png").expect("new");
        let found = matched(root, &["res://art/*".into()]).expect("matched");
        assert_eq!(res_paths(&found), ["res://art/a.png"]);
        assert_eq!(
            found.not_imported.iter().collect::<Vec<_>>(),
            ["res://art/new.png"]
        );
        let found = matched(root, &["res://art/player.gd".into()]).expect("named");
        assert_eq!(
            found.not_imported.iter().collect::<Vec<_>>(),
            ["res://art/player.gd"]
        );
        assert!(matched(root, &["res://art/a.png.import".into()]).is_err());
        assert!(matched(root, &["res://art/missing.png".into()]).is_err());
    }

    #[test]
    fn the_importer_is_read_from_the_remap_section() {
        let project = project();
        let root = project.path();
        assert_eq!(sidecar_importer(&root.join("art/a.png.import")), "texture");
        assert_eq!(sidecar_importer(&root.join("sounds/hit.wav.import")), "wav");
        assert_eq!(sidecar_importer(&root.join("missing.import")), "");
    }
}
