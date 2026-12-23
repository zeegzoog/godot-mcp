//! Text scenes (`.tscn`) written and changed without an editor: a new scene whose root carries
//! a script, and a script attached to or detached from a node the file declares.
//!
//! Only what these two edits need is read: the section headers and the lines that start
//! outside a string (a string value may span lines, and a line inside it that starts with `[`
//! is not a section). Everything else in the file is kept byte for byte.

use super::authoring::godot_string;
use std::path::Path;

/// A script as an `ext_resource` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptRef {
    pub res_path: String,
    pub uid: Option<String>,
}

impl ScriptRef {
    /// The script at `res_path`, with the uid its `.uid` file holds when it has one.
    pub fn of_file(file: &Path, res_path: &str) -> Self {
        let mut uid_file = file.as_os_str().to_owned();
        uid_file.push(".uid");
        let uid = std::fs::read_to_string(uid_file)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| {
                text.strip_prefix("uid://").is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric())
                })
            });
        Self {
            res_path: res_path.to_string(),
            uid,
        }
    }

    fn ext_resource(&self, id: &str) -> String {
        let uid = self
            .uid
            .as_deref()
            .map(|uid| format!(" uid={}", godot_string(uid)))
            .unwrap_or_default();
        format!(
            "[ext_resource type=\"Script\"{uid} path={} id={}]",
            godot_string(&self.res_path),
            godot_string(id)
        )
    }
}

/// The text of a new scene with one root node of `native_type`, named `root_name`, carrying
/// `script` when one is given.
pub fn new_scene(root_name: &str, native_type: &str, script: Option<&ScriptRef>) -> String {
    let node = format!(
        "[node name={} type={}]\n",
        godot_string(root_name),
        godot_string(native_type)
    );
    match script {
        None => format!("[gd_scene format=3]\n\n{node}"),
        Some(script) => {
            let id = "1_script";
            format!(
                "[gd_scene format=3]\n\n{}\n\n{node}script = ExtResource(\"{id}\")\n",
                script.ext_resource(id)
            )
        }
    }
}

/// The text Godot saves for a new resource whose values are all defaults: the header with its uid
/// and a `[resource]` section, without which the text loader stops at "Unexpected end of file".
/// `script` is the global class and its script when the resource is of a script class;
/// `native_type` is then the engine class that script extends.
pub fn new_resource(native_type: &str, uid: &str, script: Option<(&str, &ScriptRef)>) -> String {
    let native_type = godot_string(native_type);
    let uid = godot_string(uid);
    match script {
        None => format!("[gd_resource type={native_type} format=3 uid={uid}]\n\n[resource]\n"),
        Some((class, script)) => {
            let id = "1_script";
            format!(
                "[gd_resource type={native_type} script_class={} format=3 uid={uid}]\n\n{}\n\n[resource]\nscript = ExtResource(\"{id}\")\n",
                godot_string(class),
                script.ext_resource(id)
            )
        }
    }
}

/// What [`set_node_script`] changed.
#[derive(Debug, PartialEq, Eq)]
pub struct ScriptEdit {
    pub text: String,
    /// The node's path as the scene names it ("." for the root).
    pub node_path: String,
    /// The node's type, or `instance` for an instanced scene.
    pub node_type: String,
    /// False when the node already had exactly this script (or none, when detaching).
    pub changed: bool,
}

/// `text` with the node at `node_path` given `script`, or its script removed when `script` is
/// `None`. The node must be declared in this file with a type or an instance: a node that only
/// exists inside an instanced scene has no section to carry the script.
pub fn set_node_script(
    text: &str,
    node_path: &str,
    script: Option<&ScriptRef>,
) -> Result<ScriptEdit, String> {
    let scene = Scene::read(text)?;
    let wanted = normalize_node_path(node_path);
    let node_at = scene.node(&wanted)?;
    let node_type = scene.node_type(node_at, &wanted)?;
    let current = scene.script_line(node_at);
    let ext = scene.ext_resources();
    let newline = if first_line(text).ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let listed = script.and_then(|script| {
        ext.iter()
            .find(|resource| resource.path == Some(script.res_path.as_str()))
    });
    let id = script.map(|_| match listed {
        Some(resource) => resource.id.to_string(),
        None => free_script_id(&ext),
    });
    if current.map(|(_, id)| id) == id.as_deref().map(Some) {
        return Ok(ScriptEdit {
            text: text.to_string(),
            node_path: wanted,
            node_type,
            changed: false,
        });
    }

    let mut changes: Vec<Change> = Vec::new();
    let mut added_resources: i64 = 0;
    // The old script's resource, when this node is the only one that refers to it.
    let unused = current.and_then(|(_, id)| id).and_then(|id| {
        let reference = format!("ExtResource(\"{id}\")");
        let alone = text.matches(&reference).count() == 1;
        ext.iter().find(|resource| alone && resource.id == id)
    });
    let missing = match (script, &id, listed) {
        (Some(script), Some(id), None) => Some(format!("{}{newline}", script.ext_resource(id))),
        _ => None,
    };
    match (missing, unused, ext.last()) {
        (None, None, _) => {}
        (Some(line), Some(old), _) => changes.push((old.at, line_end(text, old.at), line)),
        (None, Some(old), _) => {
            let mut end = line_end(text, old.at);
            // A resource alone between blank lines takes one of them along.
            if text[..old.at].ends_with(&newline.repeat(2)) && text[end..].starts_with(newline) {
                end += newline.len();
            }
            changes.push((old.at, end, String::new()));
            added_resources = -1;
        }
        (Some(line), None, Some(last)) => {
            let at = line_end(text, last.at);
            changes.push((at, at, line));
            added_resources = 1;
        }
        (Some(line), None, None) => {
            // Right before the first section after the header.
            let at = scene.sections.get(1).map_or(text.len(), |(at, _)| *at);
            changes.push((at, at, format!("{line}{newline}")));
            added_resources = 1;
        }
    }
    let line = id.map_or_else(String::new, |id| {
        format!("script = ExtResource(\"{id}\"){newline}")
    });
    match current {
        Some((at, _)) => changes.push((at, line_end(text, at), line)),
        None => {
            let at = line_end(text, node_at);
            // The node may be the last line of a file that does not end in a line break.
            let lead = if text[..at].ends_with('\n') {
                ""
            } else {
                newline
            };
            changes.push((at, at, format!("{lead}{line}")));
        }
    }

    if added_resources != 0
        && let Some((from, to, steps)) = load_steps(first_line(text))
    {
        let next = (steps + added_resources).max(1);
        changes.push((from, to, next.to_string()));
    }
    let result = apply_changes(text, changes)?;
    check_result(
        &result,
        scene
            .sections
            .len()
            .saturating_add_signed(added_resources as isize),
        &wanted,
        script.map(|script| script.res_path.as_str()),
    )?;
    Ok(ScriptEdit {
        text: result,
        node_path: wanted,
        node_type,
        changed: true,
    })
}

/// A replacement of the bytes from the first offset up to the second.
type Change = (usize, usize, String);

/// `text` with every change made. Changes that overlap are refused: one would cut into what the
/// other wrote.
fn apply_changes(text: &str, mut changes: Vec<Change>) -> Result<String, String> {
    changes.sort_by_key(|(from, to, _)| (*from, *to));
    if changes.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err("two changes to the scene text overlap".into());
    }
    let mut result = text.to_string();
    for (from, to, replacement) in changes.into_iter().rev() {
        result.replace_range(from..to, &replacement);
    }
    Ok(result)
}

/// Reads a changed scene again before it is written: it must have the expected number of
/// sections, and the node must carry the wanted script, or none.
fn check_result(
    text: &str,
    sections: usize,
    node_path: &str,
    script: Option<&str>,
) -> Result<(), String> {
    let damaged = |what: String| format!("the change would damage the scene: {what}");
    let scene = Scene::read(text).map_err(damaged)?;
    if scene.sections.len() != sections {
        return Err(damaged(format!(
            "it would have {} sections instead of {sections}",
            scene.sections.len()
        )));
    }
    let node_at = scene.node(node_path).map_err(damaged)?;
    let carried = scene.script_line(node_at).map(|(_, id)| {
        scene
            .ext_resources()
            .iter()
            .find(|resource| Some(resource.id) == id)
            .and_then(|resource| resource.path)
    });
    if carried != script.map(Some) {
        return Err(damaged(format!(
            "{node_path} would not carry the script {}",
            script.unwrap_or("(none)")
        )));
    }
    Ok(())
}

/// An id no `ext_resource` of the scene has.
fn free_script_id(ext: &[ExtResource<'_>]) -> String {
    let mut n = ext.len() + 1;
    loop {
        let id = format!("{n}_script");
        if !ext.iter().any(|resource| resource.id == id) {
            return id;
        }
        n += 1;
    }
}

/// An `ext_resource` section: where it starts, its id and its path.
#[derive(Clone, Copy)]
struct ExtResource<'a> {
    at: usize,
    id: &'a str,
    path: Option<&'a str>,
}

/// A text scene as its section headers: where each section starts, and what its header says.
struct Scene<'a> {
    text: &'a str,
    /// Every line that starts outside a string.
    starts: Vec<usize>,
    sections: Vec<(usize, Header)>,
}

impl<'a> Scene<'a> {
    fn read(text: &'a str) -> Result<Self, String> {
        if !text.starts_with("[gd_scene") {
            return Err("the file is not a text scene: it does not start with [gd_scene".into());
        }
        let starts = line_starts_outside_strings(text);
        let sections = starts
            .iter()
            .filter(|&&at| text[at..].starts_with('['))
            .map(|&at| Ok((at, Header::parse(header_line(text, at))?)))
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self {
            text,
            starts,
            sections,
        })
    }

    /// Where the section starts that declares the node at `wanted` (a normalized path).
    fn node(&self, wanted: &str) -> Result<usize, String> {
        let mut found_paths = Vec::new();
        for (at, header) in &self.sections {
            if header.tag != "node" {
                continue;
            }
            let Some(name) = header.get("name") else {
                return Err("a [node] section has no name".into());
            };
            let path = match header.get("parent") {
                None => ".".to_string(),
                Some(".") => name.to_string(),
                Some(parent) => format!("{parent}/{name}"),
            };
            if path == wanted {
                return Ok(*at);
            }
            found_paths.push(path);
        }
        Err(format!(
            "no node at path {wanted:?} is declared in the scene (it has {})",
            found_paths
                .iter()
                .take(12)
                .map(|path| format!("{path:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// The type the section at `at` declares for its node, or `instance` for an instanced scene.
    fn node_type(&self, at: usize, node_path: &str) -> Result<String, String> {
        let header = self
            .sections
            .iter()
            .find(|(start, _)| *start == at)
            .map(|(_, header)| header);
        match header.map(|header| (header.get("type"), header.has("instance"))) {
            Some((Some(kind), _)) => Ok(kind.to_string()),
            Some((None, true)) => Ok("instance".to_string()),
            _ => Err(format!(
                "the node at {node_path:?} belongs to an instanced scene (its section only overrides values), so its script is set in that scene or in the editor"
            )),
        }
    }

    /// The `script = ...` line of the section at `at`: where it starts, and the id of the
    /// `ext_resource` it names (`None` for a script built into the scene).
    fn script_line(&self, at: usize) -> Option<(usize, Option<&'a str>)> {
        let body_end = self
            .sections
            .iter()
            .map(|(start, _)| *start)
            .find(|&start| start > at)
            .unwrap_or(self.text.len());
        let line = |start: usize| &self.text[start..line_end(self.text, start)];
        self.starts
            .iter()
            .copied()
            .filter(|&start| start > at && start < body_end)
            .find(|&start| property_name(line(start)) == Some("script"))
            .map(|start| {
                let value = line(start).trim_end().split_once('=');
                (
                    start,
                    ext_resource_id(value.map_or("", |(_, value)| value.trim())),
                )
            })
    }

    fn ext_resources(&self) -> Vec<ExtResource<'_>> {
        self.sections
            .iter()
            .filter(|(_, header)| header.tag == "ext_resource")
            .filter_map(|(at, header)| {
                Some(ExtResource {
                    at: *at,
                    id: header.get("id")?,
                    path: header.get("path"),
                })
            })
            .collect()
    }
}

/// "." for the root, otherwise the path without a leading "./" or trailing "/".
fn normalize_node_path(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed == "." {
        ".".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The byte offsets of every line that starts outside a string literal.
fn line_starts_outside_strings(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    let mut in_string = false;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
        }
        if c == '\n' && !in_string && at + 1 < text.len() {
            starts.push(at + 1);
        }
    }
    starts
}

/// The offset just past the line that starts at `at`, its line break included.
fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |end| at + end + 1)
}

fn header_line(text: &str, at: usize) -> &str {
    text[at..line_end(text, at)].trim_end()
}

/// The file's first line, its line break included.
fn first_line(text: &str) -> &str {
    &text[..line_end(text, 0)]
}

/// The property a body line sets (`name = value`), if it is one.
fn property_name(line: &str) -> Option<&str> {
    let (name, _) = line.split_once('=')?;
    let name = name.trim();
    (!name.is_empty() && !name.contains(char::is_whitespace)).then_some(name)
}

/// The id of an `ExtResource("id")` value.
fn ext_resource_id(value: &str) -> Option<&str> {
    value
        .strip_prefix("ExtResource(\"")?
        .strip_suffix("\")")
        .filter(|id| !id.contains('"'))
}

/// The `load_steps` number of a `[gd_scene ...]` header, with the byte range of its digits.
fn load_steps(header: &str) -> Option<(usize, usize, i64)> {
    let key = " load_steps=";
    let from = header.find(key)? + key.len();
    let len = header[from..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(header.len() - from);
    let steps = header[from..from + len].parse().ok()?;
    Some((from, from + len, steps))
}

/// A section header: its tag and its `key=value` attributes, string values decoded.
struct Header {
    tag: String,
    attributes: Vec<(String, String)>,
}

impl Header {
    fn parse(line: &str) -> Result<Self, String> {
        let malformed = || format!("cannot read the section header {line:?}");
        let inner = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .ok_or_else(malformed)?;
        let chars: Vec<char> = inner.chars().collect();
        let mut i = 0;
        let word = |i: &mut usize| {
            let start = *i;
            while *i < chars.len() && (chars[*i].is_alphanumeric() || chars[*i] == '_') {
                *i += 1;
            }
            chars[start..*i].iter().collect::<String>()
        };
        let tag = word(&mut i);
        if tag.is_empty() {
            return Err(malformed());
        }
        let mut attributes = Vec::new();
        loop {
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            let key = word(&mut i);
            if key.is_empty() || chars.get(i) != Some(&'=') {
                return Err(malformed());
            }
            i += 1;
            // Godot writes `binds= [...]`, with a space.
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let value = if chars.get(i) == Some(&'"') {
                i += 1;
                let mut value = String::new();
                loop {
                    let Some(&c) = chars.get(i) else {
                        return Err(malformed());
                    };
                    i += 1;
                    match c {
                        '"' => break,
                        '\\' => {
                            let Some(&next) = chars.get(i) else {
                                return Err(malformed());
                            };
                            i += 1;
                            match next {
                                'n' => value.push('\n'),
                                't' => value.push('\t'),
                                'r' => value.push('\r'),
                                'u' => {
                                    let hex: String = chars.iter().skip(i).take(4).collect();
                                    let code =
                                        u32::from_str_radix(&hex, 16).map_err(|_| malformed())?;
                                    value.push(char::from_u32(code).ok_or_else(malformed)?);
                                    i += 4;
                                }
                                other => value.push(other),
                            }
                        }
                        other => value.push(other),
                    }
                }
                value
            } else {
                // A bare value such as 3, ExtResource("1") or ["a", "b"]: up to a space outside
                // brackets.
                let start = i;
                let mut depth = 0usize;
                let mut quoted = false;
                while i < chars.len() {
                    let c = chars[i];
                    if quoted {
                        if c == '\\' {
                            i += 1;
                        } else if c == '"' {
                            quoted = false;
                        }
                    } else if c == '"' {
                        quoted = true;
                    } else if matches!(c, '(' | '[' | '{') {
                        depth += 1;
                    } else if matches!(c, ')' | ']' | '}') {
                        depth = depth.saturating_sub(1);
                    } else if c.is_whitespace() && depth == 0 {
                        break;
                    }
                    i += 1;
                }
                chars[start..i.min(chars.len())].iter().collect()
            };
            attributes.push((key, value));
        }
        Ok(Self { tag, attributes })
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(path: &str, uid: Option<&str>) -> ScriptRef {
        ScriptRef {
            res_path: path.into(),
            uid: uid.map(str::to_string),
        }
    }

    #[test]
    fn a_new_scene_names_its_root_script_as_an_ext_resource() {
        assert_eq!(
            new_scene(
                "Shot",
                "Node",
                Some(&script("res://shot.gd", Some("uid://abc12")))
            ),
            "[gd_scene format=3]\n\n[ext_resource type=\"Script\" uid=\"uid://abc12\" path=\"res://shot.gd\" id=\"1_script\"]\n\n[node name=\"Shot\" type=\"Node\"]\nscript = ExtResource(\"1_script\")\n"
        );
        assert_eq!(
            new_scene("R", "Node2D", None),
            "[gd_scene format=3]\n\n[node name=\"R\" type=\"Node2D\"]\n"
        );
    }

    #[test]
    fn attaches_a_script_to_the_root_of_a_scene_without_resources() {
        let edit = set_node_script(
            "[gd_scene format=3]\n\n[node name=\"Root\" type=\"Node\"]\n",
            ".",
            Some(&script("res://a.gd", None)),
        )
        .expect("edit");
        assert!(edit.changed);
        assert_eq!(edit.node_type, "Node");
        assert_eq!(
            edit.text,
            "[gd_scene format=3]\n\n[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1_script\"]\n\n[node name=\"Root\" type=\"Node\"]\nscript = ExtResource(\"1_script\")\n"
        );
    }

    #[test]
    fn replaces_a_child_script_and_drops_the_unused_resource() {
        let text = "[gd_scene load_steps=3 format=3 uid=\"uid://s\"]\n\n[ext_resource type=\"Script\" path=\"res://old.gd\" id=\"1_old\"]\n[ext_resource type=\"Texture2D\" path=\"res://i.png\" id=\"2_tex\"]\n\n[node name=\"Root\" type=\"Node2D\"]\ntext = \"line\n[node name=\\\"Fake\\\"]\"\n\n[node name=\"Kid\" type=\"Sprite2D\" parent=\".\"]\nscript = ExtResource(\"1_old\")\ntexture = ExtResource(\"2_tex\")\n";
        let edit = set_node_script(text, "Kid", Some(&script("res://new.gd", None))).expect("edit");
        assert_eq!(
            edit.text,
            "[gd_scene load_steps=3 format=3 uid=\"uid://s\"]\n\n[ext_resource type=\"Script\" path=\"res://new.gd\" id=\"3_script\"]\n[ext_resource type=\"Texture2D\" path=\"res://i.png\" id=\"2_tex\"]\n\n[node name=\"Root\" type=\"Node2D\"]\ntext = \"line\n[node name=\\\"Fake\\\"]\"\n\n[node name=\"Kid\" type=\"Sprite2D\" parent=\".\"]\nscript = ExtResource(\"3_script\")\ntexture = ExtResource(\"2_tex\")\n"
        );
        // A line inside a string is not a node.
        assert!(set_node_script(text, "Fake", None).is_err());
    }

    /// The line of the replaced script's resource is rewritten where it stands, so nothing else
    /// in the file moves: whatever its line ends, and wherever the resource is listed.
    #[test]
    fn replacing_a_script_rewrites_its_resource_in_place() {
        let head = "[gd_scene load_steps=2 format=3]\n\n";
        let old = "[ext_resource type=\"Script\" path=\"res://old.gd\" id=\"1_old\"]\n";
        let texture = "[ext_resource type=\"Texture2D\" path=\"res://i.png\" id=\"2_tex\"]\n";
        let root = "\n[node name=\"Root\" type=\"Sprite2D\"]\nscript = ExtResource(\"1_old\")\n";
        let uses = "texture = ExtResource(\"2_tex\")\n";
        for (scene, id) in [
            (format!("{head}{old}{root}"), "2_script"),
            (format!("{head}{old}{texture}{root}{uses}"), "3_script"),
            (format!("{head}{texture}{old}{root}{uses}"), "3_script"),
        ] {
            for newline in ["\n", "\r\n"] {
                let text = scene.replace('\n', newline);
                let edit =
                    set_node_script(&text, ".", Some(&script("res://new.gd", None))).expect("edit");
                assert_eq!(
                    edit.text,
                    text.replace("res://old.gd", "res://new.gd")
                        .replace("1_old", id)
                );
            }
        }
    }

    #[test]
    fn a_scene_with_windows_line_ends_keeps_them() {
        let bare = "[gd_scene format=3]\r\n\r\n[node name=\"Root\" type=\"Node\"]\r\n";
        let attached = set_node_script(bare, ".", Some(&script("res://a.gd", None))).expect("edit");
        assert_eq!(
            attached.text,
            "[gd_scene format=3]\r\n\r\n[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1_script\"]\r\n\r\n[node name=\"Root\" type=\"Node\"]\r\nscript = ExtResource(\"1_script\")\r\n"
        );
        let detached = set_node_script(&attached.text, ".", None).expect("detach");
        assert_eq!(detached.text, bare);
    }

    /// Godot writes lists in section headers, and a space after `binds=`.
    #[test]
    fn a_header_with_lists_is_read() {
        let text = "[gd_scene format=3]\n\n[node name=\"Root\" type=\"Node\" groups=[\"a b\", \"c]\"]]\n\n[node name=\"Kid\" type=\"Node\" parent=\".\" groups=[\"a b\", \"d\"]]\n\n[connection signal=\"ready\" from=\".\" to=\"Kid\" method=\"_on\" binds= [1, {\"k\": \"v w\"}]]\n";
        let edit = set_node_script(text, "Kid", Some(&script("res://a.gd", None))).expect("edit");
        assert_eq!(edit.node_type, "Node");
        assert!(
            edit.text
                .contains("\"d\"]]\nscript = ExtResource(\"1_script\")\n"),
            "{}",
            edit.text
        );
    }

    #[test]
    fn a_node_on_an_unfinished_last_line_gets_a_script_line_of_its_own() {
        let text = "[gd_scene format=3]\n\n[node name=\"Root\" type=\"Node\"]";
        let edit = set_node_script(text, ".", Some(&script("res://a.gd", None))).expect("edit");
        assert!(
            edit.text.ends_with(
                "\n\n[node name=\"Root\" type=\"Node\"]\nscript = ExtResource(\"1_script\")\n"
            ),
            "{}",
            edit.text
        );
    }

    /// Two changes to the same bytes would write a damaged file, so they are refused.
    #[test]
    fn overlapping_changes_are_refused() {
        let change = |from: usize, to: usize, text: &str| (from, to, text.to_string());
        assert_eq!(
            apply_changes("abcdef", vec![change(4, 5, "X"), change(1, 1, "Y")]).as_deref(),
            Ok("aYbcdXf")
        );
        assert_eq!(
            apply_changes("abcdef", vec![change(1, 3, ""), change(3, 3, "Z")]).as_deref(),
            Ok("aZdef")
        );
        assert!(apply_changes("abcdef", vec![change(1, 4, ""), change(3, 3, "Z")]).is_err());
    }

    /// The changed text is read again before it is returned: a scene that lost a section, or
    /// whose node does not carry the wanted script, is never written.
    #[test]
    fn a_changed_scene_is_read_back() {
        let good = "[gd_scene format=3]\n\n[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1\"]\n\n[node name=\"Root\" type=\"Node\"]\nscript = ExtResource(\"1\")\n";
        assert_eq!(check_result(good, 3, ".", Some("res://a.gd")), Ok(()));
        assert!(check_result(good, 3, ".", Some("res://b.gd")).is_err());
        assert!(check_result(good, 3, ".", None).is_err());
        assert!(check_result(good, 4, ".", Some("res://a.gd")).is_err());
        let lost_bracket = good.replace("[ext_resource", "ext_resource");
        assert!(check_result(&lost_bracket, 2, ".", Some("res://a.gd")).is_err());
    }

    #[test]
    fn detaches_and_reuses_and_refuses() {
        let text = "[gd_scene load_steps=2 format=3]\n\n[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1\"]\n\n[node name=\"Root\" type=\"Node\"]\nscript = ExtResource(\"1\")\n\n[node name=\"Inst\" parent=\".\" instance=ExtResource(\"9\")]\n\n[node name=\"Deep\" parent=\"Inst\"]\nvisible = false\n";
        let same = set_node_script(text, ".", Some(&script("res://a.gd", None))).expect("same");
        assert!(!same.changed);
        assert_eq!(same.text, text);

        let detached = set_node_script(text, "./", None).expect("detach");
        assert_eq!(
            detached.text,
            "[gd_scene load_steps=1 format=3]\n\n[node name=\"Root\" type=\"Node\"]\n\n[node name=\"Inst\" parent=\".\" instance=ExtResource(\"9\")]\n\n[node name=\"Deep\" parent=\"Inst\"]\nvisible = false\n"
        );

        let instance = set_node_script(text, "Inst", Some(&script("res://a.gd", None)))
            .expect("instance root");
        assert_eq!(instance.node_type, "instance");
        assert!(
            instance
                .text
                .contains("instance=ExtResource(\"9\")]\nscript = ExtResource(\"1\")\n")
        );

        let deep = set_node_script(text, "Inst/Deep", None).expect_err("override");
        assert!(deep.contains("instanced scene"), "{deep}");
        let missing = set_node_script(text, "Nope", None).expect_err("missing");
        assert!(missing.contains("\"Inst/Deep\""), "{missing}");
        assert!(set_node_script("RSRC", ".", None).is_err());
    }

    #[test]
    fn reads_the_uid_file_next_to_a_script() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("a.gd");
        std::fs::write(&file, "extends Node\n").expect("script");
        assert_eq!(ScriptRef::of_file(&file, "res://a.gd").uid, None);
        std::fs::write(dir.path().join("a.gd.uid"), "uid://b7x2\n").expect("uid");
        assert_eq!(
            ScriptRef::of_file(&file, "res://a.gd").uid.as_deref(),
            Some("uid://b7x2")
        );
        std::fs::write(dir.path().join("a.gd.uid"), "uid://\"x\n").expect("bad uid");
        assert_eq!(ScriptRef::of_file(&file, "res://a.gd").uid, None);
    }
}
