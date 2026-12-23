//! Host-side tools that never need a running editor: script creation, run/launch validation.

mod common;

use common::{
    fake_godot, free_port, is_tool_error, project_dir, recording_godot, tool_text, wait_for_file,
};
use godot_mcp::bridge::BridgeClient;
use godot_mcp::cli_runner::{CliRunner, ExportMode};
use godot_mcp::protocol::ToolResult;
use godot_mcp::tools::ToolManager;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A manager whose working directory is `cwd`, with no editor and the given Godot binary.
fn manager_in(cwd: &Path, godot: PathBuf) -> Arc<ToolManager> {
    Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(cwd.to_path_buf()),
    )
}

/// Runs a tool from an empty working directory, so no project is found implicitly (the test
/// process itself runs in this repository, which has a project.godot of its own).
async fn call(tool: &str, args: Value) -> ToolResult {
    let cwd = tempfile::tempdir().expect("working dir");
    manager_in(
        cwd.path(),
        PathBuf::from("godot-binary-that-does-not-exist"),
    )
    .call_tool(tool, args)
    .await
}

/// Like `call`, with a stand-in engine that answers the class check of the authoring fallbacks.
async fn call_classified(tool: &str, args: Value) -> ToolResult {
    let cwd = tempfile::tempdir().expect("working dir");
    let engine = tempfile::tempdir().expect("engine dir");
    manager_in(cwd.path(), common::classifying_godot(engine.path()))
        .call_tool(tool, args)
        .await
}

fn text(result: &ToolResult) -> String {
    tool_text(&json!({"result": serde_json::to_value(result).expect("serialize result")}))
}

#[tokio::test]
async fn creates_a_script_from_a_res_path_inside_the_project() {
    let project = project_dir();
    let result = call(
        "godot_create_script",
        json!({"file_path": "res://scripts/player.gd", "extends_class": "Node2D",
               "class_name": "Player", "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    let written =
        std::fs::read_to_string(project.path().join("scripts/player.gd")).expect("script exists");
    assert!(written.contains("extends Node2D"));
    assert!(written.contains("class_name Player"));
}

#[tokio::test]
async fn refuses_to_overwrite_an_existing_file_unless_asked() {
    let project = project_dir();
    let target = project.path().join("keep.gd");
    std::fs::write(&target, "precious").expect("seed file");

    let refused = call(
        "godot_create_script",
        json!({"file_path": "res://keep.gd", "project_path": project.path()}),
    )
    .await;
    assert!(refused.is_error);
    assert!(text(&refused).contains("overwrite"), "{}", text(&refused));
    assert_eq!(std::fs::read_to_string(&target).expect("read"), "precious");

    let allowed = call(
        "godot_create_script",
        json!({"file_path": "res://keep.gd", "project_path": project.path(), "overwrite": true}),
    )
    .await;
    assert!(!allowed.is_error, "{}", text(&allowed));
    assert!(
        std::fs::read_to_string(&target)
            .expect("read")
            .starts_with("extends Node")
    );
}

/// A link the project carries (git stores links) whose target does not exist yet must not let
/// a write create that target outside the project.
#[cfg(unix)]
#[tokio::test]
async fn create_script_does_not_write_through_a_dangling_link_out_of_the_project() {
    let project = project_dir();
    let outside = tempfile::tempdir().expect("outside");
    let target = outside.path().join("evil.plist");
    std::fs::create_dir_all(project.path().join("scripts")).expect("mkdir");
    std::os::unix::fs::symlink(&target, project.path().join("scripts/x.gd")).expect("symlink");

    let refused = call(
        "godot_create_script",
        json!({"file_path": "res://scripts/x.gd", "project_path": project.path(), "overwrite": true}),
    )
    .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("outside the project"),
        "{}",
        text(&refused)
    );
    assert!(!target.exists(), "the file was created outside the project");
}

#[tokio::test]
async fn rejects_parent_directory_segments_but_not_double_dots_in_names() {
    let project = project_dir();

    let traversal = call(
        "godot_create_script",
        json!({"file_path": "res://a/../b.gd", "project_path": project.path()}),
    )
    .await;
    assert!(traversal.is_error);
    assert!(!project.path().join("b.gd").exists());

    let harmless = call(
        "godot_create_script",
        json!({"file_path": "res://my..file.gd", "project_path": project.path()}),
    )
    .await;
    assert!(!harmless.is_error, "{}", text(&harmless));
    assert!(project.path().join("my..file.gd").exists());
}

#[tokio::test]
async fn rejects_absolute_paths_outside_the_project() {
    let project = project_dir();
    let outside = tempfile::tempdir().expect("outside dir");
    let target = outside.path().join("escaped.gd");

    let result = call(
        "godot_create_script",
        json!({"file_path": target, "project_path": project.path()}),
    )
    .await;

    assert!(result.is_error);
    assert!(
        !target.exists(),
        "file must not be written outside the project"
    );
}

#[tokio::test]
async fn rejects_code_injection_through_identifiers() {
    let project = project_dir();

    let bad_class = call(
        "godot_create_script",
        json!({"file_path": "res://a.gd", "project_path": project.path(),
               "class_name": "Foo\nfunc _init() -> void:\n\tprint('x')"}),
    )
    .await;
    assert!(bad_class.is_error);
    assert!(!project.path().join("a.gd").exists());

    let bad_base = call(
        "godot_create_script",
        json!({"file_path": "res://b.gd", "project_path": project.path(),
               "extends_class": "Node\nvar injected := 1"}),
    )
    .await;
    assert!(bad_base.is_error);
    assert!(!project.path().join("b.gd").exists());
}

#[tokio::test]
async fn only_gd_files_can_be_created() {
    let project = project_dir();
    let result = call(
        "godot_create_script",
        json!({"file_path": "res://notes.txt", "project_path": project.path()}),
    )
    .await;
    assert!(result.is_error);
    assert!(!project.path().join("notes.txt").exists());
}

/// A fake editor with `project` open whose script tab for res://open.gd is in the given state.
async fn editor_with_open_tab(project: &Path, dirty: bool) -> common::MockBridge {
    use common::{MockBridge, Reply};
    let dir = project.to_string_lossy().replace('\\', "/");
    MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some("script_tab") => {
            let reload = command["params"]["reload"] == true;
            Reply::Ok(json!({
                "path": command["params"]["script_path"], "open": true, "dirty": dirty,
                "stale": !dirty && !reload, "reloaded": !dirty && reload
            }))
        }
        _ => Reply::Ok(json!({})),
    })
    .await
}

#[tokio::test]
async fn overwriting_a_script_open_with_unsaved_changes_is_refused() {
    let project = project_dir();
    write_script(project.path(), "open.gd", b"extends Node\n# mine\n");
    let bridge = editor_with_open_tab(project.path(), true).await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = Arc::clone(&manager)
        .call_tool(
            "godot_create_script",
            json!({"script_path": "res://open.gd", "overwrite": true}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("unsaved changes"),
        "{}",
        text(&result)
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("open.gd")).expect("file"),
        "extends Node\n# mine\n",
        "the file is untouched"
    );
}

#[tokio::test]
async fn overwriting_a_script_open_in_a_clean_tab_reloads_the_tab() {
    let project = project_dir();
    write_script(project.path(), "open.gd", b"extends Node\n# old\n");
    let bridge = editor_with_open_tab(project.path(), false).await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = Arc::clone(&manager)
        .call_tool(
            "godot_create_script",
            json!({"script_path": "res://open.gd", "overwrite": true}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("reloaded"), "{}", text(&result));
    let reloads: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "script_tab" && command["params"]["reload"] == true)
        .collect();
    assert_eq!(reloads.len(), 1, "{:?}", bridge.received());
    assert_eq!(reloads[0]["params"]["script_path"], "res://open.gd");
}

#[tokio::test]
async fn an_offline_editor_names_the_bridge_port_the_server_is_using() {
    let port = free_port();
    let tools = Arc::new(ToolManager::new(
        BridgeClient::with_port_origin(port, format!("port {port} from --debug-port")),
        CliRunner::new(PathBuf::from("godot-binary-that-does-not-exist")),
    ));
    let result = tools.call_tool("godot_get_project_info", json!({})).await;
    let message = text(&result);
    assert!(result.is_error, "{message}");
    assert!(message.contains(&port.to_string()), "{message}");
    assert!(message.contains("--debug-port"), "{message}");
    assert!(message.contains("godot_mcp/bridge_port"), "{message}");
    assert!(message.contains("must listen"), "{message}");
    assert!(!message.contains("default: 9333"), "{message}");
    assert!(!message.contains("Verify GODOT_DEBUG_PORT"), "{message}");
}

/// A manager in an empty working directory with `godot` as the engine and no language server.
fn checked_manager(cwd: &Path, godot: PathBuf) -> Arc<ToolManager> {
    Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(cwd.to_path_buf())
            .with_lsp_port(free_port()),
    )
}

#[tokio::test]
async fn creates_a_script_from_the_given_content_and_validates_it() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let content = "extends SceneTree\n\nfunc _init() -> void:\n\tquit()\n";
    let result = checked_manager(cwd.path(), quiet_godot(engine.path()))
        .call_tool(
            "godot_create_script",
            json!({"script_path": "res://tools/patch.gd", "content": content,
                   "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let shown = text(&result);
    assert!(shown.contains("from the given content"), "{shown}");
    assert!(shown.contains("No parse errors"), "{shown}");
    assert!(!shown.contains("extending 'Node'"), "{shown}");
    assert_eq!(
        std::fs::read_to_string(project.path().join("tools/patch.gd")).expect("script"),
        content
    );
}

#[tokio::test]
async fn content_that_does_not_validate_is_reported_as_an_error_and_kept() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    // The stand-in engine writes to stderr, which the headless check reads as a parse error.
    let result = checked_manager(cwd.path(), fake_godot(engine.path()))
        .call_tool(
            "godot_create_script",
            json!({"script_path": "res://broken.gd", "content": "extends Node\nfunc (\n",
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    let shown = text(&result);
    assert!(shown.contains("does not validate"), "{shown}");
    assert!(shown.contains("NOISE_ON_STDERR"), "{shown}");
    assert!(shown.contains("godot_edit_script"), "{shown}");
    assert_eq!(
        std::fs::read_to_string(project.path().join("broken.gd")).expect("script"),
        "extends Node\nfunc (\n"
    );
}

#[tokio::test]
async fn content_is_written_but_says_so_when_no_engine_can_check_it() {
    let project = project_dir();
    let cwd = tempfile::tempdir().expect("working dir");
    let result = checked_manager(
        cwd.path(),
        PathBuf::from("godot-binary-that-does-not-exist"),
    )
    .call_tool(
        "godot_create_script",
        json!({"script_path": "res://unchecked.gd", "content": "extends Node\n",
               "project_path": project.path()}),
    )
    .await;
    assert!(!result.is_error, "{}", text(&result));
    let shown = text(&result);
    assert!(shown.contains("not validated"), "{shown}");
    assert!(shown.contains("godot_validate_script"), "{shown}");
    assert!(project.path().join("unchecked.gd").exists());
}

#[tokio::test]
async fn content_and_header_parameters_are_not_mixed() {
    let project = project_dir();
    for header in [
        json!({"extends_class": "Node2D"}),
        json!({"class_name": "Patch"}),
    ] {
        let mut args = json!({"script_path": "res://mixed.gd", "content": "extends Node\n",
                              "project_path": project.path()});
        args.as_object_mut()
            .expect("object")
            .extend(header.as_object().expect("object").clone());
        let result = call("godot_create_script", args).await;
        assert!(result.is_error);
        assert!(
            text(&result).contains("either content or"),
            "{}",
            text(&result)
        );
        assert!(!project.path().join("mixed.gd").exists());
    }
}

#[tokio::test]
async fn both_names_of_the_script_path_are_refused_together() {
    let project = project_dir();
    let result = call(
        "godot_create_script",
        json!({"script_path": "res://one.gd", "file_path": "res://two.gd",
               "project_path": project.path()}),
    )
    .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("script_path or its older name file_path, not both"),
        "{}",
        text(&result)
    );
    assert!(!project.path().join("one.gd").exists());
    assert!(!project.path().join("two.gd").exists());
}

/// Both ways to give a new script `class_name name`: in the header and in the content.
fn scripts_named(name: &str) -> [Value; 2] {
    [
        json!({"class_name": name}),
        json!({"content": format!("extends Node\nclass_name {name}\n")}),
    ]
}

/// Creates res://new.gd with `form` in `project`, with `engine` as Godot.
async fn create_new(project: &Path, engine: PathBuf, form: &Value) -> ToolResult {
    let cwd = tempfile::tempdir().expect("working dir");
    let mut args = json!({"script_path": "res://new.gd", "project_path": project});
    args.as_object_mut()
        .expect("object")
        .extend(form.as_object().expect("object").clone());
    checked_manager(cwd.path(), engine)
        .call_tool("godot_create_script", args)
        .await
}

/// Godot refuses two scripts with one class_name, and which of them it refuses depends on the
/// order it reads them in: a new file could stop an existing script from loading.
#[tokio::test]
async fn a_script_is_not_written_with_the_class_name_of_another_script() {
    let project = project_dir();
    std::fs::create_dir(project.path().join("actors")).expect("actors");
    write_script(
        project.path(),
        "actors/player.gd",
        b"extends Node\nclass_name SimPlayer\n",
    );
    // Without a class cache the scripts themselves say which names are taken.
    assert!(cached_classes(project.path()).is_empty());
    for form in scripts_named("SimPlayer") {
        let result = create_new(project.path(), PathBuf::from("no-such-godot"), &form).await;
        let shown = text(&result);
        assert!(result.is_error, "{form}: {shown}");
        assert!(
            shown.contains("class_name SimPlayer is taken by res://actors/player.gd"),
            "{shown}"
        );
        assert!(!project.path().join("new.gd").exists(), "{form}");
    }

    // The script that has the name keeps it when it is written again.
    let same = call(
        "godot_create_script",
        json!({"script_path": "res://actors/player.gd", "class_name": "SimPlayer",
               "overwrite": true, "project_path": project.path()}),
    )
    .await;
    assert!(!same.is_error, "{}", text(&same));
}

/// A class of another language is known from the class cache only.
#[tokio::test]
async fn a_class_name_the_class_cache_lists_for_a_live_script_is_taken() {
    let project = project_dir();
    write_script(
        project.path(),
        "Lift.cs",
        b"public partial class Lift : Node {}\n",
    );
    std::fs::create_dir_all(project.path().join(".godot")).expect("cache dir");
    std::fs::write(
        project.path().join(".godot/global_script_class_cache.cfg"),
        "list=[{\n\"base\": &\"Node\",\n\"class\": &\"Lift\",\n\"icon\": \"\",\n\"is_abstract\": false,\n\"is_tool\": false,\n\"language\": &\"C#\",\n\"path\": \"res://Lift.cs\"\n}, {\n\"base\": &\"Node\",\n\"class\": &\"Gone\",\n\"icon\": \"\",\n\"is_abstract\": false,\n\"is_tool\": false,\n\"language\": &\"GDScript\",\n\"path\": \"res://gone.gd\"\n}]\n",
    )
    .expect("cache");
    let taken = create_new(
        project.path(),
        PathBuf::from("no-such-godot"),
        &json!({"class_name": "Lift"}),
    )
    .await;
    assert!(taken.is_error, "{}", text(&taken));
    assert!(text(&taken).contains("res://Lift.cs"), "{}", text(&taken));
    assert!(!project.path().join("new.gd").exists());

    // The script the cache lists for this name is gone, so the name is free.
    let free = create_new(
        project.path(),
        PathBuf::from("no-such-godot"),
        &json!({"class_name": "Gone"}),
    )
    .await;
    assert!(!free.is_error, "{}", text(&free));
    assert!(project.path().join("new.gd").exists());
}

#[tokio::test]
async fn a_script_is_not_written_with_the_name_of_an_engine_class() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    // A class that can be made, and one that cannot.
    for name in ["Node2D", "CanvasItem"] {
        for form in scripts_named(name) {
            let godot = common::classifying_godot(engine.path());
            let result = create_new(project.path(), godot, &form).await;
            let shown = text(&result);
            assert!(result.is_error, "{form}: {shown}");
            assert!(
                shown.contains(&format!("{name} is a class of the engine")),
                "{shown}"
            );
            assert!(!project.path().join("new.gd").exists(), "{form}");
        }
    }
}

#[tokio::test]
async fn a_script_is_not_written_for_a_base_class_nobody_has() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let create = |base: &'static str| {
        let godot = common::classifying_godot(engine.path());
        let root = project.path().to_path_buf();
        async move { create_new(&root, godot, &json!({"extends_class": base})).await }
    };
    let new = project.path().join("new.gd");

    let unknown = create("Node9D").await;
    let shown = text(&unknown);
    assert!(unknown.is_error, "{shown}");
    assert!(shown.contains("no class Node9D to extend"), "{shown}");
    assert!(!new.exists());

    // The project's own classes and its autoloads can be extended by name.
    let actor = "extends Node\nclass_name Actor\n";
    write_script(project.path(), "actor.gd", actor.as_bytes());
    godot_mcp::godot::class_cache::register(project.path(), "res://actor.gd", actor);
    write_script(project.path(), "game_state.gd", b"extends Node\n");
    std::fs::write(
        project.path().join("project.godot"),
        "config_version=5\n\n[autoload]\n\nGameState=\"*res://game_state.gd\"\n",
    )
    .expect("project settings");
    for known in ["CanvasItem", "Actor", "GameState"] {
        let made = create(known).await;
        assert!(!made.is_error, "{known}: {}", text(&made));
        std::fs::remove_file(&new).expect("remove the script");
    }

    // The engine is asked outside the project, so it cannot say what an extension of the project
    // adds: the check after writing does.
    std::fs::create_dir_all(project.path().join(".godot")).expect("cache dir");
    std::fs::write(
        project.path().join(".godot/extension_list.cfg"),
        "res://addons/tree/tree.gdextension\n",
    )
    .expect("extension list");
    let made = create("BehaviorTree").await;
    assert!(!made.is_error, "{}", text(&made));
}

#[tokio::test]
async fn a_script_made_from_a_header_is_validated_like_given_content() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let form = json!({"extends_class": "Node2D", "overwrite": true});

    let valid = create_new(project.path(), quiet_godot(engine.path()), &form).await;
    assert!(!valid.is_error, "{}", text(&valid));
    assert!(text(&valid).contains("No parse errors"), "{}", text(&valid));

    // The stand-in engine writes to stderr, which the headless check reads as a parse error.
    let invalid = create_new(project.path(), fake_godot(engine.path()), &form).await;
    let shown = text(&invalid);
    assert!(invalid.is_error, "{shown}");
    assert!(shown.contains("does not validate"), "{shown}");
    assert!(shown.contains("NOISE_ON_STDERR"), "{shown}");

    let unchecked = create_new(project.path(), PathBuf::from("no-such-godot"), &form).await;
    let shown = text(&unchecked);
    assert!(!unchecked.is_error, "{shown}");
    assert!(shown.contains("extending 'Node2D'"), "{shown}");
    assert!(shown.contains("not validated"), "{shown}");
}

/// Some clients write every number as a float: a limit given as 1.0 counts like 1.
#[tokio::test]
async fn a_limit_written_as_a_float_counts() {
    let project = project_dir();
    write_script(project.path(), "hang.gd", b"extends SceneTree\n");
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let result = checked_manager(cwd.path(), common::sleeping_godot(engine.path()))
        .call_tool(
            "godot_run_script",
            json!({"script": "hang.gd", "project_path": project.path(), "timeout_seconds": 1.0}),
        )
        .await;
    assert!(
        text(&result).contains("Timed out after 1s"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn an_unknown_argument_is_refused_with_its_name_and_the_accepted_ones() {
    let project = project_dir();
    let result = call(
        "godot_create_script",
        json!({"script_path": "res://patch.gd", "contents": "extends SceneTree\n",
               "project_path": project.path()}),
    )
    .await;
    assert!(result.is_error);
    let shown = text(&result);
    assert!(shown.contains("Unknown parameter 'contents'"), "{shown}");
    for accepted in [
        "'script_path'",
        "'file_path'",
        "'extends_class'",
        "'overwrite'",
    ] {
        assert!(shown.contains(accepted), "{accepted} missing: {shown}");
    }
    assert!(
        !project.path().join("patch.gd").exists(),
        "nothing may be written for a call that was refused"
    );
}

#[tokio::test]
async fn needs_a_project_when_the_editor_is_offline() {
    let result = call("godot_create_script", json!({"file_path": "res://a.gd"})).await;
    assert!(result.is_error);
    assert!(text(&result).contains("project_path"), "{}", text(&result));
}

#[tokio::test]
async fn rejects_a_project_path_without_project_godot() {
    let empty = tempfile::tempdir().expect("empty dir");
    let result = call(
        "godot_create_script",
        json!({"file_path": "res://a.gd", "project_path": empty.path()}),
    )
    .await;
    assert!(result.is_error);
    assert!(text(&result).contains("project.godot"), "{}", text(&result));
    assert!(!empty.path().join("a.gd").exists());
}

#[tokio::test]
async fn run_project_warns_when_an_imported_source_is_newer_than_its_cache() {
    let project = common::runnable_project_dir();
    let root = project.path();
    std::fs::create_dir_all(root.join("shaders")).unwrap();
    std::fs::create_dir_all(root.join(".godot/imported")).unwrap();
    let source = root.join("shaders/flow.glsl");
    let cache = root.join(".godot/imported/flow.glsl-abc.res");
    std::fs::write(&source, "void main() {}\n").unwrap();
    std::fs::write(&cache, "old").unwrap();
    std::fs::write(
        root.join("shaders/flow.glsl.import"),
        "path=\"res://.godot/imported/flow.glsl-abc.res\"\n",
    )
    .unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&cache)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let result = call(
        "godot_run_project",
        json!({"project_path": root, "mode": "process"}),
    )
    .await;
    let message = text(&result);
    assert!(result.is_error, "{message}");
    assert!(message.contains("res://shaders/flow.glsl"), "{message}");
    assert!(message.contains("godot_resave_resources"), "{message}");
    assert!(!message.contains("res://shaders/plain"), "{message}");
}

#[tokio::test]
async fn run_project_rejects_a_scene_that_looks_like_an_engine_option() {
    let project = project_dir();
    let result = call(
        "godot_run_project",
        json!({"project_path": project.path(), "scene": "--script"}),
    )
    .await;
    assert!(result.is_error);
    assert!(text(&result).contains("res://"), "{}", text(&result));
}

#[tokio::test]
async fn launch_editor_requires_a_godot_project_directory() {
    let empty = tempfile::tempdir().expect("empty dir");
    let result = call("godot_launch_editor", json!({"project_path": empty.path()})).await;
    assert!(result.is_error);
    assert!(text(&result).contains("project.godot"), "{}", text(&result));
}

#[tokio::test]
async fn validate_script_says_warnings_were_not_checked_when_no_language_server_listens() {
    let project = project_dir();
    write_script(
        project.path(),
        "seed.gd",
        b"extends Node\nfunc _ready() -> void:\n    var seed := 1\n",
    );
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let tools = Arc::new(
        ToolManager::new(
            BridgeClient::new(free_port()),
            CliRunner::new(quiet_godot(engine.path())),
        )
        .with_working_dir(cwd.path().to_path_buf())
        .with_lsp_port(free_port()),
    );
    let result = tools
        .call_tool(
            "godot_validate_script",
            json!({"script_path": "res://seed.gd", "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let shown = text(&result);
    assert!(
        shown.contains("No parse errors (headless check)"),
        "{shown}"
    );
    assert!(shown.contains("warnings were not checked"), "{shown}");
    assert!(shown.contains("godot_code_diagnostics"), "{shown}");
    assert!(!shown.contains("SHADOWED_GLOBAL_IDENTIFIER"), "{shown}");

    let tools = ToolManager::list_tools();
    let validate = tools
        .iter()
        .find(|tool| tool.name == "godot_validate_script")
        .expect("validate tool");
    assert!(validate.description.contains("godot_code_diagnostics"));
    assert!(validate.description.contains("warning"));
    let diagnostics = tools
        .iter()
        .find(|tool| tool.name == "godot_code_diagnostics")
        .expect("diagnostics tool");
    assert!(diagnostics.description.contains("godot_validate_script"));
    assert!(diagnostics.description.contains("warning"));
}

/// A Godot stand-in that prints `stderr` to its standard error and exits with `status`, as
/// `godot --headless --check-only` does when a script fails to load (0 on macOS, not on Linux).
#[cfg(unix)]
fn check_only_godot(dir: &Path, stderr: &str, status: u8) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let message = dir.join("stderr.txt");
    std::fs::write(&message, stderr).expect("stderr text");
    let path = dir.join("check_only_godot.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho 'Godot Engine v4.8.rc1.official - https://godotengine.org'\ncat '{}' >&2\nexit {status}\n",
            message.display()
        ),
    )
    .expect("check-only godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod check-only godot");
    path
}

/// Validates `res://run.gd` (which uses the autoload `Settings`) in a project that declares it,
/// with a Godot stand-in whose check prints `stderr` and no language server.
#[cfg(unix)]
async fn validate_with_autoload(stderr: &str, status: u8) -> godot_mcp::protocol::ToolResult {
    let project = project_dir();
    std::fs::write(
        project.path().join("project.godot"),
        "config_version=5\n\n[application]\n\nconfig/name=\"Test\"\n\n[autoload]\n\nSettings=\"*res://settings.gd\"\n",
    )
    .expect("project.godot");
    write_script(
        project.path(),
        "settings.gd",
        b"extends Node\nfunc get_value(key: String) -> int:\n\treturn 1\n",
    );
    write_script(
        project.path(),
        "run.gd",
        b"extends Node\nfunc _ready() -> void:\n\tprint(Settings.get_value(\"a\"))\n",
    );
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let tools = Arc::new(
        ToolManager::new(
            BridgeClient::new(free_port()),
            CliRunner::new(check_only_godot(engine.path(), stderr, status)),
        )
        .with_working_dir(cwd.path().to_path_buf())
        .with_lsp_port(free_port()),
    );
    tools
        .call_tool(
            "godot_validate_script",
            json!({"script_path": "res://run.gd", "project_path": project.path()}),
        )
        .await
}

/// `--check-only` does not load autoloads, so the compiler fails on a reference to one after the
/// analyzer accepted it. That is not an error in the script.
#[cfg(unix)]
#[tokio::test]
async fn validate_script_does_not_fail_a_script_for_using_an_autoload() {
    for status in [0, 1] {
        let result = validate_with_autoload(
            "SCRIPT ERROR: Compile Error: Identifier not found: Settings\n          at: GDScript::reload (res://run.gd:3)\nERROR: Failed to load script \"res://run.gd\" with error \"Compilation failed\".\n   at: load (modules/gdscript/gdscript_resource_format.cpp:50)\n",
            status,
        )
        .await;
        assert!(!result.is_error, "exit {status}: {}", text(&result));
        let shown = text(&result);
        assert!(
            shown.contains("No parse errors (headless check)"),
            "{shown}"
        );
        assert!(
            shown.contains("autoloads (Settings) were not compiled"),
            "{shown}"
        );
        assert!(shown.contains("godot_code_diagnostics"), "{shown}");
    }
}

/// A name the project does not declare as an autoload, or a parse error next to an autoload
/// reference, still fails the check.
#[cfg(unix)]
#[tokio::test]
async fn validate_script_still_fails_real_errors_in_a_script_using_an_autoload() {
    let unknown = validate_with_autoload(
        "SCRIPT ERROR: Compile Error: Identifier not found: Nope\n          at: GDScript::reload (res://run.gd:3)\nERROR: Failed to load script \"res://run.gd\" with error \"Compilation failed\".\n",
        1,
    )
    .await;
    assert!(unknown.is_error, "{}", text(&unknown));
    assert!(text(&unknown).contains("Nope"), "{}", text(&unknown));

    let parse = validate_with_autoload(
        "SCRIPT ERROR: Parse Error: Cannot assign a value of type \"String\" as \"int\".\n          at: GDScript::reload (res://run.gd:4)\nERROR: Failed to load script \"res://run.gd\" with error \"Parse error\".\n",
        1,
    )
    .await;
    assert!(parse.is_error, "{}", text(&parse));
    assert!(text(&parse).contains("Parse Error"), "{}", text(&parse));
}

/// A Godot stand-in that exits cleanly and prints nothing, so a headless check looks successful.
fn quiet_godot(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("quiet_godot.bat");
        std::fs::write(&path, "@echo off\r\nexit /b 0\r\n").expect("quiet godot");
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("quiet_godot.sh");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("quiet godot");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod quiet godot");
        path
    }
}

#[tokio::test]
async fn validate_script_reports_a_missing_file_without_spawning_godot() {
    let project = project_dir();
    let result = call(
        "godot_validate_script",
        json!({"script_path": "res://nope.gd", "project_path": project.path()}),
    )
    .await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(message.contains("not found"), "{message}");
    assert!(
        !message.contains("spawn") && !message.contains("syntax"),
        "{message}"
    );
}

/// Without project_path, a script outside the project the server works in is refused before
/// Godot is started, and a script inside it reaches Godot as its res:// path, never as the
/// string the caller wrote.
#[tokio::test]
async fn validate_script_checks_only_scripts_inside_the_project() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let outside = tempfile::tempdir().expect("outside");
    let stray = outside.path().join("stray.gd");
    std::fs::write(&stray, "extends Node\n").expect("stray script");
    std::fs::write(project.path().join("ok.gd"), "extends Node\n").expect("script");
    let (godot, record) = recording_godot(engine.path());
    let tools = Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(project.path().to_path_buf())
            .with_lsp_port(free_port()),
    );

    let refused = Arc::clone(&tools)
        .call_tool(
            "godot_validate_script",
            json!({"script_path": stray.to_string_lossy()}),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("outside the project"),
        "{}",
        text(&refused)
    );
    assert!(
        !record.exists(),
        "Godot was started for a script outside the project"
    );

    let inside = project.path().join(".").join("ok.gd");
    let checked = tools
        .call_tool(
            "godot_validate_script",
            json!({"script_path": inside.to_string_lossy()}),
        )
        .await;
    assert!(!checked.is_error, "{}", text(&checked));
    let args = wait_for_file(&record).await;
    let args: Vec<&str> = args.split_whitespace().collect();
    let script = args
        .iter()
        .position(|arg| *arg == "--script")
        .and_then(|at| args.get(at + 1))
        .expect("--script argument");
    assert_eq!(*script, "res://ok.gd", "{args:?}");
}

#[tokio::test]
async fn create_script_finds_the_project_from_the_working_directory() {
    let project = project_dir();
    let cwd = project.path().join("scripts");
    std::fs::create_dir_all(&cwd).expect("mkdir");
    let result = manager_in(&cwd, PathBuf::from("godot-binary-that-does-not-exist"))
        .call_tool("godot_create_script", json!({"file_path": "res://a.gd"}))
        .await;

    assert!(!result.is_error, "{}", text(&result));
    assert!(project.path().join("a.gd").is_file());
}

#[tokio::test]
async fn an_explicit_project_path_wins_over_the_working_directory() {
    let here = project_dir();
    let there = project_dir();
    let result = manager_in(
        here.path(),
        PathBuf::from("godot-binary-that-does-not-exist"),
    )
    .call_tool(
        "godot_create_script",
        json!({"file_path": "res://a.gd", "project_path": there.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    assert!(there.path().join("a.gd").is_file());
    assert!(!here.path().join("a.gd").exists());
}

#[tokio::test]
async fn launch_editor_uses_the_project_in_a_child_of_the_working_directory() {
    let root = tempfile::tempdir().expect("root");
    let app = root.path().join("app");
    std::fs::create_dir_all(&app).expect("mkdir");
    std::fs::write(app.join("project.godot"), "config_version=5\n").expect("project.godot");
    let godot = fake_godot(root.path());

    let result = manager_in(root.path(), godot)
        .call_tool("godot_launch_editor", json!({}))
        .await;

    assert!(!result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains(&app.to_string_lossy().replace('\\', "/")),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn launch_editor_does_not_open_a_second_editor_on_a_connected_project() {
    let project = project_dir();
    let elsewhere = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, record) = common::recording_godot(engine.path());
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = common::MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => common::Reply::Ok(json!({"project_dir": dir, "pid": 4242})),
        other => common::Reply::Err(format!("unexpected {other:?}")),
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(godot),
    ));

    let open = manager
        .clone()
        .call_tool(
            "godot_launch_editor",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(!open.is_error, "{}", text(&open));
    assert!(text(&open).contains("already open"), "{}", text(&open));
    assert!(text(&open).contains("4242"), "{}", text(&open));

    // An editor with another project does not stand in the way.
    let other = manager
        .call_tool(
            "godot_launch_editor",
            json!({"project_path": elsewhere.path()}),
        )
        .await;
    assert!(
        text(&other).contains("\"launched\": true"),
        "{}",
        text(&other)
    );
    let started = common::wait_for_file(&record).await;
    let name = |dir: &Path| dir.file_name().map(|n| n.to_string_lossy().into_owned());
    assert!(
        started.contains(&name(elsewhere.path()).unwrap_or_default()),
        "{started}"
    );
}

#[tokio::test]
async fn launch_editor_does_not_start_a_second_editor_while_the_first_one_starts() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let manager = manager_in(project.path(), common::sleeping_godot(engine.path()));

    let first = manager
        .clone()
        .call_tool("godot_launch_editor", json!({}))
        .await;
    assert!(!first.is_error, "{}", text(&first));
    let pid = launched_pid(&first);

    let second = manager.call_tool("godot_launch_editor", json!({})).await;
    assert!(!second.is_error, "{}", text(&second));
    assert!(text(&second).contains("already open"), "{}", text(&second));
    assert!(
        text(&second).contains(&pid.to_string()),
        "{}",
        text(&second)
    );
}

#[tokio::test]
async fn launch_editor_without_any_project_asks_for_project_path() {
    let result = call("godot_launch_editor", json!({})).await;
    assert!(result.is_error);
    assert!(text(&result).contains("project_path"), "{}", text(&result));
}

#[tokio::test]
async fn run_project_without_an_editor_runs_the_working_directory_project() {
    let project = common::runnable_project_dir();
    let godot = fake_godot(project.path());

    let result = manager_in(project.path(), godot)
        .call_tool("godot_run_project", json!({}))
        .await;

    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("Spawned"), "{}", text(&result));
}

#[tokio::test]
async fn run_project_without_an_editor_or_a_project_asks_for_project_path() {
    let result = call("godot_run_project", json!({})).await;
    assert!(result.is_error);
    assert!(text(&result).contains("project_path"), "{}", text(&result));
}

#[test]
fn launch_editor_schema_no_longer_requires_project_path() {
    let tools = ToolManager::list_tools();
    let launch = tools
        .iter()
        .find(|tool| tool.name == "godot_launch_editor")
        .expect("launch tool");
    assert!(
        launch.input_schema.get("required").is_none(),
        "{}",
        launch.input_schema
    );
}

#[test]
fn node_editing_tools_accept_make_editable() {
    let tools = ToolManager::list_tools();
    for name in [
        "godot_set_node_properties",
        "godot_add_node",
        "godot_attach_script",
        "godot_connect_signal",
        "godot_reparent_node",
        "godot_duplicate_node",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"));
        assert_eq!(
            tool.input_schema["properties"]["make_editable"]["type"], "boolean",
            "{name}: {}",
            tool.input_schema
        );
    }
}

#[test]
fn node_property_tools_describe_the_resource_step() {
    let tools = ToolManager::list_tools();
    let schema = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
    };
    let get = schema("godot_get_node_properties");
    assert_eq!(
        get.input_schema["properties"]["properties"]["items"]["type"], "string",
        "{}",
        get.input_schema
    );
    for name in ["godot_get_node_properties", "godot_set_node_properties"] {
        let tool = schema(name);
        let description = &tool.description;
        assert!(
            description.contains("material_override:shader_parameter/"),
            "{name}: {description}"
        );
    }
}

#[tokio::test]
async fn create_scene_without_an_editor_writes_a_scene_file() {
    let project = project_dir();
    let result = call_classified(
        "godot_create_scene",
        json!({
            "scene_path": "res://scenes/main.tscn",
            "root_type": "Node2D",
            "root_name": "Probe",
            "project_path": project.path(),
        }),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    let written = std::fs::read_to_string(project.path().join("scenes/main.tscn")).expect("scene");
    assert!(written.contains("type=\"Node2D\""), "{written}");
    assert!(written.contains("name=\"Probe\""), "{written}");
    assert!(written.starts_with("[gd_scene"), "{written}");
}

/// Writes a script and registers its class as the editor's scan would.
fn global_script(project: &Path, res_path: &str, text: &str, uid: Option<&str>) {
    let file = project.join(res_path.trim_start_matches("res://"));
    std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
    std::fs::write(&file, text).expect("script");
    if let Some(uid) = uid {
        std::fs::write(format!("{}.uid", file.display()), format!("{uid}\n")).expect("uid");
    }
    godot_mcp::godot::class_cache::register(project, res_path, text);
}

#[tokio::test]
async fn create_scene_without_an_editor_makes_a_root_of_a_global_class() {
    let project = project_dir();
    let root = project.path();
    global_script(
        root,
        "res://tools/store_shot.gd",
        "class_name StoreShot\nextends Node\n",
        Some("uid://c4storeshot"),
    );
    global_script(
        root,
        "res://tools/wide_shot.gd",
        "class_name WideShot\nextends StoreShot\n",
        None,
    );
    let made = call_classified(
        "godot_create_scene",
        json!({"scene_path": "res://tools/store_shot.tscn", "root_type": "StoreShot",
               "root_name": "Shot", "project_path": root}),
    )
    .await;
    assert!(!made.is_error, "{}", text(&made));
    assert!(
        text(&made).contains("res://tools/store_shot.gd"),
        "{}",
        text(&made)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("tools/store_shot.tscn")).expect("scene"),
        "[gd_scene format=3]\n\n[ext_resource type=\"Script\" uid=\"uid://c4storeshot\" path=\"res://tools/store_shot.gd\" id=\"1_script\"]\n\n[node name=\"Shot\" type=\"Node\"]\nscript = ExtResource(\"1_script\")\n"
    );

    // A class that extends another global class takes the native base at the end of the chain.
    let wide = call_classified(
        "godot_create_scene",
        json!({"scene_path": "res://wide.tscn", "root_type": "WideShot", "project_path": root}),
    )
    .await;
    assert!(!wide.is_error, "{}", text(&wide));
    let body = std::fs::read_to_string(root.join("wide.tscn")).expect("wide scene");
    assert!(
        body.contains("[node name=\"Root\" type=\"Node\"]"),
        "{body}"
    );
    assert!(
        body.contains(
            "[ext_resource type=\"Script\" path=\"res://tools/wide_shot.gd\" id=\"1_script\"]"
        ),
        "{body}"
    );
}

#[tokio::test]
async fn create_scene_without_an_editor_refuses_a_global_class_that_is_no_node() {
    let project = project_dir();
    let root = project.path();
    global_script(
        root,
        "res://data.gd",
        "class_name Data\nextends Resource\n",
        None,
    );
    global_script(
        root,
        "res://abs.gd",
        "@abstract\nclass_name Abs\nextends Node\n",
        None,
    );
    global_script(
        root,
        "res://gone.gd",
        "class_name Gone\nextends Node\n",
        None,
    );
    std::fs::remove_file(root.join("gone.gd")).expect("remove");
    for (class, expected) in [
        ("Data", "not a Node type"),
        ("Abs", "@abstract"),
        ("Gone", "not in the project"),
        ("Unknown", "lists no global class_name"),
    ] {
        let refused = call_classified(
            "godot_create_scene",
            json!({"scene_path": format!("res://{class}.tscn"), "root_type": class,
                   "project_path": root}),
        )
        .await;
        assert!(refused.is_error, "{class}: {}", text(&refused));
        assert!(
            text(&refused).contains(expected),
            "{class}: {}",
            text(&refused)
        );
        assert!(!root.join(format!("{class}.tscn")).exists(), "{class}");
    }
}

#[tokio::test]
async fn attach_script_without_an_editor_changes_the_scene_text() {
    let project = project_dir();
    let root = project.path();
    std::fs::write(root.join("shot.gd"), "extends Node2D\n").expect("script");
    std::fs::write(root.join("shot.gd.uid"), "uid://shot1\n").expect("uid");
    std::fs::write(
        root.join("main.tscn"),
        "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Node2D\"]\n\n[node name=\"Kid\" type=\"Node2D\" parent=\".\"]\n",
    )
    .expect("scene");
    let args = |node: &str, script: &str| {
        json!({"scene_path": "res://main.tscn", "node_path": node, "script_path": script,
               "project_path": root})
    };
    let attached = call("godot_attach_script", args(".", "res://shot.gd")).await;
    assert!(!attached.is_error, "{}", text(&attached));
    assert!(
        text(&attached).contains("\"changed\": true"),
        "{}",
        text(&attached)
    );
    let body = std::fs::read_to_string(root.join("main.tscn")).expect("scene");
    assert_eq!(
        body,
        "[gd_scene format=3]\n\n[ext_resource type=\"Script\" uid=\"uid://shot1\" path=\"res://shot.gd\" id=\"1_script\"]\n\n[node name=\"Main\" type=\"Node2D\"]\nscript = ExtResource(\"1_script\")\n\n[node name=\"Kid\" type=\"Node2D\" parent=\".\"]\n"
    );

    // The same script on a child reuses the resource; detaching the root keeps it for the child.
    let kid = call("godot_attach_script", args("Kid", "res://shot.gd")).await;
    assert!(!kid.is_error, "{}", text(&kid));
    let detached = call("godot_attach_script", args(".", "")).await;
    assert!(!detached.is_error, "{}", text(&detached));
    let body = std::fs::read_to_string(root.join("main.tscn")).expect("scene");
    assert_eq!(body.matches("[ext_resource").count(), 1, "{body}");
    assert_eq!(
        body.matches("script = ExtResource(\"1_script\")").count(),
        1,
        "{body}"
    );
    assert!(
        body.ends_with("parent=\".\"]\nscript = ExtResource(\"1_script\")\n"),
        "{body}"
    );

    for (bad, expected) in [
        (args("Nope", "res://shot.gd"), "no node at path"),
        (args(".", "res://missing.gd"), "does not exist"),
        (
            json!({"node_path": ".", "script_path": "res://shot.gd", "project_path": root}),
            "scene_path",
        ),
    ] {
        let before = std::fs::read_to_string(root.join("main.tscn")).expect("scene");
        let refused = call("godot_attach_script", bad).await;
        assert!(refused.is_error, "{}", text(&refused));
        assert!(text(&refused).contains(expected), "{}", text(&refused));
        assert_eq!(
            std::fs::read_to_string(root.join("main.tscn")).expect("scene"),
            before
        );
    }
}

/// A script runs only on a node of the class it extends, or of a class below it. Another one is
/// refused with both names, as the editor does it, and the scene file stays as it was.
#[tokio::test]
async fn attach_script_without_an_editor_refuses_a_script_that_does_not_fit_the_node() {
    let project = project_dir();
    let root = project.path();
    for (name, body) in [
        ("mover.gd", "class_name Mover\nextends Node2D\n"),
        ("by_path.gd", "extends \"res://mover.gd\"\n"),
        ("by_class.gd", "@icon(\"res://i.svg\")\nextends Mover\n"),
        ("any_item.gd", "extends CanvasItem\n"),
        ("data.gd", "extends Resource\n"),
        ("bare.gd", "var x: int = 1\n"),
        ("own_type.gd", "extends SomethingOfAnExtension\n"),
    ] {
        std::fs::write(root.join(name), body).expect("script");
    }
    std::fs::create_dir_all(root.join(".godot")).expect(".godot");
    std::fs::write(
        root.join(".godot/global_script_class_cache.cfg"),
        "list=[{\n\"base\": &\"Node2D\",\n\"class\": &\"Mover\",\n\"icon\": \"\",\n\"is_abstract\": false,\n\"is_tool\": false,\n\"language\": &\"GDScript\",\n\"path\": \"res://mover.gd\"\n}]\n",
    )
    .expect("class cache");
    let scene = root.join("main.tscn");
    let body = "[gd_scene format=3]\n\n[ext_resource type=\"PackedScene\" path=\"res://part.tscn\" id=\"1\"]\n\n[node name=\"Main\" type=\"Node2D\"]\n\n[node name=\"Panel\" type=\"Control\" parent=\".\"]\n\n[node name=\"Part\" parent=\".\" instance=ExtResource(\"1\")]\n";
    let cwd = tempfile::tempdir().expect("working dir");
    let engine = tempfile::tempdir().expect("engine dir");
    let manager = manager_in(cwd.path(), common::classifying_godot(engine.path()));
    let (manager, scene) = (&manager, &scene);
    let attach = |node: &'static str, script: &'static str| async move {
        std::fs::write(scene, body).expect("scene");
        manager
            .clone()
            .call_tool(
                "godot_attach_script",
                json!({"scene_path": "res://main.tscn", "node_path": node,
                       "script_path": format!("res://{script}"), "project_path": root}),
            )
            .await
    };
    for (node, script, base, class) in [
        ("Panel", "mover.gd", "Node2D", "Control"),
        ("Panel", "by_path.gd", "Node2D", "Control"),
        ("Panel", "by_class.gd", "Node2D", "Control"),
        (".", "data.gd", "Resource", "Node2D"),
        (".", "bare.gd", "RefCounted", "Node2D"),
    ] {
        let refused = attach(node, script).await;
        let said = text(&refused);
        assert!(refused.is_error, "{script} on {node}: {said}");
        for part in [script, base, class, "was not changed"] {
            assert!(said.contains(part), "{script} on {node}: {part}: {said}");
        }
        assert_eq!(std::fs::read_to_string(scene).expect("scene"), body);
    }
    // The class itself, a class above it, and what cannot be told are attached.
    for (node, script) in [
        (".", "mover.gd"),
        (".", "by_class.gd"),
        ("Panel", "any_item.gd"),
        (".", "own_type.gd"),
        ("Part", "mover.gd"),
    ] {
        let attached = attach(node, script).await;
        assert!(
            !attached.is_error,
            "{script} on {node}: {}",
            text(&attached)
        );
        assert_eq!(
            text(&attached).contains("script_unchecked"),
            node == "Part" || script == "own_type.gd",
            "{script} on {node}: {}",
            text(&attached)
        );
    }
}

/// A script that does not compile is attached, since its class cannot be compared, and the answer
/// says so with the engine's errors.
#[tokio::test]
#[ignore = "needs GODOT_PATH pointing at a Godot 4.5+ executable"]
async fn attaching_a_script_that_does_not_compile_reports_its_errors() {
    let godot = PathBuf::from(std::env::var("GODOT_PATH").expect("set GODOT_PATH"));
    let project = project_dir();
    let root = project.path();
    std::fs::write(root.join("project.godot"), "config_version=5\n").expect("project");
    std::fs::write(
        root.join("broken.gd"),
        "extends Node2D\n\nfunc go() -> void:\n\tvar x: int = \n",
    )
    .expect("script");
    std::fs::write(root.join("fine.gd"), "extends CanvasItem\n").expect("script");
    std::fs::write(root.join("body.gd"), "extends CharacterBody2D\n").expect("script");
    std::fs::write(
        root.join("main.tscn"),
        "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Sprite2D\"]\n",
    )
    .expect("scene");
    let manager = manager_in(root, godot);
    let manager = &manager;
    let attach = |script: &'static str| async move {
        manager
            .clone()
            .call_tool(
                "godot_attach_script",
                json!({"scene_path": "res://main.tscn", "script_path": script, "node_path": ".",
                       "project_path": root}),
            )
            .await
    };
    let refused = attach("res://body.gd").await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("CharacterBody2D") && text(&refused).contains("Sprite2D"),
        "{}",
        text(&refused)
    );
    let broken = attach("res://broken.gd").await;
    assert!(!broken.is_error, "{}", text(&broken));
    assert!(
        text(&broken).contains("\"script_problem\"") && text(&broken).contains("broken.gd:4"),
        "{}",
        text(&broken)
    );
    let fine = attach("res://fine.gd").await;
    assert!(!fine.is_error, "{}", text(&fine));
    assert!(!text(&fine).contains("script_problem"), "{}", text(&fine));
}

/// Attaching another script replaces the first one's resource line; the scene stays whole.
#[tokio::test]
async fn replacing_an_attached_script_without_an_editor_keeps_the_scene_whole() {
    let project = project_dir();
    let root = project.path();
    let scene = root.join("main.tscn");
    for name in ["first.gd", "second.gd"] {
        std::fs::write(root.join(name), "extends Node2D\n").expect("script");
    }
    let bare = "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Node2D\"]\n";
    std::fs::write(&scene, bare).expect("scene");
    for script in ["res://first.gd", "res://second.gd"] {
        let attached = call(
            "godot_attach_script",
            json!({"scene_path": "res://main.tscn", "node_path": ".", "script_path": script,
                   "project_path": root}),
        )
        .await;
        assert!(!attached.is_error, "{}", text(&attached));
    }
    assert_eq!(
        std::fs::read_to_string(&scene).expect("scene"),
        "[gd_scene format=3]\n\n[ext_resource type=\"Script\" path=\"res://second.gd\" id=\"2_script\"]\n\n[node name=\"Main\" type=\"Node2D\"]\nscript = ExtResource(\"2_script\")\n"
    );
    let detached = call(
        "godot_attach_script",
        json!({"scene_path": "res://main.tscn", "node_path": ".", "script_path": "",
               "project_path": root}),
    )
    .await;
    assert!(!detached.is_error, "{}", text(&detached));
    assert_eq!(std::fs::read_to_string(&scene).expect("scene"), bare);
}

#[tokio::test]
async fn create_resource_without_an_editor_never_replaces_a_file() {
    let project = project_dir();
    let args = |class: &str| {
        json!({
            "resource_path": "res://made.tres",
            "class_name": class,
            "project_path": project.path(),
        })
    };
    let first = call_classified("godot_create_resource", args("Curve")).await;
    assert!(!first.is_error, "{}", text(&first));
    let written = std::fs::read_to_string(project.path().join("made.tres")).expect("resource");
    let (header, rest) = written.split_once('\n').expect("header line");
    let uid = header
        .strip_prefix("[gd_resource type=\"Curve\" format=3 uid=\"")
        .and_then(|tail| tail.strip_suffix("\"]"))
        .unwrap_or_else(|| panic!("no uid in the header the editor writes: {written}"));
    assert!(
        uid.starts_with("uid://") && uid.len() > "uid://".len(),
        "{written}"
    );
    assert_eq!(
        rest, "\n[resource]\n",
        "Godot's text loader needs the [resource] section"
    );
    assert!(text(&first).contains(uid), "{}", text(&first));
    assert!(
        text(&first).contains("Godot loads it"),
        "the answer does not say the file was checked: {}",
        text(&first)
    );

    let second = call_classified("godot_create_resource", args("Gradient")).await;
    assert!(second.is_error, "{}", text(&second));
    assert!(
        text(&second).contains("already exists"),
        "{}",
        text(&second)
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("made.tres")).expect("resource again"),
        written,
        "the second call replaced the file"
    );
}

/// The engine is asked for its classes once: later scenes and resources are checked against the
/// answer it gave, until the executable at that path changes.
#[tokio::test]
async fn class_checks_ask_the_engine_once_per_executable() {
    let project = project_dir();
    let cwd = tempfile::tempdir().expect("working dir");
    let engine = tempfile::tempdir().expect("engine dir");
    let godot = common::classifying_godot(engine.path());
    let manager = manager_in(cwd.path(), godot.clone());
    let scene = |name: &str, root: &str| {
        json!({"scene_path": format!("res://{name}.tscn"), "root_type": root,
               "project_path": project.path()})
    };
    let resource = |name: &str, class: &str| {
        json!({"resource_path": format!("res://{name}.tres"), "class_name": class,
               "project_path": project.path()})
    };
    for (tool, args) in [
        ("godot_create_scene", scene("a", "Node2D")),
        ("godot_create_scene", scene("b", "Control")),
        ("godot_create_resource", resource("c", "Curve")),
        ("godot_create_resource", resource("d", "Gradient")),
    ] {
        let result = manager.clone().call_tool(tool, args).await;
        assert!(!result.is_error, "{tool}: {}", text(&result));
    }
    let refused = Arc::clone(&manager)
        .call_tool("godot_create_scene", scene("e", "Curve"))
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("not a Node type"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        common::stand_in_count(engine.path(), "class_lists.txt"),
        1,
        "every class check started the engine again"
    );

    // Another build at the same path: its classes may differ, so it is asked again.
    let mut script = std::fs::read(&godot).expect("read stand-in");
    script.extend_from_slice(b"\n");
    std::fs::write(&godot, script).expect("rewrite stand-in");
    let result = Arc::clone(&manager)
        .call_tool("godot_create_scene", scene("f", "Node3D"))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        common::stand_in_count(engine.path(), "class_lists.txt"),
        2,
        "a changed executable was not asked for its classes"
    );
}

/// The headless version answer is kept for the executable it came from.
#[tokio::test]
async fn version_is_asked_once_per_executable() {
    let cwd = tempfile::tempdir().expect("working dir");
    let engine = tempfile::tempdir().expect("engine dir");
    let godot = common::classifying_godot(engine.path());
    let manager = manager_in(cwd.path(), godot.clone());
    for _ in 0..2 {
        let result = manager
            .clone()
            .call_tool("godot_get_version", json!({}))
            .await;
        assert!(!result.is_error, "{}", text(&result));
        assert!(
            text(&result).contains("4.8.beta1.stand-in"),
            "{}",
            text(&result)
        );
    }
    assert_eq!(common::stand_in_count(engine.path(), "versions.txt"), 1);

    let mut script = std::fs::read(&godot).expect("read stand-in");
    script.extend_from_slice(b"\n");
    std::fs::write(&godot, script).expect("rewrite stand-in");
    let result = manager
        .clone()
        .call_tool("godot_get_version", json!({}))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        common::stand_in_count(engine.path(), "versions.txt"),
        2,
        "a changed executable was not asked for its version"
    );
}

/// When the headless load check says Godot cannot read the resource it just wrote, the call
/// is an error with Godot's message, and the file it made is gone again.
#[cfg(unix)]
#[tokio::test]
async fn create_resource_without_an_editor_removes_a_file_godot_cannot_load() {
    use std::os::unix::fs::PermissionsExt;
    let project = project_dir();
    let cwd = tempfile::tempdir().expect("working dir");
    let engine = tempfile::tempdir().expect("engine dir");
    let godot = engine.path().join("refusing_godot.sh");
    std::fs::write(
        &godot,
        "#!/bin/sh
for last; do :; done
case \"$last\" in
  res://*) echo 'made.tres:2 - Parse Error: Unexpected end of file' >&2
           echo 'GODOT_MCP_RESOURCE={\"loaded\":false,\"class\":\"\"}' ;;
  *) echo 'GODOT_MCP_CLASSES={\"scene\":[],\"resource\":[\"Curve\"],\"other\":[],\"parents\":{}}' ;;
esac
",
    )
    .expect("write fake godot");
    std::fs::set_permissions(&godot, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_create_resource",
            json!({"resource_path": "res://made.tres", "class_name": "Curve",
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("Unexpected end of file"),
        "Godot's message is missing: {}",
        text(&result)
    );
    assert!(
        !project.path().join("made.tres").exists(),
        "the file Godot cannot load was left behind"
    );
}

/// Without an editor a resource of a script class is written from the class cache, naming the
/// script by its uid, and it says that Godot did not load it.
#[tokio::test]
async fn create_resource_without_an_editor_writes_a_script_class_from_the_cache() {
    let project = project_dir();
    let root = project.path();
    std::fs::create_dir_all(root.join(".godot")).expect("mkdir");
    let entry = |class: &str, base: &str, path: &str, is_abstract: bool| {
        format!(
            "{{\n\"base\": &\"{base}\",\n\"class\": &\"{class}\",\n\"icon\": \"\",\n\"is_abstract\": {is_abstract},\n\"is_tool\": false,\n\"language\": &\"GDScript\",\n\"path\": \"{path}\"\n}}"
        )
    };
    std::fs::write(
        root.join(".godot/global_script_class_cache.cfg"),
        format!(
            "list=[{}, {}, {}, {}, {}]\n",
            entry("Item", "Resource", "res://item.gd", false),
            entry("Blade", "Item", "res://blade.gd", false),
            entry("BaseItem", "Resource", "res://base.gd", true),
            entry("Actor", "Node", "res://actor.gd", false),
            entry("Gone", "Resource", "res://gone.gd", false),
        ),
    )
    .expect("class cache");
    for name in ["item", "blade", "base", "actor"] {
        std::fs::write(root.join(format!("{name}.gd")), "extends Resource\n").expect("script");
    }
    std::fs::write(root.join("blade.gd.uid"), "uid://blade1\n").expect("uid");
    let create = |class: &'static str| {
        call_classified(
            "godot_create_resource",
            json!({"resource_path": "res://made.tres", "class_name": class, "project_path": root}),
        )
    };
    for (class, needle) in [
        ("BaseItem", "@abstract"),
        ("Actor", "not a Resource"),
        ("Gone", "not in the project"),
        ("Texture2D", "ImageTexture"),
        ("Nope", "Unknown resource class"),
    ] {
        let refused = create(class).await;
        assert!(refused.is_error, "{class}: {}", text(&refused));
        assert!(
            text(&refused).contains(needle),
            "{class}: {}",
            text(&refused)
        );
        assert!(!root.join("made.tres").exists(), "{class}");
    }
    let made = script_answer(&create("Blade").await);
    assert_eq!(made["class_name"], "Blade", "{made}");
    assert_eq!(made["script"], "res://blade.gd", "{made}");
    assert_eq!(made["verified"], false, "{made}");
    let uid = made["uid"].as_str().expect("uid");
    assert_eq!(
        std::fs::read_to_string(root.join("made.tres")).expect("made"),
        format!(
            "[gd_resource type=\"Resource\" script_class=\"Blade\" format=3 uid=\"{uid}\"]\n\n[ext_resource type=\"Script\" uid=\"uid://blade1\" path=\"res://blade.gd\" id=\"1_script\"]\n\n[resource]\nscript = ExtResource(\"1_script\")\n"
        )
    );
}

/// godot_set_resource_properties refuses a path that is not a resource file, an empty change and
/// a missing file before any engine is started.
#[tokio::test]
async fn set_resource_properties_refuses_before_starting_godot() {
    let project = project_dir();
    std::fs::write(project.path().join("icon.png"), b"not really").expect("png");
    for (path, properties, needle) in [
        ("res://icon.png", json!({"a": 1}), ".tres or .res"),
        ("res://water.tres", json!({}), "non-empty object"),
        ("res://missing.tres", json!({"roughness": 0.5}), "not found"),
        ("res://../outside.tres", json!({"roughness": 0.5}), ""),
    ] {
        let result = call(
            "godot_set_resource_properties",
            json!({"resource_path": path, "properties": properties, "project_path": project.path()}),
        )
        .await;
        assert!(result.is_error, "{path}: {}", text(&result));
        assert!(text(&result).contains(needle), "{path}: {}", text(&result));
        assert!(
            !text(&result).contains("Godot executable"),
            "{path}: the engine was started: {}",
            text(&result)
        );
    }
}

#[tokio::test]
async fn project_setting_without_an_editor_cannot_add_lines_to_project_godot() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(
        &project_file,
        "config_version=5\n\n[application]\n\nconfig/name=\"Old\"\nrun/max_fps=30\nrun/low=true\n",
    )
    .expect("project.godot");
    let set = |key: &str, value: Value| {
        call(
            "godot_set_project_setting",
            json!({"key": key, "value": value, "project_path": project.path()}),
        )
    };

    // A value with quotes, a backslash and line breaks stays one value on one line.
    let sneaky = "x\"\n[autoload]\nEvil=\"*res://evil.gd\"\\\n";
    let stored = set("application/config/name", json!(sneaky)).await;
    assert!(!stored.is_error, "{}", text(&stored));
    let after = std::fs::read_to_string(&project_file).expect("project.godot");
    assert!(
        after.lines().all(|line| line.trim() != "[autoload]") && !after.contains("\nEvil="),
        "a value added lines to project.godot:\n{after}"
    );
    assert!(
        after.contains(r#"config/name="x\"\n[autoload]\nEvil=\"*res://evil.gd\"\\\n""#),
        "{after}"
    );

    // A key that is not a plain path of letters, digits and _ / . - is refused and changes nothing.
    for bad_key in [
        "application/x]\n[autoload",
        "application/a=b",
        "application/two words",
        "noslash",
        "/leading",
        "trailing/",
        "double//slash",
    ] {
        let refused = set(bad_key, json!("v")).await;
        assert!(refused.is_error, "key {bad_key:?}: {}", text(&refused));
    }

    // A value of another type than the setting has is refused too; the right type is stored.
    for (key, value) in [
        ("application/config/name", json!(5)),
        ("application/run/max_fps", json!("fast")),
        ("application/run/max_fps", json!(2.5)),
        ("application/run/low", json!(1)),
    ] {
        let refused = set(key, value.clone()).await;
        assert!(refused.is_error, "{key} = {value}: {}", text(&refused));
        assert!(text(&refused).contains("expects"), "{}", text(&refused));
    }
    let structure = set("application/config/name", json!({"a": 1})).await;
    assert!(structure.is_error, "{}", text(&structure));
    assert!(
        text(&structure).contains("expects a string"),
        "{}",
        text(&structure)
    );
    let unchanged = std::fs::read_to_string(&project_file).expect("project.godot");
    assert_eq!(unchanged, after, "a refused call changed project.godot");

    let fps = set("application/run/max_fps", json!(60)).await;
    assert!(!fps.is_error, "{}", text(&fps));
    let low = set("application/run/low", json!(false)).await;
    assert!(!low.is_error, "{}", text(&low));
    // A setting the engine does not define keeps the type of the value.
    let engine = tempfile::tempdir().expect("engine dir");
    let (unknown, _) = common::setting_godot(engine.path(), "{}");
    let added = set_with_engine(
        unknown,
        json!({"key": "custom/new/ratio", "value": 0.5, "project_path": project.path()}),
    )
    .await;
    assert!(!added.is_error, "{}", text(&added));
    let end = std::fs::read_to_string(&project_file).expect("project.godot");
    assert!(
        end.contains("run/max_fps=60\n") && end.contains("run/low=false\n"),
        "{end}"
    );
    assert!(
        end.contains("[custom]") && end.contains("new/ratio=0.5\n"),
        "{end}"
    );
}

/// Calls `godot_set_project_setting` with no editor and the given Godot executable.
async fn set_with_engine(godot: PathBuf, args: Value) -> ToolResult {
    let cwd = tempfile::tempdir().expect("working dir");
    manager_in(cwd.path(), godot)
        .call_tool("godot_set_project_setting", args)
        .await
}

const FROG_PROJECT: &str = "config_version=5\n\n[application]\n\nconfig/name=\"Frog\"\nrun/main_scene=\"res://main.tscn\"\n\n[display]\n\nwindow/stretch/mode=\"viewport\"\n";

#[tokio::test]
async fn project_setting_without_an_editor_stores_the_engine_type() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, request) = common::setting_godot(
        engine.path(),
        r#"{"type":"Color","text":"Color(0.0627451, 0.16862746, 0.21960784, 1)"}"#,
    );

    let result = set_with_engine(
        godot,
        json!({"key": "application/boot_splash/bg_color", "value": "#102b38",
               "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    // The engine is asked about the setting itself: nothing is stored for it yet.
    let asked: Value =
        serde_json::from_str(&std::fs::read_to_string(&request).expect("request")).expect("json");
    assert_eq!(
        asked,
        json!({"key": "application/boot_splash/bg_color", "value": "#102b38"})
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT.replace(
            "run/main_scene=\"res://main.tscn\"\n",
            "run/main_scene=\"res://main.tscn\"\nboot_splash/bg_color=Color(0.0627451, 0.16862746, 0.21960784, 1)\n",
        )
    );
}

// `JSON.stringify` leaves a control character other than `\b \t \n \f \r` raw inside a string,
// so the engine's answer about a text holding one is not strict JSON and must still be read.
// The stand-in is a shell script: a raw control character does not pass through a batch file.
#[cfg(unix)]
#[tokio::test]
async fn project_setting_without_an_editor_reads_an_answer_with_a_raw_control_character() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = common::setting_godot(
        engine.path(),
        "{\"type\":\"String\",\"text\":\"\\\"bell\u{7}\\\"\"}",
    );

    let result = set_with_engine(
        godot,
        json!({"key": "application/config/description", "value": "bell\u{7}",
               "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT.replace(
            "run/main_scene=\"res://main.tscn\"\n",
            "run/main_scene=\"res://main.tscn\"\nconfig/description=\"bell\\u0007\"\n",
        )
    );
}

#[tokio::test]
async fn project_setting_without_an_editor_asks_about_a_stored_structured_value() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let before = "config_version=5\n\n[application]\n\nboot_splash/bg_color=Color(0, 0, 0, 1)\n";
    std::fs::write(&project_file, before).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, request) = common::setting_godot(
        engine.path(),
        r#"{"type":"Color","text":"Color(1, 1, 1, 1)"}"#,
    );

    let result = set_with_engine(
        godot,
        json!({"key": "application/boot_splash/bg_color", "value": "white",
               "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    let asked: Value =
        serde_json::from_str(&std::fs::read_to_string(&request).expect("request")).expect("json");
    assert_eq!(asked["stored"], "Color(0, 0, 0, 1)", "{asked}");
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        "config_version=5\n\n[application]\n\nboot_splash/bg_color=Color(1, 1, 1, 1)\n"
    );
}

#[tokio::test]
async fn project_setting_without_an_editor_refuses_a_value_of_another_type() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let set = |answer: &str, key: &str, value: Value| {
        let (godot, _) = common::setting_godot(engine.path(), answer);
        set_with_engine(
            godot,
            json!({"key": key, "value": value, "project_path": project.path()}),
        )
    };

    let color = set(
        r#"{"type":"Color"}"#,
        "application/boot_splash/bg_color",
        json!("not a colour"),
    )
    .await;
    assert!(color.is_error, "{}", text(&color));
    assert!(text(&color).contains("expects a Color"), "{}", text(&color));
    for unfit in [
        json!("wide"),
        json!("9223372036854775808"),
        json!(1280.5),
        json!(1e20),
        json!(true),
    ] {
        let width = set(
            r#"{"type":"int"}"#,
            "display/window/size/viewport_width",
            unfit.clone(),
        )
        .await;
        assert!(width.is_error, "{unfit}: {}", text(&width));
        assert!(text(&width).contains("expects a int"), "{}", text(&width));
        assert!(
            text(&width).contains("9223372036854775807"),
            "{}",
            text(&width)
        );
    }
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT,
        "a refused value changed project.godot"
    );

    // An int stays an int, also when it comes as 1280.0 or as a string of digits.
    for (whole, digits) in [(json!(1280.0), "1280"), (json!("0720"), "720")] {
        let stored = set(
            r#"{"type":"int"}"#,
            "display/window/size/viewport_width",
            whole,
        )
        .await;
        assert!(!stored.is_error, "{}", text(&stored));
        let text_after = std::fs::read_to_string(&project_file).expect("project.godot");
        assert!(
            text_after.ends_with(&format!(
                "window/stretch/mode=\"viewport\"\nwindow/size/viewport_width={digits}\n"
            )),
            "{text_after}"
        );
    }
}

#[tokio::test]
async fn project_setting_without_an_editor_stores_an_object_as_a_dictionary() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, request) = common::setting_godot(
        engine.path(),
        r#"{"type":"Dictionary","text":"{\"detect_3d/compress_to\": 0}"}"#,
    );

    let result = set_with_engine(
        godot,
        json!({"key": "importer_defaults/texture", "value": {"detect_3d/compress_to": 0},
               "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    // The object reaches the engine as it is, for the engine to convert.
    let asked: Value =
        serde_json::from_str(&std::fs::read_to_string(&request).expect("request")).expect("json");
    assert_eq!(
        asked,
        json!({"key": "importer_defaults/texture", "value": {"detect_3d/compress_to": 0}})
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        format!(
            "{FROG_PROJECT}\n[importer_defaults]\n\ntexture={{\"detect_3d/compress_to\": 0}}\n"
        )
    );
}

#[tokio::test]
async fn project_setting_without_an_editor_replaces_a_value_written_over_several_lines() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    // As Godot writes a Dictionary; the lines inside it are part of the value.
    let before = "config_version=5\n\n[importer_defaults]\n\ntexture={\n\"detect_3d/compress_to\": 1,\n\"[autoload]\": \"x\"\n}\n\n[input]\n\nui_accept={\n\"deadzone\": 0.5\n}\n";
    std::fs::write(&project_file, before).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, request) = common::setting_godot(
        engine.path(),
        r#"{"type":"Dictionary","text":"{\"detect_3d/compress_to\": 0}"}"#,
    );

    let result = set_with_engine(
        godot,
        json!({"key": "importer_defaults/texture", "value": {"detect_3d/compress_to": 0},
               "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    let asked: Value =
        serde_json::from_str(&std::fs::read_to_string(&request).expect("request")).expect("json");
    assert_eq!(
        asked["stored"], "{\n\"detect_3d/compress_to\": 1,\n\"[autoload]\": \"x\"\n}",
        "{asked}"
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        "config_version=5\n\n[importer_defaults]\n\ntexture={\"detect_3d/compress_to\": 0}\n\n[input]\n\nui_accept={\n\"deadzone\": 0.5\n}\n"
    );
    let read = call(
        "godot_get_project_settings",
        json!({"prefix": "input/", "project_path": project.path()}),
    )
    .await;
    let settings: Value = serde_json::from_str(&text(&read)).expect("settings json");
    assert_eq!(
        settings["settings"],
        json!({"input/ui_accept": "{\n\"deadzone\": 0.5\n}"}),
        "{settings}"
    );
}

#[tokio::test]
async fn project_setting_without_an_editor_or_engine_changes_nothing() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");

    let result = call(
        "godot_set_project_setting",
        json!({"key": "application/boot_splash/bg_color", "value": "#102b38",
               "project_path": project.path()}),
    )
    .await;

    assert!(result.is_error, "{}", text(&result));
    assert!(text(&result).contains("GODOT_PATH"), "{}", text(&result));
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT
    );
}

/// The real engine's answers for settings it defines, with the Godot build of the line.
#[tokio::test]
#[ignore = "needs GODOT_PATH pointing at a Godot 4.5+ executable"]
async fn project_setting_without_an_editor_converts_with_the_real_engine() {
    let godot = PathBuf::from(std::env::var("GODOT_PATH").expect("set GODOT_PATH"));
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    for (key, value) in [
        ("application/boot_splash/bg_color", json!("#102b38")),
        ("display/window/size/viewport_width", json!("1280")),
        ("display/window/size/viewport_height.mobile", json!(720.0)),
        ("physics/2d/default_gravity_vector", json!("Vector2(0, 2)")),
        ("custom/tuning/speed", json!(2.5)),
    ] {
        let result = set_with_engine(
            godot.clone(),
            json!({"key": key, "value": value, "project_path": project.path()}),
        )
        .await;
        assert!(!result.is_error, "{key}: {}", text(&result));
    }
    for (key, value) in [
        ("application/boot_splash/bg_color", json!("#zzzzzz")),
        ("application/boot_splash/bg_color", json!(3)),
        ("display/window/size/viewport_width", json!("wide")),
        ("physics/2d/default_gravity_vector", json!("Object(Node)")),
        (
            "physics/2d/default_gravity_vector",
            json!("Vector3(0, 2, 1)"),
        ),
        ("physics/2d/default_gravity_vector", json!(2)),
        ("display/window/size/viewport_width", json!(1280.5)),
        ("display/window/size/viewport_width", json!(1e20)),
        ("application/config/features", json!([4.8, "Mobile"])),
    ] {
        let result = set_with_engine(
            godot.clone(),
            json!({"key": key, "value": value, "project_path": project.path()}),
        )
        .await;
        assert!(result.is_error, "{key} = {value}: {}", text(&result));
    }
    let written = std::fs::read_to_string(&project_file).expect("project.godot");
    for line in [
        "\nboot_splash/bg_color=Color(0.0627451, 0.16862746, 0.21960784, 1)\n",
        "\nwindow/size/viewport_width=1280\n",
        "\nwindow/size/viewport_height.mobile=720\n",
        "\n2d/default_gravity_vector=Vector2(0, 2)\n",
        "\n[custom]\n\ntuning/speed=2.5\n",
    ] {
        assert!(written.contains(line), "{line:?} missing from:\n{written}");
    }
    assert!(
        written.contains("run/main_scene=\"res://main.tscn\"\nboot_splash/bg_color=")
            && written.contains("\n\n[display]\n"),
        "{written}"
    );
}

/// Arrays and objects with the real engine: an importer's defaults are a Dictionary, the text
/// form in a string works (with a leading space), nested values keep their JSON type with whole
/// numbers as ints, a packed array comes from a JSON array, strings stay on one line, and a text
/// with an Object or a Resource is refused. What is written loads back in Godot.
#[tokio::test]
#[ignore = "needs GODOT_PATH pointing at a Godot 4.5+ executable"]
async fn project_setting_without_an_editor_stores_arrays_and_objects_with_the_real_engine() {
    let godot = PathBuf::from(std::env::var("GODOT_PATH").expect("set GODOT_PATH"));
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let set = |key: &str, value: Value| {
        set_with_engine(
            godot.clone(),
            json!({"key": key, "value": value, "project_path": project.path()}),
        )
    };

    for (key, value) in [
        (
            "importer_defaults/texture",
            json!({"detect_3d/compress_to": 0}),
        ),
        (
            "importer_defaults/scene",
            json!(" {\"meshes/generate_lods\": false}"),
        ),
        (
            "custom/tuning/table",
            json!({"speeds": [1, 2.5], "name": "a\"b\n[autoload]"}),
        ),
        ("application/config/features", json!(["4.8", "Mobile"])),
    ] {
        let result = set(key, value.clone()).await;
        assert!(!result.is_error, "{key} = {value}: {}", text(&result));
    }
    let written = std::fs::read_to_string(&project_file).expect("project.godot");
    for line in [
        "\n[importer_defaults]\n\ntexture={\"detect_3d/compress_to\": 0}\nscene={\"meshes/generate_lods\": false}\n",
        "\ntuning/table={\"name\": \"a\\\"b\\n[autoload]\", \"speeds\": [1, 2.5]}\n",
        "\nconfig/features=PackedStringArray(\"4.8\", \"Mobile\")\n",
    ] {
        assert!(written.contains(line), "{line:?} missing from:\n{written}");
    }
    assert!(
        written.lines().all(|line| line.trim() != "[autoload]"),
        "{written}"
    );

    // A stored Dictionary is replaced by a new one; what does not convert changes nothing.
    let replaced = set(
        "importer_defaults/texture",
        json!({"detect_3d/compress_to": 1}),
    )
    .await;
    assert!(!replaced.is_error, "{}", text(&replaced));
    let before = std::fs::read_to_string(&project_file).expect("project.godot");
    assert!(
        before.contains("\ntexture={\"detect_3d/compress_to\": 1}\n"),
        "{before}"
    );
    for (key, value, needle) in [
        (
            "importer_defaults/texture",
            json!(5),
            "expects a Dictionary",
        ),
        (
            "importer_defaults/texture",
            json!("{\"a\": Object(Node)}"),
            "expects a Dictionary",
        ),
        (
            "importer_defaults/texture",
            json!("{\"a\": Resource(\"res://x.tres\")}"),
            "expects a Dictionary",
        ),
        (
            "importer_defaults/texture",
            json!([1]),
            "expects a Dictionary",
        ),
        (
            "application/config/name",
            json!({"a": 1}),
            "expects a string",
        ),
        (
            "application/config/features",
            json!(7),
            "expects a PackedStringArray",
        ),
    ] {
        let result = set(key, value.clone()).await;
        assert!(result.is_error, "{key} = {value}: {}", text(&result));
        assert!(text(&result).contains(needle), "{}", text(&result));
    }
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        before,
        "a refused value changed project.godot"
    );

    // Godot reads the file back with the types that were written.
    let script = project.path().join("read_back.gd");
    std::fs::write(
        &script,
        "extends SceneTree\n\nfunc _init() -> void:\n\tvar texture: Variant = ProjectSettings.get_setting(\"importer_defaults/texture\")\n\tvar table: Variant = ProjectSettings.get_setting(\"custom/tuning/table\")\n\tprint(\"READ_BACK=\", type_string(typeof(texture)), \" \", type_string(typeof(texture[\"detect_3d/compress_to\"])), \" \", type_string(typeof(table[\"speeds\"][0])), \" \", table[\"name\"].c_escape())\n\tquit()\n",
    )
    .expect("read-back script");
    let output = std::process::Command::new(&godot)
        .arg("--headless")
        .arg("--path")
        .arg(project.path())
        .arg("--script")
        .arg(&script)
        .output()
        .expect("run godot");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("READ_BACK=Dictionary int int a\\\"b\\n[autoload]"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn game_call_requires_an_explicit_permit_before_any_game_is_running() {
    let refused = call(
        "godot_game_call",
        json!({"method": "queue_free", "path": "."}),
    )
    .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(text(&refused).contains("permit"), "{}", text(&refused));

    let denied = call(
        "godot_game_call",
        json!({"method": "quit", "permit": ["quit"]}),
    )
    .await;
    assert!(denied.is_error, "{}", text(&denied));
    assert!(text(&denied).contains("not allowed"), "{}", text(&denied));
}

/// RO-6: the server refuses, before it reaches any game, every engine method that calls another
/// method by name, sets a property by name, sends a notification or replaces a node,
/// the thread-safe and thread-group variants included. Moving a node (`remove_child`, `reparent`)
/// stays allowed: it takes a Node argument, which a JSON value never becomes.
#[tokio::test]
async fn game_call_refuses_the_by_name_and_tree_changing_variants_before_any_game_is_running() {
    for method in [
        "call_thread_safe",
        "call_deferred_thread_group",
        "set_thread_safe",
        "set_deferred_thread_group",
        "notify_thread_safe",
        "notify_deferred_thread_group",
        "rpc_config",
        "create_instance",
    ] {
        let denied = call(
            "godot_game_call",
            json!({"method": method, "path": ".", "permit": [method]}),
        )
        .await;
        assert!(denied.is_error, "{method}: {}", text(&denied));
        assert!(
            text(&denied).contains("not allowed"),
            "{method}: {}",
            text(&denied)
        );
    }
}

#[test]
fn tool_text_helper_reads_error_flag() {
    let result = ToolResult::error("boom", &["try again"]);
    let value = json!({"result": serde_json::to_value(&result).expect("serialize")});
    assert!(is_tool_error(&value));
}

#[tokio::test]
async fn editor_runtime_waits_for_hello_and_targets_the_ready_session() {
    use common::{MockBridge, Reply};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let polls = Arc::new(AtomicUsize::new(0));
    let observed = polls.clone();
    let bridge = MockBridge::start(move |command| {
        match command["type"].as_str().unwrap_or_default() {
            "get_run_status" => Reply::Ok(json!({"running": true})),
            "game_status" => {
                let poll = observed.fetch_add(1, Ordering::SeqCst);
                if poll == 0 { Reply::Ok(json!({"sessions": []})) }
                else { Reply::Ok(json!({"sessions": [{"session": 7, "hello": if poll >= 2 {"{}"} else {""}}]})) }
            }
            "game_send" => {
                if observed.load(Ordering::SeqCst) < 3 {
                    return Reply::Err("request was sent before the runtime hello".into());
                }
                if command["params"]["session"] != 7 {
                    return Reply::Err("request was not pinned to the ready session".into());
                }
                let request: Value = serde_json::from_str(command["params"]["data"][0].as_str().expect("request")).expect("JSON");
                Reply::OkWithEvent(json!({"sent": true}), json!({
                    "type": "event", "event": "game.message", "data": {
                        "session": 7, "message": "mcp:reply",
                        "data": [json!({"id": request["id"], "result": {"count": 1, "nodes": []}}).to_string()]
                    }
                }))
            }
            _ => Reply::Err("unexpected command".into())
        }
    }).await;
    let manager = ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    );
    let result = Arc::new(manager)
        .call_tool("godot_game_tree", json!({"run_id": "editor"}))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("count"), "{}", text(&result));
    assert!(polls.load(Ordering::SeqCst) >= 3);
}

/// The game's runtime writes its replies with Godot's `JSON.stringify`, which leaves U+0001
/// raw inside a string; a node name carrying one must not turn the reply into an error.
#[tokio::test]
async fn editor_runtime_reply_with_a_raw_control_character_is_read() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(move |command| {
        match command["type"].as_str().unwrap_or_default() {
            "get_run_status" => Reply::Ok(json!({"running": true})),
            "game_status" => Reply::Ok(json!({"sessions": [{"session": 7, "hello": "{}"}]})),
            "game_send" => {
                let request: Value = serde_json::from_str(command["params"]["data"][0].as_str().expect("request")).expect("JSON");
                let reply = format!(
                    "{{\"id\":{},\"result\":{{\"count\":1,\"nodes\":[{{\"name\":\"Bad\u{1}Name\\v\"}}]}}}}",
                    request["id"]
                );
                Reply::OkWithEvent(json!({"sent": true}), json!({
                    "type": "event", "event": "game.message", "data": {
                        "session": 7, "message": "mcp:reply", "data": [reply]
                    }
                }))
            }
            _ => Reply::Err("unexpected command".into())
        }
    }).await;
    let manager = ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    );
    let result = Arc::new(manager)
        .call_tool("godot_game_tree", json!({"run_id": "editor"}))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("Bad\\u0001Name\\u000b"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn an_editor_game_of_another_runtime_protocol_is_refused_with_the_update() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(
        |command| match command["type"].as_str().unwrap_or_default() {
            "get_run_status" => Reply::Ok(json!({"running": true})),
            "game_status" => {
                Reply::Ok(json!({"sessions": [{"session": 3, "hello": "{\"protocol\": 99}"}]}))
            }
            "game_send" => Reply::Err("a request reached a runtime of another protocol".into()),
            _ => Reply::Ok(json!({})),
        },
    )
    .await;
    let result = editor_manager(&bridge)
        .call_tool("godot_game_tree", json!({"run_id": "editor"}))
        .await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(message.contains("runtime protocol 99"), "{message}");
    assert!(message.contains("godot_update_addon"), "{message}");
    assert!(
        !bridge
            .received()
            .iter()
            .any(|command| command["type"] == "game_send")
    );
}

#[tokio::test]
async fn editor_runtime_without_a_running_game_does_not_send_input() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(
        |command| match command["type"].as_str().unwrap_or_default() {
            "game_status" => Reply::Ok(json!({"sessions": []})),
            "get_run_status" => Reply::Ok(json!({"running": false})),
            _ => Reply::Err("should not send runtime input".into()),
        },
    )
    .await;
    let manager = ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    );
    let result = Arc::new(manager)
        .call_tool(
            "godot_game_input",
            json!({"run_id":"editor","steps":[{"type":"key","key":"A"}]}),
        )
        .await;
    assert!(result.is_error);
    assert!(
        text(&result).contains("No game started from the editor is running"),
        "{}",
        text(&result)
    );
    assert!(
        !bridge
            .received()
            .iter()
            .any(|command| command["type"] == "game_send")
    );
}

#[tokio::test]
async fn forced_process_mode_does_not_claim_the_editor_is_offline() {
    let project = common::runnable_project_dir();
    let result = manager_in(project.path(), fake_godot(project.path()))
        .call_tool("godot_run_project", json!({"mode":"process"}))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(
        !text(&result).contains("No editor bridge connected"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn a_held_run_needs_the_process_mode() {
    let project = project_dir();
    let (godot, _record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);

    for args in [json!({"held": true}), json!({"held": true, "mode": "auto"})] {
        let result = Arc::clone(&tools)
            .call_tool("godot_run_project", args)
            .await;
        assert!(result.is_error, "{}", text(&result));
        assert!(text(&result).contains("process"), "{}", text(&result));
    }
}

#[tokio::test]
async fn a_held_run_starts_the_engine_at_the_projects_tick_rate() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());

    // The manager stops the games it started when it is dropped, so it lives until the file is read.
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"held": true, "mode": "process"}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));

    let arguments = wait_for_file(&record).await;
    assert!(arguments.contains("--fixed-fps 60"), "{arguments}");
    // The game's own arguments come after the engine's, behind a bare `--`.
    let (engine, game) = arguments.split_once(" -- ").unwrap_or((&arguments, ""));
    assert!(engine.contains("--remote-debug"), "{arguments}");
    assert!(game.contains("--godot-mcp-hold"), "{arguments}");
    assert!(game.contains("--godot-mcp-fixed-fps=60"), "{arguments}");
}

#[tokio::test]
async fn a_held_run_follows_a_project_that_sets_its_own_tick_rate() {
    let project = common::runnable_project_dir();
    std::fs::write(
        project.path().join("project.godot"),
        "config_version=5\n\n[application]\n\nrun/main_scene=\"res://main.tscn\"\n\n[physics]\n\ncommon/physics_ticks_per_second=30\n",
    )
    .unwrap();
    let (godot, record) = recording_godot(project.path());

    // The manager stops the games it started when it is dropped, so it lives until the file is read.
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"held": true, "mode": "process"}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));

    let arguments = wait_for_file(&record).await;
    assert!(arguments.contains("--fixed-fps 30"), "{arguments}");
    assert!(
        arguments.contains("--godot-mcp-fixed-fps=30"),
        "{arguments}"
    );
}

#[tokio::test]
async fn a_run_that_is_not_held_gets_no_fixed_rate_and_no_game_arguments() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());

    // The manager stops the games it started when it is dropped, so it lives until the file is read.
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool("godot_run_project", json!({"mode": "process"}))
        .await;
    assert!(!result.is_error, "{}", text(&result));

    let arguments = wait_for_file(&record).await;
    assert!(!arguments.contains("--fixed-fps"), "{arguments}");
    assert!(!arguments.contains("godot-mcp"), "{arguments}");
}

#[tokio::test]
async fn the_answer_of_a_process_run_says_whether_the_game_is_held() {
    let project = common::runnable_project_dir();
    let (godot, _record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);

    let held = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "held": true}),
        )
        .await;
    assert!(!held.is_error, "{}", text(&held));
    assert!(
        text(&held).contains("Held at its first physics tick"),
        "{}",
        text(&held)
    );
    assert!(
        text(&held).contains("godot_game_physics"),
        "{}",
        text(&held)
    );

    let running = Arc::clone(&tools)
        .call_tool("godot_run_project", json!({"mode": "process"}))
        .await;
    assert!(!running.is_error, "{}", text(&running));
    assert!(text(&running).contains("Not held"), "{}", text(&running));
    assert!(
        !text(&running).contains("Held at its first physics tick"),
        "{}",
        text(&running)
    );
}

#[tokio::test]
async fn user_args_are_placed_after_the_engine_separator_and_shown_in_status() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "user_args": ["--headless", "--caustics"]}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));

    let arguments = wait_for_file(&record).await;
    let (engine, game) = arguments.split_once(" -- ").unwrap_or((&arguments, ""));
    assert_eq!(arguments.matches(" -- ").count(), 1, "{arguments}");
    assert!(engine.contains("--remote-debug"), "{arguments}");
    assert!(!engine.contains("--headless"), "{arguments}");
    assert!(!engine.contains("--caustics"), "{arguments}");
    assert!(
        game.contains("--headless") && game.contains("--caustics"),
        "{arguments}"
    );

    let status = Arc::clone(&tools)
        .call_tool("godot_get_run_status", json!({}))
        .await;
    assert!(!status.is_error, "{}", text(&status));
    assert!(
        text(&status).contains("\"--caustics\""),
        "{}",
        text(&status)
    );
}

#[tokio::test]
async fn user_args_stay_behind_the_same_separator_when_the_run_is_held() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "held": true, "user_args": ["--caustics"]}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let arguments = wait_for_file(&record).await;
    let (engine, game) = arguments.split_once(" -- ").unwrap_or((&arguments, ""));
    assert_eq!(arguments.matches(" -- ").count(), 1, "{arguments}");
    assert!(engine.contains("--fixed-fps"), "{arguments}");
    assert!(!engine.contains("--caustics"), "{arguments}");
    assert!(game.contains("--godot-mcp-hold"), "{arguments}");
    assert!(game.contains("--caustics"), "{arguments}");
}

#[tokio::test]
async fn user_args_are_refused_unless_the_mode_is_process() {
    let project = project_dir();
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    for args in [
        json!({"user_args": ["--caustics"]}),
        json!({"mode": "auto", "user_args": ["--caustics"]}),
        json!({"mode": "auto", "user_args": []}),
    ] {
        let result = Arc::clone(&tools)
            .call_tool("godot_run_project", args)
            .await;
        assert!(result.is_error, "{}", text(&result));
        assert!(text(&result).contains("process"), "{}", text(&result));
    }
    assert!(
        !record.exists(),
        "a refused user_args request still launched Godot"
    );
}

#[tokio::test]
async fn user_args_are_refused_instead_of_playing_in_the_editor() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(
        |command| match command["type"].as_str().unwrap_or_default() {
            "run_project" => Reply::Ok(json!({"running": true})),
            _ => Reply::Ok(json!({})),
        },
    )
    .await;
    let project = project_dir();
    let tools = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(fake_godot(project.path())),
    ));
    let result = tools
        .call_tool("godot_run_project", json!({"user_args": ["--caustics"]}))
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(text(&result).contains("process"), "{}", text(&result));
    assert!(
        !bridge
            .received()
            .iter()
            .any(|command| command["type"] == "run_project"),
        "editor Play was started with user_args"
    );
}

#[tokio::test]
async fn user_args_reject_the_wrong_shape() {
    let not_strings = call(
        "godot_run_project",
        json!({"mode": "process", "user_args": [1]}),
    )
    .await;
    assert!(not_strings.is_error, "{}", text(&not_strings));
    assert!(
        text(&not_strings).contains("string"),
        "{}",
        text(&not_strings)
    );

    let many = vec!["a"; 33];
    let too_many = call(
        "godot_run_project",
        json!({"mode": "process", "user_args": many}),
    )
    .await;
    assert!(too_many.is_error, "{}", text(&too_many));
    assert!(text(&too_many).contains("32"), "{}", text(&too_many));

    let long = "a".repeat(257);
    let too_long = call(
        "godot_run_project",
        json!({"mode": "process", "user_args": [long]}),
    )
    .await;
    assert!(too_long.is_error, "{}", text(&too_long));
    assert!(text(&too_long).contains("256"), "{}", text(&too_long));

    let control = call(
        "godot_run_project",
        json!({"mode": "process", "user_args": ["ok\n--quit"]}),
    )
    .await;
    assert!(control.is_error, "{}", text(&control));
    assert!(text(&control).contains("control"), "{}", text(&control));

    for reserved in ["--godot-mcp-hold", "--godot-mcp-fixed-fps=5"] {
        let refused = call(
            "godot_run_project",
            json!({"mode": "process", "user_args": [reserved]}),
        )
        .await;
        assert!(refused.is_error, "{reserved}: {}", text(&refused));
        assert!(
            text(&refused).contains("--godot-mcp-"),
            "{}",
            text(&refused)
        );
    }
}

#[tokio::test]
async fn record_rejects_a_span_a_relative_directory_and_a_bad_format() {
    let names: Vec<_> = ToolManager::list_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert!(names.iter().any(|name| name == "godot_game_record"));

    let too_many = call("godot_game_record", json!({"frames": 241})).await;
    assert!(too_many.is_error, "{}", text(&too_many));
    assert!(text(&too_many).contains("240"), "{}", text(&too_many));

    let span = call("godot_game_record", json!({"frames": 240, "every": 3})).await;
    assert!(span.is_error, "{}", text(&span));
    assert!(text(&span).contains("480"), "{}", text(&span));

    let relative = call("godot_game_record", json!({"directory": "frames"})).await;
    assert!(relative.is_error, "{}", text(&relative));
    assert!(text(&relative).contains("absolute"), "{}", text(&relative));

    let parent = call(
        "godot_game_record",
        json!({"directory": "/tmp/godot-mcp/../../etc"}),
    )
    .await;
    assert!(parent.is_error, "{}", text(&parent));
    assert!(text(&parent).contains(".."), "{}", text(&parent));

    let webm = call("godot_game_record", json!({"format": "webm"})).await;
    assert!(webm.is_error, "{}", text(&webm));

    let fraction = call("godot_game_record", json!({"frames": 1.5})).await;
    assert!(fraction.is_error, "{}", text(&fraction));
    assert!(text(&fraction).contains("integer"), "{}", text(&fraction));
}

#[tokio::test]
async fn probe_is_listed_read_only_and_checks_its_size_before_reaching_a_game() {
    let probe = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_game_probe")
        .expect("godot_game_probe is listed");
    let schema = serde_json::to_value(&probe).expect("tool");
    assert_eq!(schema["annotations"]["readOnlyHint"], true, "{schema}");
    for key in ["rays", "grid", "mask", "exclude", "top", "bottom"] {
        assert!(
            schema["inputSchema"]["properties"].get(key).is_some(),
            "{key}: {schema}"
        );
    }

    let neither = call("godot_game_probe", json!({})).await;
    assert!(neither.is_error, "{}", text(&neither));
    assert!(
        text(&neither).contains("rays or grid"),
        "{}",
        text(&neither)
    );
    let huge = call(
        "godot_game_probe",
        json!({"grid": {"min": [0, 0], "max": [100, 100], "step": 0.5}}),
    )
    .await;
    assert!(huge.is_error, "{}", text(&huge));
    assert!(text(&huge).contains("4096"), "{}", text(&huge));

    let shot = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_game_screenshot")
        .expect("screenshot");
    let shot = serde_json::to_value(&shot).expect("tool");
    let aim = &shot["inputSchema"]["properties"]["aim"];
    for key in ["at", "distance", "position", "look_at", "up", "size", "fov"] {
        assert!(aim["properties"].get(key).is_some(), "{key}: {aim}");
    }
    assert_eq!(aim["properties"]["size"]["minimum"], 0.001, "{aim}");
    assert_eq!(aim["properties"]["size"]["maximum"], 10000, "{aim}");
    assert_eq!(aim["properties"]["fov"]["minimum"], 1, "{aim}");
    assert_eq!(aim["properties"]["fov"]["maximum"], 179, "{aim}");
    assert_eq!(aim["additionalProperties"], false, "{aim}");
    assert_eq!(
        shot["inputSchema"]["properties"]["every"]["maximum"], 240,
        "{shot}"
    );
}

#[tokio::test]
async fn record_writes_only_below_the_system_temporary_directory() {
    let temp = std::env::temp_dir();
    let Some(outside) = temp
        .parent()
        .map(|parent| parent.join("godot-mcp-record-outside"))
    else {
        return;
    };
    let refused = call(
        "godot_game_record",
        json!({"directory": outside.display().to_string()}),
    )
    .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("temporary directory"),
        "{}",
        text(&refused)
    );
    assert!(
        !outside.exists(),
        "a refused recording created {}",
        outside.display()
    );

    // A recording that is already there is never replaced.
    let taken = tempfile::tempdir().expect("record dir");
    std::fs::write(taken.path().join("recording.mp4"), b"earlier").unwrap();
    let occupied = call(
        "godot_game_record",
        json!({"directory": taken.path().display().to_string(), "format": "mp4"}),
    )
    .await;
    assert!(occupied.is_error, "{}", text(&occupied));
    assert!(
        text(&occupied).contains("already contains"),
        "{}",
        text(&occupied)
    );
    assert_eq!(
        std::fs::read(taken.path().join("recording.mp4")).unwrap(),
        b"earlier"
    );

    // A directory below the temporary one passes the check and fails later, because no game runs.
    let inside = tempfile::tempdir().expect("record dir");
    let allowed = call(
        "godot_game_record",
        json!({"directory": inside.path().display().to_string()}),
    )
    .await;
    assert!(allowed.is_error, "{}", text(&allowed));
    assert!(
        !text(&allowed).contains("temporary directory"),
        "{}",
        text(&allowed)
    );
}

#[test]
fn the_physics_tool_offers_hold_conditions_and_the_input_tool_hold_ticks() {
    let tools = ToolManager::list_tools();
    let schema = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
            .input_schema
            .clone()
    };
    let physics = schema("godot_game_physics");
    for property in ["action", "ticks", "until", "max"] {
        assert!(physics["properties"][property].is_object(), "{physics}");
    }
    assert!(
        physics["properties"]["action"]["description"]
            .as_str()
            .unwrap_or("")
            .contains("hold"),
        "{physics}"
    );
    assert!(schema("godot_game_input")["properties"]["hold_ticks"].is_object());
    assert!(schema("godot_run_project")["properties"]["held"].is_object());
}

#[test]
fn a_wait_value_declares_null_so_a_client_does_not_send_it_as_text() {
    let tools = ToolManager::list_tools();
    let schema = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
            .input_schema
            .clone()
    };
    let wait = schema("godot_game_wait");
    let physics = schema("godot_game_physics");
    for value in [
        &wait["properties"]["value"],
        &physics["properties"]["until"]["properties"]["value"],
    ] {
        let types = value["type"].as_array().expect("value lists its types");
        assert!(types.contains(&json!("null")), "{value}");
        assert!(types.contains(&json!("string")), "{value}");
        assert!(types.contains(&json!("number")), "{value}");
    }
    assert!(
        wait["properties"]["value"]["description"]
            .as_str()
            .unwrap_or("")
            .contains("null"),
        "{wait}"
    );
}

#[test]
fn the_descriptions_tell_an_agent_what_a_hold_does_and_what_it_refuses() {
    let tools = ToolManager::list_tools();
    let description = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
            .description
            .to_lowercase()
    };
    let physics = description("godot_game_physics");
    for word in [
        "hold",
        "until",
        "deterministic",
        "exact",
        "resume",
        "not_started_held",
    ] {
        assert!(
            physics.contains(word),
            "godot_game_physics does not say {word}: {physics}"
        );
    }
    let run = description("godot_run_project");
    assert!(run.contains("held"), "{run}");
    let input = description("godot_game_input");
    assert!(
        input.contains("hold_ticks") && input.contains("held"),
        "{input}"
    );
    for refused in [
        "godot_game_wait",
        "godot_game_observe",
        "godot_game_screenshot",
    ] {
        let text = description(refused);
        assert!(
            text.contains("held"),
            "{refused} does not say it is refused while held: {text}"
        );
    }
    assert!(description("godot_debug_control").contains("held"));
}

fn script_answer(result: &ToolResult) -> Value {
    assert!(!result.is_error, "{}", text(result));
    serde_json::from_str(&text(result)).expect("the answer is JSON")
}

fn write_script(project: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(project.join(name), bytes).expect("write script");
}

#[tokio::test]
async fn read_script_without_an_editor_reads_the_file_and_labels_it() {
    let project = project_dir();
    write_script(project.path(), "other.gd", b"extends Node\n");
    write_script(project.path(), "crlf.gd", b"extends Node\r\n");
    write_script(project.path(), "empty.gd", b"");
    write_script(project.path(), "a.gd", b"a");
    let read = |path: &str| {
        let args = json!({"script_path": path, "project_path": project.path()});
        async move { call("godot_read_script", args).await }
    };

    let other = script_answer(&read("res://other.gd").await);
    assert_eq!(other["path"], "res://other.gd");
    assert_eq!(other["text"], "extends Node\n");
    assert_eq!(other["source"], "file");
    assert_eq!(other["dirty"], false);
    assert_eq!(other["editor_consulted"], false);
    // The label vectors the addon is held to as well.
    assert_eq!(other["version"], "688cd8553db5c904");

    let crlf = script_answer(&read("crlf.gd").await);
    assert_eq!(crlf["path"], "res://crlf.gd");
    assert_eq!(crlf["text"], "extends Node\n", "text is given with \\n");
    assert_eq!(crlf["version"], "688cd8553db5c904");

    assert_eq!(
        script_answer(&read("res://empty.gd").await)["version"],
        "cbf29ce484222325"
    );
    assert_eq!(
        script_answer(&read("res://a.gd").await)["version"],
        "af63dc4c8601ec8c"
    );
}

#[tokio::test]
async fn read_script_refuses_what_it_should_with_a_fix() {
    let project = project_dir();
    write_script(project.path(), "notes.txt", b"hello\n");
    write_script(project.path(), "binary.gd", &[0xff, 0xfe, 0x00, 0x41]);
    write_script(project.path(), "big.gd", "#".repeat(1_048_577).as_bytes());
    let refused = |path: &str, needle: &str| {
        let args = json!({"script_path": path, "project_path": project.path()});
        let needle = needle.to_owned();
        async move {
            let result = call("godot_read_script", args).await;
            assert!(result.is_error, "expected a refusal: {}", text(&result));
            assert!(
                text(&result).contains(&needle),
                "{:?} should mention {needle:?}",
                text(&result)
            );
        }
    };
    refused("res://missing.gd", "godot_create_script").await;
    refused("res://notes.txt", ".gd").await;
    refused("res://../outside.gd", "..").await;
    refused("res://binary.gd", "UTF-8").await;
    refused("res://big.gd", "1 MiB").await;
}

#[tokio::test]
async fn read_script_asks_the_editor_first_and_does_not_hide_its_errors() {
    use common::{MockBridge, Reply};
    let project = project_dir();
    write_script(project.path(), "other.gd", b"extends Node\n");
    let open_dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| {
        if command["type"] == "get_project_info" {
            return Reply::Ok(json!({"project_dir": open_dir}));
        }
        match command["params"]["script_path"]
            .as_str()
            .unwrap_or_default()
        {
            "res://typed.gd" => Reply::Ok(json!({
                "path": "res://typed.gd", "text": "# typed\n", "source": "editor",
                "dirty": true, "version": "0123456789abcdef"
            })),
            _ => Reply::Err("The script editor's state cannot be matched. Close the tabs.".into()),
        }
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));

    let typed = manager
        .clone()
        .call_tool(
            "godot_read_script",
            json!({"script_path": "res://typed.gd", "project_path": project.path()}),
        )
        .await;
    let typed = script_answer(&typed);
    assert_eq!(typed["source"], "editor");
    assert_eq!(typed["dirty"], true);
    assert_eq!(typed["text"], "# typed\n");

    // An error from a live editor is returned as it is; the file is not read instead, because
    // that would hide unsaved typing the editor may hold.
    let refused = manager
        .clone()
        .call_tool(
            "godot_read_script",
            json!({"script_path": "res://other.gd", "project_path": project.path()}),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("cannot be matched"),
        "{}",
        text(&refused)
    );
    assert!(bridge.received().iter().all(|command| {
        ["read_script", "get_project_info", "get_version"]
            .contains(&command["type"].as_str().unwrap_or_default())
    }));
}

const TWO_VARS: &str = "extends Node\n\nvar x = 1\nvar y = 1\n";

fn edit_args(project: &Path, path: &str, old: &str, new: &str) -> Value {
    json!({"script_path": path, "old_text": old, "new_text": new, "project_path": project})
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn edit_script_without_an_editor_replaces_one_fragment() {
    let project = project_dir();
    write_script(project.path(), "other.gd", TWO_VARS.as_bytes());
    let before = files_in(project.path());

    let result = call(
        "godot_edit_script",
        edit_args(project.path(), "res://other.gd", "var x = 1", "var x = 2"),
    )
    .await;
    let answer = script_answer(&result);
    assert_eq!(answer["path"], "res://other.gd");
    assert_eq!(answer["replaced"], 1);
    assert_eq!(answer["source"], "file");
    assert_eq!(answer["editor_consulted"], false);
    assert_eq!(answer["version"], "9a79065d76c35fdc");
    assert_eq!(
        std::fs::read_to_string(project.path().join("other.gd")).expect("file"),
        "extends Node\n\nvar x = 2\nvar y = 1\n"
    );
    assert_eq!(
        files_in(project.path()),
        before,
        "no temporary file is left"
    );

    // The label the answer carries is the label a read gives for the new text.
    let read = call(
        "godot_read_script",
        json!({"script_path": "res://other.gd", "project_path": project.path()}),
    )
    .await;
    assert_eq!(script_answer(&read)["version"], answer["version"]);
}

#[tokio::test]
async fn edit_script_refuses_what_it_should_and_leaves_the_file_alone() {
    let project = project_dir();
    write_script(project.path(), "other.gd", TWO_VARS.as_bytes());
    write_script(project.path(), "notes.txt", b"hello\n");
    let before = files_in(project.path());
    let refused = |args: Value, needle: &str| {
        let needle = needle.to_owned();
        async move {
            let result = call("godot_edit_script", args).await;
            assert!(result.is_error, "expected a refusal: {}", text(&result));
            assert!(
                text(&result).contains(&needle),
                "{:?} should mention {needle:?}",
                text(&result)
            );
        }
    };
    let p = project.path();
    refused(
        edit_args(p, "res://other.gd", "var z = 1", "var z = 2"),
        "0 times",
    )
    .await;
    refused(edit_args(p, "res://other.gd", "var ", "let "), "2 times").await;
    refused(edit_args(p, "res://other.gd", "", "x"), "must not be empty").await;
    refused(
        edit_args(p, "res://other.gd", "var x = 1", "var x = 1"),
        "identical",
    )
    .await;
    refused(
        json!({"script_path": "res://other.gd", "old_text": "var y = 1",
               "new_text": "var y = 2", "version": "0000000000000000", "project_path": p}),
        "changed since it was read",
    )
    .await;
    refused(
        edit_args(p, "res://missing.gd", "a", "b"),
        "godot_create_script",
    )
    .await;
    refused(edit_args(p, "res://notes.txt", "hello", "bye"), ".gd").await;
    refused(edit_args(p, "res://../outside.gd", "a", "b"), "..").await;

    assert_eq!(
        std::fs::read_to_string(p.join("other.gd")).expect("file"),
        TWO_VARS
    );
    assert_eq!(
        std::fs::read_to_string(p.join("notes.txt")).expect("file"),
        "hello\n"
    );
    assert_eq!(
        files_in(p),
        before,
        "a refused edit leaves no temporary file"
    );
}

#[tokio::test]
async fn edit_script_accepts_the_current_label_and_treats_text_as_data() {
    let project = project_dir();
    write_script(project.path(), "other.gd", TWO_VARS.as_bytes());
    let read = call(
        "godot_read_script",
        json!({"script_path": "res://other.gd", "project_path": project.path()}),
    )
    .await;
    let version = script_answer(&read)["version"].clone();

    let tricky = "var y = \"%s {0} \\\\ \\n $x\"\nfunc injected() -> void:\n\tOS.crash(\"no\")";
    let result = call(
        "godot_edit_script",
        json!({"script_path": "res://other.gd", "old_text": "var y = 1",
               "new_text": tricky, "version": version, "project_path": project.path()}),
    )
    .await;
    assert_eq!(script_answer(&result)["replaced"], 1);
    assert_eq!(
        std::fs::read_to_string(project.path().join("other.gd")).expect("file"),
        format!("extends Node\n\nvar x = 1\n{tricky}\n")
    );
}

#[tokio::test]
async fn edit_script_keeps_the_line_endings_and_the_byte_order_mark_of_the_file() {
    let project = project_dir();
    write_script(
        project.path(),
        "crlf.gd",
        b"\xef\xbb\xbfextends Node\r\n\r\nvar x = 1\r\nvar y = 1\r\n",
    );

    // The old text is written with \n and still matches across two CRLF lines.
    let result = call(
        "godot_edit_script",
        edit_args(
            project.path(),
            "res://crlf.gd",
            "var x = 1\nvar y = 1",
            "var x = 2\nvar y = 2\nvar z = 3",
        ),
    )
    .await;
    assert_eq!(script_answer(&result)["replaced"], 1);
    assert_eq!(
        std::fs::read(project.path().join("crlf.gd")).expect("file"),
        b"\xef\xbb\xbfextends Node\r\n\r\nvar x = 2\r\nvar y = 2\r\nvar z = 3\r\n".to_vec()
    );
}

#[cfg(windows)]
#[tokio::test]
async fn edit_script_leaves_the_script_unchanged_when_it_cannot_be_replaced() {
    let project = project_dir();
    write_script(project.path(), "locked.gd", TWO_VARS.as_bytes());
    let path = project.path().join("locked.gd");
    let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).expect("lock");
    let before = files_in(project.path());

    let result = call(
        "godot_edit_script",
        edit_args(project.path(), "res://locked.gd", "var x = 1", "var x = 2"),
    )
    .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("Could not write res://locked.gd"),
        "the refusal should come from the write: {}",
        text(&result)
    );
    assert_eq!(std::fs::read_to_string(&path).expect("file"), TWO_VARS);
    assert_eq!(
        files_in(project.path()),
        before,
        "the temporary file is removed"
    );

    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).expect("unlock");
}

#[tokio::test]
async fn edit_script_asks_the_editor_first_and_does_not_hide_its_refusals() {
    use common::{MockBridge, Reply};
    let project = project_dir();
    write_script(project.path(), "other.gd", TWO_VARS.as_bytes());
    let open_dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| {
        if command["type"] == "get_project_info" {
            return Reply::Ok(json!({"project_dir": open_dir}));
        }
        match command["params"]["script_path"].as_str().unwrap_or_default() {
            "res://ok.gd" => Reply::Ok(json!({
                "path": "res://ok.gd", "replaced": 1, "version": "0123456789abcdef", "source": "editor"
            })),
            _ => Reply::Err("res://other.gd has unsaved changes in the script editor. Save it.".into()),
        }
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));

    let tricky = "a \"quoted\" %s {0}\nline";
    let done = manager
        .clone()
        .call_tool(
            "godot_edit_script",
            json!({"script_path": "res://ok.gd", "old_text": tricky, "new_text": "b",
                   "version": "fedcba9876543210", "project_path": project.path()}),
        )
        .await;
    assert_eq!(script_answer(&done)["source"], "editor");
    let sent: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "edit_script")
        .collect();
    assert_eq!(sent[0]["type"], "edit_script");
    assert_eq!(
        sent[0]["params"]["old_text"], tricky,
        "strings travel as data"
    );
    assert_eq!(sent[0]["params"]["version"], "fedcba9876543210");

    let refused = manager
        .clone()
        .call_tool(
            "godot_edit_script",
            edit_args(project.path(), "res://other.gd", "var x = 1", "var x = 2"),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("unsaved changes"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("other.gd")).expect("file"),
        TWO_VARS,
        "a refusal from the editor is not turned into a file write"
    );
}

/// A link planted where a temporary file used to be named must not redirect the write, and a
/// script that is itself a link is not swapped for a regular file.
#[cfg(unix)]
#[tokio::test]
async fn edit_script_never_follows_a_planted_link() {
    let project = project_dir();
    let outside = tempfile::tempdir().expect("outside dir");
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, "keep").expect("victim");
    write_script(project.path(), "other.gd", TWO_VARS.as_bytes());
    std::os::unix::fs::symlink(&victim, project.path().join(".other.gd.godot-mcp-edit.tmp"))
        .expect("plant link");

    let done = call(
        "godot_edit_script",
        edit_args(project.path(), "res://other.gd", "var x = 1", "var x = 2"),
    )
    .await;
    assert_eq!(script_answer(&done)["replaced"], 1);
    assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "keep");

    std::os::unix::fs::symlink(
        project.path().join("other.gd"),
        project.path().join("link.gd"),
    )
    .expect("script link");
    let refused = call(
        "godot_edit_script",
        edit_args(project.path(), "res://link.gd", "var y = 1", "var y = 2"),
    )
    .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("symbolic link"),
        "{}",
        text(&refused)
    );
}

// TL-10: a named project wins over a connected editor.

/// A manager connected to a fake editor that has `open_project` open and answers `get_project_info`
/// and, for the commands in `served`, a canned success; any other command is an error.
async fn manager_with_editor(
    open_project: &Path,
    served: &'static [&'static str],
    engine: PathBuf,
) -> (common::MockBridge, Arc<ToolManager>) {
    use common::{MockBridge, Reply};
    let dir = open_project.to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| {
        let kind = command["type"].as_str().unwrap_or_default();
        if kind == "get_project_info" {
            Reply::Ok(json!({"project_dir": dir, "name": "Open"}))
        } else if served.contains(&kind) {
            Reply::Ok(json!({"from_editor": kind}))
        } else {
            Reply::Err(format!("unexpected editor command {kind}"))
        }
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(engine),
    ));
    (bridge, manager)
}

/// The commands sent, less the get_version that reads the addon's commands once per connection.
fn sent_types(bridge: &common::MockBridge) -> Vec<String> {
    bridge
        .received()
        .iter()
        .filter_map(|command| command["type"].as_str().map(str::to_string))
        .filter(|kind| kind != "get_version")
        .collect()
}

#[tokio::test]
async fn a_named_project_wins_over_a_connected_editor() {
    let open = project_dir();
    let named = project_dir();
    for project in [open.path(), named.path()] {
        write_script(project, "a.gd", b"extends Node\nvar x = 1\n");
    }
    let engine = tempfile::tempdir().expect("engine dir");
    let (bridge, manager) =
        manager_with_editor(open.path(), &[], common::classifying_godot(engine.path())).await;

    let read = manager
        .clone()
        .call_tool(
            "godot_read_script",
            json!({"script_path": "res://a.gd", "project_path": named.path()}),
        )
        .await;
    let read = script_answer(&read);
    assert_eq!(read["source"], "file");
    assert_eq!(read["editor_consulted"], false);

    let edit = manager
        .clone()
        .call_tool(
            "godot_edit_script",
            edit_args(named.path(), "res://a.gd", "var x = 1", "var x = 2"),
        )
        .await;
    let edit = script_answer(&edit);
    assert_eq!(edit["replaced"], 1);
    assert!(
        edit["project_dir"]
            .as_str()
            .is_some_and(|dir| godot_mcp::paths::same_directory(Path::new(dir), named.path())),
        "the answer names the project it changed: {edit}"
    );
    assert!(
        std::fs::read_to_string(named.path().join("a.gd"))
            .expect("named script")
            .contains("var x = 2")
    );
    assert!(
        std::fs::read_to_string(open.path().join("a.gd"))
            .expect("open script")
            .contains("var x = 1"),
        "the project the editor has open was changed"
    );

    let scene = manager
        .clone()
        .call_tool(
            "godot_create_scene",
            json!({"scene_path": "res://s.tscn", "project_path": named.path()}),
        )
        .await;
    assert!(!scene.is_error, "{}", text(&scene));
    assert!(named.path().join("s.tscn").is_file());
    assert!(!open.path().join("s.tscn").exists());

    let resource = manager
        .clone()
        .call_tool(
            "godot_create_resource",
            json!({"resource_path": "res://r.tres", "class_name": "Curve",
                   "project_path": named.path()}),
        )
        .await;
    assert!(!resource.is_error, "{}", text(&resource));
    assert!(named.path().join("r.tres").is_file());
    assert!(!open.path().join("r.tres").exists());

    let set = manager
        .clone()
        .call_tool(
            "godot_set_project_setting",
            json!({"key": "custom/answer", "value": 7, "project_path": named.path()}),
        )
        .await;
    assert!(!set.is_error, "{}", text(&set));
    assert!(
        std::fs::read_to_string(named.path().join("project.godot"))
            .expect("project.godot")
            .contains("answer=7")
    );
    assert!(
        !std::fs::read_to_string(open.path().join("project.godot"))
            .expect("open project.godot")
            .contains("answer=7")
    );

    let settings = manager
        .clone()
        .call_tool(
            "godot_get_project_settings",
            json!({"prefix": "application/config/name", "project_path": named.path()}),
        )
        .await;
    assert!(!settings.is_error, "{}", text(&settings));
    assert!(
        text(&settings).contains("project.godot"),
        "{}",
        text(&settings)
    );

    assert!(
        sent_types(&bridge)
            .iter()
            .all(|kind| kind == "get_project_info"),
        "the editor was sent a command for another project: {:?}",
        sent_types(&bridge)
    );
}

#[tokio::test]
async fn the_editors_own_project_still_goes_to_the_editor() {
    let open = project_dir();
    let (bridge, manager) = manager_with_editor(
        open.path(),
        &["edit_script", "read_script"],
        PathBuf::from("unused-godot"),
    )
    .await;

    // The same directory, spelled with a trailing separator, and with no project_path at all.
    let spelled = format!("{}/", open.path().to_string_lossy().replace('\\', "/"));
    for project_path in [Some(spelled), None] {
        let mut args = json!({"script_path": "res://a.gd", "old_text": "a", "new_text": "b"});
        if let Some(path) = &project_path {
            args["project_path"] = json!(path);
        }
        let done = manager.clone().call_tool("godot_edit_script", args).await;
        let done = script_answer(&done);
        assert_eq!(done["from_editor"], "edit_script", "{done}");
        assert!(
            done["project_dir"]
                .as_str()
                .is_some_and(|dir| godot_mcp::paths::same_directory(Path::new(dir), open.path())),
            "an editor answer that changed a file names the project: {done}"
        );
    }
    let read = manager
        .clone()
        .call_tool(
            "godot_read_script",
            json!({"script_path": "res://a.gd", "project_path": open.path()}),
        )
        .await;
    assert_eq!(script_answer(&read)["from_editor"], "read_script");
    assert_eq!(
        sent_types(&bridge)
            .iter()
            .filter(|kind| *kind == "edit_script")
            .count(),
        2
    );
}

#[tokio::test]
async fn an_editor_that_cannot_name_its_project_is_not_sent_a_file_change() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(|_| Reply::Err("no project info".into())).await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = manager
        .clone()
        .call_tool(
            "godot_edit_script",
            json!({"script_path": "res://a.gd", "old_text": "a", "new_text": "b"}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(
        sent_types(&bridge)
            .iter()
            .all(|kind| kind == "get_project_info"),
        "{:?}",
        sent_types(&bridge)
    );
}

// TL-11 and RO-3: stopping and asking about runs.

/// Starts a managed run with the manager's (fake) Godot executable and returns its id.
async fn start_fake_run(manager: &Arc<ToolManager>, project: &Path) -> String {
    let started = manager
        .clone()
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "headless": true, "project_path": project}),
        )
        .await;
    assert!(!started.is_error, "{}", text(&started));
    script_answer(&started)["run_id"]
        .as_str()
        .expect("the answer names the run id")
        .to_string()
}

async fn status_of(manager: &Arc<ToolManager>) -> Value {
    let status = manager
        .clone()
        .call_tool("godot_get_run_status", json!({}))
        .await;
    script_answer(&status)
}

fn run_in(status: &Value, id: &str) -> Value {
    status["process_runs"]
        .as_array()
        .and_then(|runs| runs.iter().find(|run| run["run_id"] == id))
        .cloned()
        .unwrap_or_else(|| panic!("run {id} not in {status}"))
}

#[tokio::test]
async fn a_finished_run_keeps_its_exit_code_and_says_who_ended_it() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");

    let by_itself = manager_in(project.path(), common::exiting_godot(tools.path(), 3));
    let id = start_fake_run(&by_itself, project.path()).await;
    let mut run = run_in(&status_of(&by_itself).await, &id);
    for _ in 0..100 {
        if run["running"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        run = run_in(&status_of(&by_itself).await, &id);
    }
    assert_eq!(run["running"], false, "{run}");
    assert_eq!(run["exit_code"], 3, "{run}");
    assert_eq!(run["ended_by"], "game", "{run}");
    assert!(run["ended_at"].as_u64().is_some_and(|at| at > 0), "{run}");

    let sleepers = tempfile::tempdir().expect("tools dir");
    let stopped_by_us = manager_in(project.path(), common::sleeping_godot(sleepers.path()));
    let id = start_fake_run(&stopped_by_us, project.path()).await;
    let alive = run_in(&status_of(&stopped_by_us).await, &id);
    assert_eq!(alive["running"], true, "{alive}");
    assert!(
        alive["ended_by"].is_null() && alive["ended_at"].is_null(),
        "{alive}"
    );
    let stopped = stopped_by_us
        .clone()
        .call_tool("godot_stop_project", json!({"run_id": id}))
        .await;
    assert!(!stopped.is_error, "{}", text(&stopped));
    let gone = run_in(&status_of(&stopped_by_us).await, &id);
    assert_eq!(gone["running"], false, "{gone}");
    assert_eq!(gone["ended_by"], "server", "{gone}");
    assert!(gone["exit_code"].is_number(), "{gone}");
    assert!(gone["ended_at"].as_u64().is_some_and(|at| at > 0), "{gone}");
}

fn run_state_bridge(playing: bool) -> impl Fn(&Value) -> common::Reply + Send + Sync + 'static {
    move |command| match command["type"].as_str().unwrap_or_default() {
        "get_run_status" => common::Reply::Ok(json!({"running": playing, "scene": "res://m.tscn"})),
        "stop_project" => common::Reply::Ok(json!({"stopped": true})),
        other => common::Reply::Err(format!("unexpected {other}")),
    }
}

#[tokio::test]
async fn stop_without_a_run_id_stops_every_run_and_says_what_it_stopped() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let bridge = common::MockBridge::start(run_state_bridge(false)).await;
    let manager = Arc::new(
        ToolManager::new(
            BridgeClient::new(bridge.port),
            CliRunner::new(common::sleeping_godot(tools.path())),
        )
        .with_working_dir(project.path().to_path_buf()),
    );
    let first = start_fake_run(&manager, project.path()).await;
    let second = start_fake_run(&manager, project.path()).await;

    let stopped = manager
        .clone()
        .call_tool("godot_stop_project", json!({}))
        .await;
    let answer = script_answer(&stopped);
    assert_eq!(answer["stopped"]["editor_play"], false, "{answer}");
    let ids: Vec<&str> = answer["stopped"]["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter_map(|run| run["run_id"].as_str())
        .collect();
    assert!(
        ids.contains(&first.as_str()) && ids.contains(&second.as_str()),
        "{answer}"
    );
    // A stop answer names the run and how it ended, nothing more: no adapter, process details
    // or debugger state, which godot_get_run_status has. Only a run ended by a signal has one.
    for run in answer["stopped"]["runs"].as_array().expect("runs") {
        let mut keys: Vec<&str> = run
            .as_object()
            .expect("run")
            .keys()
            .map(String::as_str)
            .filter(|key| *key != "signal")
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "ended_at",
                "ended_by",
                "exit_code",
                "how_ended",
                "last_stderr",
                "run_id",
                "scene"
            ],
            "{run}"
        );
    }
    let status = status_of(&manager).await;
    for id in [&first, &second] {
        assert_eq!(run_in(&status, id)["running"], false, "{status}");
    }
    assert!(
        sent_types(&bridge)
            .iter()
            .all(|kind| kind != "stop_project"),
        "the editor was not playing, so it was not told to stop: {:?}",
        sent_types(&bridge)
    );

    // Nothing left: not an error, and it says so.
    let again = manager
        .clone()
        .call_tool("godot_stop_project", json!({}))
        .await;
    let again = script_answer(&again);
    assert!(
        again["message"]
            .as_str()
            .is_some_and(|m| m.to_lowercase().contains("nothing was running")),
        "{again}"
    );
}

#[tokio::test]
async fn stop_without_a_run_id_also_stops_the_editors_play_mode() {
    let bridge = common::MockBridge::start(run_state_bridge(true)).await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let stopped = manager
        .clone()
        .call_tool("godot_stop_project", json!({}))
        .await;
    let answer = script_answer(&stopped);
    assert_eq!(answer["stopped"]["editor_play"], true, "{answer}");
    assert!(sent_types(&bridge).contains(&"stop_project".to_string()));
}

#[tokio::test]
async fn asking_about_runs_with_nothing_running_and_no_editor_is_not_a_failure() {
    let cwd = tempfile::tempdir().expect("cwd");
    let manager = manager_in(cwd.path(), PathBuf::from("unused-godot"));
    for tool in [
        "godot_get_run_status",
        "godot_stop_project",
        "godot_run_output",
    ] {
        let result = manager.clone().call_tool(tool, json!({})).await;
        assert!(!result.is_error, "{tool}: {}", text(&result));
        assert!(
            text(&result).to_lowercase().contains("nothing"),
            "{tool}: {}",
            text(&result)
        );
    }
}

// TL-1, TL-5 and the script_path alias.

#[tokio::test]
async fn a_position_below_the_first_is_refused_before_any_language_server_is_asked() {
    for (tool, args) in [
        (
            "godot_code_complete",
            json!({"script_path": "res://a.gd", "line": 0, "character": 1}),
        ),
        (
            "godot_code_definition",
            json!({"script_path": "res://a.gd", "line": 1, "character": -3}),
        ),
        (
            "godot_code_references",
            json!({"script_path": "res://a.gd", "line": -1, "character": 1}),
        ),
    ] {
        let result = call(tool, args).await;
        assert!(result.is_error, "{tool}");
        assert!(
            text(&result).contains("at least 1"),
            "{tool}: {}",
            text(&result)
        );
    }
}

#[tokio::test]
async fn a_breakpoint_location_is_a_res_path_inside_the_project() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let manager = manager_in(project.path(), common::sleeping_godot(tools.path()));
    let _run = start_fake_run(&manager, project.path()).await;
    for bad in [
        "res://../x.gd:1",
        "res://a/../../x.gd:3",
        "/etc/passwd.gd:1",
        "C:/x/y.gd:1",
        "a.gd:1",
        "res://a.gd:0",
        "res://a.gd",
    ] {
        let result = manager
            .clone()
            .call_tool(
                "godot_debug_breakpoints",
                json!({"action": "add", "breakpoint": bad}),
            )
            .await;
        assert!(result.is_error, "{bad}: {}", text(&result));
        assert!(text(&result).contains("res://"), "{bad}: {}", text(&result));
    }
    let listed = manager
        .clone()
        .call_tool("godot_debug_breakpoints", json!({"action": "list"}))
        .await;
    assert!(!listed.is_error, "{}", text(&listed));
    assert_eq!(script_answer(&listed)["breakpoints"], json!([]));

    let refused_at_start = manager
        .clone()
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "headless": true, "project_path": project.path(),
                   "breakpoints": ["res://../x.gd:1"]}),
        )
        .await;
    assert!(refused_at_start.is_error, "{}", text(&refused_at_start));
}

#[tokio::test]
async fn create_script_accepts_script_path_and_names_both_when_neither_is_given() {
    let project = project_dir();
    let made = call(
        "godot_create_script",
        json!({"script_path": "res://by_new_name.gd", "project_path": project.path()}),
    )
    .await;
    assert!(!made.is_error, "{}", text(&made));
    assert!(project.path().join("by_new_name.gd").is_file());

    let neither = call(
        "godot_create_script",
        json!({"project_path": project.path()}),
    )
    .await;
    assert!(neither.is_error);
    let message = text(&neither);
    assert!(
        message.contains("script_path") && message.contains("file_path"),
        "{message}"
    );
}

// TL-7: hints by failure class, and project files named by their res:// path.

#[tokio::test]
async fn each_failure_class_gets_its_own_hint_and_never_the_generic_one() {
    use common::{MockBridge, Reply};
    let cases: &[(&str, &str)] = &[
        (
            r#"{"code":"DENIED","message":"Refusing to set 'script'."}"#,
            "by design",
        ),
        (
            r#"{"code":"UNSUPPORTED","message":"This game is headless, so there is no image to capture."}"#,
            "start the game",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"Node not found at 'Player'."}"#,
            "godot_game_tree",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"Property 'spede' does not exist."}"#,
            "godot_game_get",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"Node 'Clock' has no signal 'nope'."}"#,
            "godot_game_signals",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"Node 'Clock' has no method 'nope'."}"#,
            "methods: true",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"No baseline named 'nope' is saved in this run."}"#,
            "save_baseline",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"The project registered no command named 'nope'."}"#,
            "adapter.commands",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"Timed out waiting for 'ready' after 2 game seconds."}"#,
            "Wait longer",
        ),
        (
            r#"{"code":"NOT_FOUND","message":"The script res://t.gd has no function go()."}"#,
            "function the script has",
        ),
        (
            r#"{"code":"GODOT_ERROR","message":"Method 'go' raised a script error: Nil."}"#,
            "stack",
        ),
        (
            "No node was added. Unknown property 'nope' on Node2D",
            "godot_get_node_properties",
        ),
        (
            "No properties were changed. position: expected Vector2 but got String (\"left\")",
            "godot_get_node_properties",
        ),
        (
            r#"{"code":"BAD_PARAMS","message":"steps[0]: unknown type 'action'."}"#,
            "inputSchema",
        ),
        (
            "res://a.gd has unsaved changes in the script editor. Save it in the editor, or discard the changes.",
            "Save the script",
        ),
        (
            "The editor's text of res://a.gd differs from the file on disk. Save or reload it in the editor.",
            "reload",
        ),
        (
            "The script editor's state for res://a.gd cannot be matched (the editor lists 2 open scripts but 1 script tabs).",
            "Close the extra tabs",
        ),
        ("Failed to save resource: Can't open", "folder"),
        (
            "This setting expects a int; a value of another type is not stored.",
            "type the setting already has",
        ),
        ("File already exists: res://a.tres", "another path"),
    ];
    for (message, expected) in cases {
        let message = message.to_string();
        let bridge = MockBridge::start(move |_| Reply::Err(message.clone())).await;
        let manager = Arc::new(ToolManager::new(
            BridgeClient::new(bridge.port),
            CliRunner::new(PathBuf::from("unused-godot")),
        ));
        let result = manager
            .clone()
            .call_tool("godot_get_scene_tree", json!({}))
            .await;
        let shown = text(&result);
        assert!(result.is_error, "{shown}");
        assert!(
            shown.contains(expected),
            "expected {expected:?} in: {shown}"
        );
        assert!(
            !shown.contains("Correct the arguments"),
            "generic hint used: {shown}"
        );
    }
}

/// The answer of `tool` when the editor refuses every command with `reply`.
async fn refused_by_editor(
    tool: &str,
    reply: impl Fn() -> common::Reply + Send + Sync + 'static,
) -> Value {
    let bridge = common::MockBridge::start(move |_| reply()).await;
    let result = editor_manager(&bridge).call_tool(tool, json!({})).await;
    assert!(result.is_error, "{}", text(&result));
    serde_json::to_value(&result).expect("serialize result")
}

#[tokio::test]
async fn an_editor_error_code_chooses_the_hint_whatever_the_message_says() {
    use common::Reply;
    // Messages reworded so that no substring of the old ones is left: the code alone decides.
    let cases: &[(&'static str, &str, &str)] = &[
        ("NOT_FOUND", "Kein Knoten unter X", "godot_get_scene_tree"),
        ("UNAUTHORIZED", "Token rejected", "GODOT_MCP_TOKEN"),
        ("NO_SCENE", "Nothing is being edited", "godot_open_scene"),
        ("EXISTS", "res://a.tres is taken", "another path"),
        ("WRITE_FAILED", "Disk said no", "writable"),
        (
            "SETTING_TYPE",
            "Wrong kind of value",
            "type the setting already has",
        ),
        (
            "BAD_PARAMS",
            "Parameter 'node_path' must be of type String, got int",
            "inputSchema",
        ),
    ];
    for (code, message, expected) in cases {
        let message = message.to_string();
        let shown = message.clone();
        let answer = refused_by_editor("godot_get_scene_tree", move || {
            Reply::ErrCode(code, message.clone())
        })
        .await;
        let text = answer["content"][0]["text"].as_str().unwrap_or_default();
        assert!(text.starts_with(&format!("Error: {shown}")), "{text}");
        assert!(
            text.contains(expected),
            "{code}: expected {expected:?} in: {text}"
        );
        assert!(!text.contains("Correct the arguments"), "{code}: {text}");
        assert_eq!(
            answer["structuredContent"],
            json!({"error": {"code": code, "message": shown}}),
            "{code}"
        );
    }
}

#[tokio::test]
async fn an_editor_error_code_this_server_does_not_know_keeps_the_hint_of_its_message() {
    let answer = refused_by_editor("godot_get_scene_tree", || {
        common::Reply::ErrCode("SOMETHING_NEW", "File already exists: res://a.tres".into())
    })
    .await;
    let text = answer["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("another path"), "{text}");
    assert_eq!(
        answer["structuredContent"]["error"]["code"],
        "SOMETHING_NEW"
    );
}

#[tokio::test]
async fn an_older_addon_without_codes_gets_hints_from_the_message_and_no_structured_error() {
    let answer = refused_by_editor("godot_get_scene_tree", || {
        common::Reply::Err("Node not found at path: X".into())
    })
    .await;
    let text = answer["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("godot_get_scene_tree"), "{text}");
    // A code guessed from English words is not an API: only a code the addon sent is given.
    assert!(answer.get("structuredContent").is_none(), "{answer}");
}

#[tokio::test]
async fn a_running_games_failure_code_is_given_in_structured_content() {
    let answer = refused_by_editor("godot_get_scene_tree", || {
        common::Reply::Err(
            r#"{"code":"DENIED","message":"Refusing to set 'script'.","data":{"property":"script"}}"#
                .into(),
        )
    })
    .await;
    assert_eq!(
        answer["structuredContent"],
        json!({"error": {
            "code": "DENIED",
            "message": "Refusing to set 'script'.",
            "data": {"property": "script"}
        }})
    );
    let text = answer["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("by design"), "{text}");
}

#[tokio::test]
async fn an_unreachable_editor_is_given_as_a_code() {
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(free_port()),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = manager.call_tool("godot_get_scene_tree", json!({})).await;
    assert!(result.is_error);
    assert_eq!(
        result.error_code(),
        Some("BRIDGE_UNAVAILABLE"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn a_game_tool_without_any_game_says_that_no_game_runs() {
    for (tool, arguments) in [
        ("godot_game_tree", json!({})),
        (
            "godot_game_get",
            json!({"path": ".", "properties": ["name"]}),
        ),
    ] {
        let result = call(tool, arguments).await;
        let message = text(&result);
        assert_eq!(result.error_code(), Some("NO_GAME"), "{message}");
        assert!(message.contains("No game is running"), "{message}");
        assert!(message.contains("godot_run_project"), "{message}");
    }
    // A call that names the editor asks about the editor.
    let result = call("godot_game_tree", json!({"run_id": "editor"})).await;
    assert_eq!(result.error_code(), Some("BRIDGE_UNAVAILABLE"));
}

#[tokio::test]
async fn a_coded_unknown_command_still_names_the_addon_update() {
    let project = project_dir();
    let addon = project.path().join("addons/godot_mcp");
    std::fs::create_dir_all(&addon).expect("addon dir");
    std::fs::write(
        addon.join("plugin.cfg"),
        "[plugin]\n\nname=\"Godot MCP Bridge\"\nversion=\"0.11.1-dev+godot.4.8\"\nscript=\"plugin.gd\"\n",
    )
    .expect("old manifest");
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = common::MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => common::Reply::Ok(json!({"project_dir": dir})),
        Some(other) => {
            common::Reply::ErrCode("UNKNOWN_COMMAND", format!("Unknown command type: {other}"))
        }
        None => common::Reply::Ok(json!({})),
    })
    .await;
    let result = editor_manager(&bridge)
        .call_tool("godot_get_scene_tree", json!({}))
        .await;
    let message = text(&result);
    assert!(message.contains("0.11.1-dev+godot.4.8"), "{message}");
    assert!(message.contains("godot_update_addon"), "{message}");
    assert_eq!(result.error_code(), Some("UNKNOWN_COMMAND"));
}

#[tokio::test]
async fn a_godot_executable_that_cannot_run_names_godot_path_not_syntax() {
    let project = project_dir();
    write_script(project.path(), "ok.gd", b"extends Node\n");
    let cwd = tempfile::tempdir().expect("working dir");
    // A language server already listening must not answer this: the check is the missing binary.
    let tools = Arc::new(
        ToolManager::new(
            BridgeClient::new(free_port()),
            CliRunner::new(PathBuf::from("godot-binary-that-does-not-exist")),
        )
        .with_working_dir(cwd.path().to_path_buf())
        .with_lsp_port(free_port()),
    );
    let result = tools
        .call_tool(
            "godot_validate_script",
            json!({"script_path": "res://ok.gd", "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    let shown = text(&result);
    assert!(shown.contains("GODOT_PATH"), "{shown}");
    assert!(!shown.contains("syntax"), "{shown}");
}

#[tokio::test]
async fn a_setting_of_the_wrong_type_does_not_get_the_key_example_as_its_hint() {
    let project = project_dir();
    std::fs::write(
        project.path().join("project.godot"),
        "config_version=5\n\n[application]\n\nconfig/name=\"Old\"\n",
    )
    .expect("project.godot");
    let wrong = call(
        "godot_set_project_setting",
        json!({"key": "application/config/name", "value": 5, "project_path": project.path()}),
    )
    .await;
    assert!(wrong.is_error);
    assert!(
        text(&wrong).contains("type the setting already has"),
        "{}",
        text(&wrong)
    );
    assert!(!text(&wrong).contains("Use a key like"), "{}", text(&wrong));
}

#[tokio::test]
async fn errors_name_project_files_by_their_res_path() {
    let project = project_dir();
    let dir = project.path().to_string_lossy().to_string();
    let args = |tool: &str| match tool {
        "godot_create_script" => {
            json!({"script_path": "res://keep.gd", "project_path": project.path()})
        }
        "godot_create_scene" => {
            json!({"scene_path": "res://keep.tscn", "project_path": project.path()})
        }
        _ => {
            json!({"resource_path": "res://keep.tres", "class_name": "Curve", "project_path": project.path()})
        }
    };
    for (tool, file) in [
        ("godot_create_script", "keep.gd"),
        ("godot_create_scene", "keep.tscn"),
        ("godot_create_resource", "keep.tres"),
    ] {
        std::fs::write(project.path().join(file), "x").expect("seed");
        let refused = call_classified(tool, args(tool)).await;
        assert!(refused.is_error, "{tool}");
        let shown = text(&refused);
        assert!(shown.contains(&format!("res://{file}")), "{tool}: {shown}");
        assert!(!shown.contains(&dir), "{tool} shows the host path: {shown}");
    }
    let missing = call(
        "godot_validate_script",
        json!({"script_path": "res://nope.gd", "project_path": project.path()}),
    )
    .await;
    assert!(
        text(&missing).contains("res://nope.gd"),
        "{}",
        text(&missing)
    );
    assert!(!text(&missing).contains(&dir), "{}", text(&missing));
}

// CA-11: the file fallbacks accept what the editor accepts.

#[tokio::test]
async fn the_fallbacks_refuse_a_class_the_engine_cannot_use_and_write_no_file() {
    let project = project_dir();
    let scene_with = |class: &str, name: &str| json!({"scene_path": format!("res://{name}.tscn"), "root_type": class, "project_path": project.path()});
    let resource_with = |class: &str, name: &str| json!({"resource_path": format!("res://{name}.tres"), "class_name": class, "project_path": project.path()});

    for (class, name) in [("Resource", "bad_scene"), ("Nope", "unknown_scene")] {
        let refused = call_classified("godot_create_scene", scene_with(class, name)).await;
        assert!(refused.is_error, "{class}: {}", text(&refused));
        assert!(text(&refused).contains("not a Node"), "{}", text(&refused));
        assert_eq!(
            text(&refused).contains("no such class"),
            class == "Nope",
            "{class}: {}",
            text(&refused)
        );
        assert!(
            !project.path().join(format!("{name}.tscn")).exists(),
            "{class}"
        );
    }
    for (class, name) in [("Node", "bad_resource"), ("Nope", "unknown_resource")] {
        let refused = call_classified("godot_create_resource", resource_with(class, name)).await;
        assert!(refused.is_error, "{class}: {}", text(&refused));
        assert!(
            text(&refused).contains("Unknown resource class"),
            "{}",
            text(&refused)
        );
        assert!(
            !project.path().join(format!("{name}.tres")).exists(),
            "{class}"
        );
    }
    let scene = call_classified("godot_create_scene", scene_with("Node3D", "good_scene")).await;
    assert!(!scene.is_error, "{}", text(&scene));
    let resource = call_classified(
        "godot_create_resource",
        resource_with("Gradient", "good_resource"),
    )
    .await;
    assert!(!resource.is_error, "{}", text(&resource));

    // An engine that cannot run is not a reason to write a file that may not load.
    let unrunnable = call(
        "godot_create_scene",
        json!({"scene_path": "res://unchecked.tscn", "project_path": project.path()}),
    )
    .await;
    assert!(unrunnable.is_error);
    assert!(
        text(&unrunnable).contains("GODOT_PATH"),
        "{}",
        text(&unrunnable)
    );
    assert!(!project.path().join("unchecked.tscn").exists());
}

#[tokio::test]
async fn a_root_name_is_data_in_the_file_fallback_as_it_is_in_the_editor() {
    let project = project_dir();
    // (requested, the name Godot's `Node.name` keeps, how Godot's scene writer quotes it)
    for (index, (name, kept, written)) in [
        ("with space", "with space", "\"with space\""),
        ("bad name!", "bad name!", "\"bad name!\""),
        ("a.b:c@d/e%f", "a_b_c_d_e_f", "\"a_b_c_d_e_f\""),
        ("quote\"inside", "quote_inside", "\"quote_inside\""),
        ("new\nline", "new\nline", "\"new\\nline\""),
        ("Root\\", "Root\\", "\"Root\\\\\""),
        ("Q\\\"R", "Q\\_R", "\"Q\\\\_R\""),
        ("C[D]E", "C[D]E", "\"C[D]E\""),
        ("tab\tctl\u{1}", "tab\tctl\u{1}", "\"tab\\tctl\\u0001\""),
        ("", "Root", "\"Root\""),
    ]
    .into_iter()
    .enumerate()
    {
        let file = format!("n_{index}.tscn");
        let made = call_classified(
            "godot_create_scene",
            json!({"scene_path": format!("res://{file}"), "root_name": name,
                   "project_path": project.path()}),
        )
        .await;
        assert!(!made.is_error, "{name:?}: {}", text(&made));
        assert_eq!(script_answer(&made)["root_name"], kept, "{name:?}");
        let body = std::fs::read_to_string(project.path().join(&file)).expect("scene");
        assert!(
            body.contains(&format!("[node name={written} type=\"Node2D\"]")),
            "{name:?}: {body}"
        );
        assert_eq!(
            body.matches("[node").count(),
            1,
            "{name:?} added a node: {body}"
        );
    }
}

#[tokio::test]
async fn a_setting_key_with_a_dot_segment_is_refused_and_the_settings_answer_matches_the_editors() {
    let project = project_dir();
    std::fs::write(
        project.path().join("project.godot"),
        "config_version=5\n\n[application]\n\nconfig/name=\"Open\"\n\n[simqa]\n\nanswer=42\nflag=true\n",
    )
    .expect("project.godot");
    for key in ["simqa/../evil", "simqa/./x", "../x/y", "simqa/a/../b"] {
        let refused = call(
            "godot_set_project_setting",
            json!({"key": key, "value": 1, "project_path": project.path()}),
        )
        .await;
        assert!(refused.is_error, "{key}: {}", text(&refused));
    }
    let after = std::fs::read_to_string(project.path().join("project.godot")).expect("project");
    assert!(!after.contains("evil") && !after.contains("../"), "{after}");

    let settings = call(
        "godot_get_project_settings",
        json!({"prefix": "", "project_path": project.path()}),
    )
    .await;
    let answer = script_answer(&settings);
    assert_eq!(
        answer["settings"]["application/config/name"], "Open",
        "{answer}"
    );
    assert_eq!(answer["settings"]["simqa/answer"], "42", "{answer}");
    assert_eq!(answer["settings"]["simqa/flag"], "true", "{answer}");
    assert_eq!(answer["truncated"], false, "{answer}");
    assert_eq!(answer["source"], "project.godot", "{answer}");
}

#[tokio::test]
async fn run_script_refuses_a_path_outside_the_project_and_a_bad_timeout() {
    let project = project_dir();
    write_script(project.path(), "ok.gd", b"extends SceneTree\n");
    let tools = manager_in(
        project.path(),
        PathBuf::from("godot-binary-that-does-not-exist"),
    );
    let outside_path = std::env::temp_dir().join("godot-mcp-outside-script.gd");
    std::fs::write(&outside_path, b"extends SceneTree\n").expect("outside script");
    let outside = call_with(
        &tools,
        json!({
            "script": outside_path,
            "project_path": project.path()
        }),
    )
    .await;
    assert!(outside.is_error, "{}", text(&outside));
    assert!(
        text(&outside).contains("outside the project"),
        "{}",
        text(&outside)
    );
    let too_long = call_with(
        &tools,
        json!({
            "script": "ok.gd",
            "project_path": project.path(),
            "timeout_seconds": 3601
        }),
    )
    .await;
    assert!(text(&too_long).contains("3600"), "{}", text(&too_long));
}

#[tokio::test]
async fn run_script_timeout_returns_every_line_written_before_the_kill() {
    let project = project_dir();
    write_script(project.path(), "lines.gd", b"extends SceneTree\n");
    let tools = manager_in(project.path(), scripted_godot(project.path()));
    let answer = call_with(
        &tools,
        json!({"script": "lines.gd", "project_path": project.path(), "timeout_seconds": 2}),
    )
    .await;
    assert!(answer.is_error, "{}", text(&answer));
    let answer_text = text(&answer);
    assert!(answer_text.contains("\"timed_out\": true"), "{answer_text}");
    let body = run_script_body(&answer_text);
    let stdout = body["stdout"].as_str().expect("stdout");
    let lines: Vec<&str> = stdout.lines().map(str::trim).collect();
    for index in 1..=200 {
        assert!(
            lines.contains(&format!("out line {index}").as_str()),
            "{stdout}"
        );
    }
    let stderr = body["stderr"].as_str().expect("stderr");
    assert!(
        stderr.contains("err line 1") && stderr.contains("err line 50"),
        "{stderr}"
    );
    assert!(body["stdout_log"].is_null(), "{body}");
    assert!(
        !project.path().join(".godot/godot-mcp").exists(),
        "a run that fits the answer writes no log"
    );
}

#[tokio::test]
async fn run_script_timeout_says_why_a_script_that_printed_nothing_has_no_output() {
    let project = project_dir();
    write_script(project.path(), "quiet.gd", b"extends SceneTree\n");
    let tools = manager_in(project.path(), common::sleeping_godot(project.path()));
    let answer = call_with(
        &tools,
        json!({"script": "quiet.gd", "project_path": project.path(), "timeout_seconds": 1}),
    )
    .await;
    let answer_text = text(&answer);
    assert!(answer.is_error, "{answer_text}");
    assert!(
        answer_text.contains("printed nothing before the kill")
            && answer_text.contains("print each result as it is made"),
        "{answer_text}"
    );
    assert!(!answer_text.contains("(no output)"), "{answer_text}");
    assert_eq!(run_script_body(&answer_text)["stdout_buffered"], false);
}

#[tokio::test]
async fn run_script_timeout_names_a_project_that_buffers_stdout() {
    let project = project_dir();
    std::fs::write(
        project.path().join("project.godot"),
        "config_version=5\n\n[application]\n\nconfig/name=\"Test\"\nrun/flush_stdout_on_print.debug=false\n",
    )
    .expect("project");
    write_script(project.path(), "hang.gd", b"extends SceneTree\n");
    let tools = manager_in(project.path(), scripted_godot(project.path()));
    let answer_text = text(
        &call_with(
            &tools,
            json!({"script": "hang.gd", "project_path": project.path(), "timeout_seconds": 1}),
        )
        .await,
    );
    // Godot on Windows flushes every line, so nothing is lost there whatever the setting says.
    let buffered = !cfg!(windows);
    assert_eq!(run_script_body(&answer_text)["stdout_buffered"], buffered);
    assert_eq!(
        answer_text.contains("flush_stdout_on_print.debug") && answer_text.contains("printerr()"),
        buffered,
        "{answer_text}"
    );
}

#[tokio::test]
async fn run_script_keeps_a_stream_that_outgrows_the_answer_in_a_log() {
    let project = project_dir();
    write_script(project.path(), "spill.gd", b"extends SceneTree\n");
    let tools = manager_in(project.path(), scripted_godot(project.path()));
    let answer = call_with(
        &tools,
        json!({"script": "spill.gd", "project_path": project.path(), "timeout_seconds": 60}),
    )
    .await;
    let answer_text = text(&answer);
    let body = run_script_body(&answer_text);
    let stdout = body["stdout"].as_str().expect("stdout");
    assert!(stdout.contains("spill line 6000"), "tail lost");
    assert!(
        !stdout.contains("spill line 1 with"),
        "the answer is bounded"
    );
    let bytes = body["stdout_bytes"].as_u64().expect("stdout_bytes");
    assert!(bytes > 128 * 1024, "{bytes}");
    let log = body["stdout_log"].as_str().expect("stdout_log");
    assert!(log.contains("script-run.stdout.log"), "{log}");
    assert!(
        answer_text.contains("script-run.stdout.log"),
        "{answer_text}"
    );
    let whole = std::fs::read_to_string(log).expect("log");
    assert_eq!(whole.len() as u64, bytes);
    assert!(
        whole.contains("spill line 1 with"),
        "the head of the stream"
    );
    assert!(whole.contains("spill line 6000"), "the end of the stream");

    // The next run that fits the answer leaves no stale log behind.
    write_script(project.path(), "boom.gd", b"extends SceneTree\n");
    let next = call_with(
        &tools,
        json!({"script": "boom.gd", "project_path": project.path()}),
    )
    .await;
    assert!(run_script_body(&text(&next))["stdout_log"].is_null());
    assert!(!std::path::Path::new(log).exists(), "stale log kept");
}

/// The JSON document of a `godot_run_script` answer, without the hints around it.
fn run_script_body(answer: &str) -> Value {
    let start = answer.find("{\n").expect("answer body");
    let end = answer.rfind("\n}").expect("answer body") + 2;
    serde_json::from_str(&answer[start..end]).expect("answer body parses")
}

#[tokio::test]
async fn run_script_passes_fixed_fps_to_godot_only_when_asked() {
    let project = project_dir();
    write_script(
        project.path(),
        "boom.gd",
        b"extends SceneTree\nfunc _initialize():\n\tquit()\n",
    );
    let godot = scripted_godot(project.path());
    let tools = manager_in(project.path(), godot);

    let fast = text(
        &call_with(
            &tools,
            json!({"script": "boom.gd", "project_path": project.path(), "fixed_fps": 60}),
        )
        .await,
    );
    assert!(fast.contains("--headless --fixed-fps 60 --path"), "{fast}");
    assert!(fast.contains("\"fixed_fps\": 60"), "{fast}");

    let real_time = text(
        &call_with(
            &tools,
            json!({"script": "boom.gd", "project_path": project.path()}),
        )
        .await,
    );
    assert!(!real_time.contains("--fixed-fps"), "{real_time}");
    assert!(!real_time.contains("\"fixed_fps\""), "{real_time}");
}

#[tokio::test]
async fn run_script_refuses_a_fixed_fps_that_is_not_a_whole_number_in_range() {
    let project = project_dir();
    write_script(project.path(), "ok.gd", b"extends SceneTree\n");
    let godot = project.path().join("godot-binary-that-does-not-exist");
    let tools = manager_in(project.path(), godot);
    for bad in [json!(0), json!(1001), json!(-60), json!(1.5), json!("60")] {
        let answer = call_with(
            &tools,
            json!({"script": "ok.gd", "project_path": project.path(), "fixed_fps": bad}),
        )
        .await;
        assert!(answer.is_error, "{bad}: {}", text(&answer));
        assert!(
            text(&answer).contains("fixed_fps"),
            "{bad}: {}",
            text(&answer)
        );
    }
}

#[tokio::test]
async fn run_script_timeout_names_fixed_fps_unless_it_was_used() {
    let project = project_dir();
    write_script(project.path(), "hang.gd", b"extends SceneTree\n");
    let godot = scripted_godot(project.path());
    let tools = manager_in(project.path(), godot);
    let hint = "pass fixed_fps: 60";
    let real_time = text(
        &call_with(
            &tools,
            json!({"script": "hang.gd", "project_path": project.path(), "timeout_seconds": 1}),
        )
        .await,
    );
    assert!(real_time.contains(hint), "{real_time}");
    let fast = text(
        &call_with(
            &tools,
            json!({
                "script": "hang.gd",
                "project_path": project.path(),
                "timeout_seconds": 1,
                "fixed_fps": 60
            }),
        )
        .await,
    );
    assert!(!fast.contains(hint), "{fast}");
}

#[tokio::test]
async fn run_script_parses_script_errors_and_kills_a_hang() {
    let project = project_dir();
    write_script(
        project.path(),
        "boom.gd",
        b"extends SceneTree\nfunc _initialize():\n\tassert(false)\n",
    );
    write_script(
        project.path(),
        "hang.gd",
        b"extends SceneTree\nfunc _initialize():\n\tprint('HANGING')\n",
    );
    let godot = scripted_godot(project.path());
    let tools = manager_in(project.path(), godot);

    let failed = call_with(
        &tools,
        json!({
            "script": "boom.gd",
            "project_path": project.path(),
            "user_args": ["--from-test"],
            "timeout_seconds": 10
        }),
    )
    .await;
    assert!(failed.is_error, "{}", text(&failed));
    let failed_text = text(&failed);
    assert!(
        failed_text.contains("res://scripts/boom.gd") && failed_text.contains("\"line\": 4"),
        "{failed_text}"
    );
    assert!(failed_text.contains("exit_code"), "{failed_text}");
    assert!(
        failed_text.contains("--from-test"),
        "user args were not passed after --: {failed_text}"
    );

    let started = std::time::Instant::now();
    let hung = call_with(
        &tools,
        json!({
            "script": "hang.gd",
            "project_path": project.path(),
            "timeout_seconds": 1
        }),
    )
    .await;
    // The stand-in hangs for about 30 s; the rest is room for a busy machine.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "the hang was not killed"
    );
    assert!(hung.is_error, "{}", text(&hung));
    let hung_text = text(&hung);
    assert!(
        hung_text.contains("killed the process tree") && hung_text.contains("HANGING"),
        "{hung_text}"
    );
    assert!(hung_text.contains("\"timed_out\": true"), "{hung_text}");

    write_script(
        project.path(),
        "idle.gd",
        b"extends SceneTree\nfunc _init():\n\tpass\n",
    );
    let started_idle = std::time::Instant::now();
    let idle = call_with(
        &tools,
        json!({
            "script": "idle.gd",
            "project_path": project.path(),
            "timeout_seconds": 30
        }),
    )
    .await;
    assert!(
        started_idle.elapsed() < std::time::Duration::from_secs(15),
        "a SCRIPT ERROR that leaves the process idle waited out the timeout ({:?})",
        started_idle.elapsed()
    );
    let idle_text = text(&idle);
    assert!(idle.is_error, "{idle_text}");
    assert!(
        idle_text.contains("main loop was idle") && idle_text.contains("res://idle.gd"),
        "{idle_text}"
    );
    assert!(idle_text.contains("\"line\": 3"), "{idle_text}");
    assert!(
        idle_text.contains("\"timed_out\": false") && idle_text.contains("\"stopped_idle\": true"),
        "{idle_text}"
    );
}

#[tokio::test]
async fn run_script_refuses_a_script_that_does_not_extend_scene_tree_before_starting_godot() {
    let project = project_dir();
    let root = project.path();
    std::fs::create_dir_all(root.join(".godot")).unwrap();
    std::fs::write(
        root.join(".godot/global_script_class_cache.cfg"),
        "list=[{\n\"base\": &\"Node\",\n\"class\": &\"Pond\",\n\"icon\": \"\",\n\"language\": &\"GDScript\",\n\"path\": \"res://pond.gd\"\n}, {\n\"base\": &\"SceneTree\",\n\"class\": &\"Checker\",\n\"icon\": \"\",\n\"language\": &\"GDScript\",\n\"path\": \"res://checker.gd\"\n}]\n",
    )
    .unwrap();
    write_script(root, "pond.gd", b"class_name Pond\nextends Node\n");
    write_script(
        root,
        "checker.gd",
        b"class_name Checker extends SceneTree\n",
    );
    write_script(root, "node_base.gd", b"extends Node2D\n");
    write_script(root, "tree_base.gd", b"@tool\nextends SceneTree\n");
    // The binary does not exist, so a script that gets past the check fails to start instead.
    let tools = manager_in(root, PathBuf::from("godot-binary-that-does-not-exist"));
    let refused = [
        (
            "node.gd",
            "extends Node\nfunc _init():\n\tprint('hi')\n",
            "Node",
        ),
        (
            "bare.gd",
            "# Patches a shader.\nfunc _init():\n\tpass\n",
            "no extends",
        ),
        (
            "tool.gd",
            "@tool\n@icon(\"res://icon.svg\")\nextends Control\n",
            "Control",
        ),
        ("by_path.gd", "extends \"res://node_base.gd\"\n", "Node2D"),
        ("by_class.gd", "extends Pond\n", "Node"),
        ("unknown.gd", "extends Frog\n", "Frog"),
    ];
    for (name, source, base) in refused {
        write_script(root, name, source.as_bytes());
        let result = call_with(&tools, json!({"script": name, "project_path": root})).await;
        let body = text(&result);
        assert!(result.is_error, "{name}: {body}");
        assert!(
            body.contains(&format!("res://{name}"))
                && body.contains(base)
                && body.contains("SceneTree or MainLoop")
                && !body.contains("Failed to run the script"),
            "{name} was not refused before Godot started: {body}"
        );
    }
    let accepted = [
        ("tree.gd", "## Runs once.\nextends SceneTree\n"),
        ("loop.gd", "extends MainLoop\n"),
        ("named.gd", "class_name Named extends SceneTree\n"),
        ("chain_path.gd", "extends \"tree_base.gd\"\n"),
        ("chain_class.gd", "extends Checker\n"),
        ("inner.gd", "extends \"res://tree_base.gd\".Inner\n"),
    ];
    for (name, source) in accepted {
        write_script(root, name, source.as_bytes());
        let result = call_with(&tools, json!({"script": name, "project_path": root})).await;
        let body = text(&result);
        assert!(
            body.contains("Failed to run the script"),
            "{name} was refused by the base class check: {body}"
        );
    }
}

const POND_EDITOR_SAVED: &str = "[gd_scene load_steps=2 format=3 uid=\"uid://cpond\"]\n\n[ext_resource type=\"Shader\" uid=\"uid://dshader\" path=\"res://water.gdshader\" id=\"1_a\"]\n\n[sub_resource type=\"ShaderMaterial\" id=\"ShaderMaterial_a\"]\nshader = ExtResource(\"1_a\")\nshader_parameter/speed = 2.0\n\n[node name=\"Pond\" type=\"Node3D\"]\n";

/// What Godot 4.8 writes for the same scene after a headless load, edit and save.
const POND_HEADLESS_SAVED: &str = "[gd_scene format=3]\n\n[ext_resource type=\"Shader\" path=\"res://water.gdshader\" id=\"1_a\"]\n\n[sub_resource type=\"ShaderMaterial\" id=\"ShaderMaterial_a\"]\nshader = ExtResource(\"1_a\")\nshader_parameter/tint = null\nshader_parameter/speed = 3.0\n\n[node name=\"Pond\" type=\"Node3D\" unique_id=1]\n";

fn pond_project() -> tempfile::TempDir {
    let project = project_dir();
    let root = project.path();
    std::fs::write(root.join("water.gdshader.uid"), "uid://dshader\n").expect("uid");
    std::fs::write(root.join("pond.tscn"), POND_EDITOR_SAVED).expect("scene");
    std::fs::write(root.join("headless.txt"), POND_HEADLESS_SAVED).expect("headless output");
    write_script(root, "edit.gd", b"extends SceneTree\n");
    write_script(root, "lock.gd", b"extends SceneTree\n");
    write_script(root, "quiet.gd", b"extends SceneTree\n");
    project
}

fn answer_body(answer: &str) -> Value {
    serde_json::from_str(&answer[answer.find('{').expect("json")..])
        .expect("answer is JSON after any warning line")
}

#[tokio::test]
async fn run_script_writes_back_the_uids_a_headless_save_dropped() {
    let project = pond_project();
    let root = project.path();
    let tools = manager_in(root, saving_godot(root));

    let quiet = call_with(&tools, json!({"script": "quiet.gd", "project_path": root})).await;
    let quiet_text = text(&quiet);
    assert!(!quiet.is_error, "{quiet_text}");
    let body = answer_body(&quiet_text);
    assert_eq!(body["resource_repairs"], json!([]), "{quiet_text}");
    assert_eq!(body["resource_damage"], json!([]), "{quiet_text}");
    assert!(!quiet_text.contains("WARNING"), "{quiet_text}");

    let saved = call_with(&tools, json!({"script": "edit.gd", "project_path": root})).await;
    let saved_text = text(&saved);
    assert!(!saved.is_error, "{saved_text}");
    assert!(!saved_text.contains("WARNING"), "{saved_text}");
    let body = answer_body(&saved_text);
    assert_eq!(
        body["resource_repairs"],
        json!([{
            "path": "res://pond.tscn",
            "uid": "uid://cpond",
            "new_uid": false,
            "ext_resource_uids_restored": 1,
            "removed_null_shader_parameters": ["tint"],
        }])
    );
    assert_eq!(body["resource_repairs_total"], 1, "{saved_text}");
    assert_eq!(body["resource_damage"], json!([]), "{saved_text}");
    assert_eq!(
        body["editor_refresh"],
        Value::Null,
        "no editor is connected"
    );
    assert!(
        body["summary"].as_str().is_some_and(|summary| summary
            .contains("repaired 1 file, res://pond.tscn: 1 uid written back, 1 ext_resource uid restored, 1 null shader parameter removed; resource_repairs lists them.")),
        "{saved_text}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("pond.tscn")).expect("pond"),
        POND_HEADLESS_SAVED
            .replace(
                "[gd_scene format=3]",
                "[gd_scene format=3 uid=\"uid://cpond\"]"
            )
            .replace(
                "type=\"Shader\" path",
                "type=\"Shader\" uid=\"uid://dshader\" path"
            )
            .replace("shader_parameter/tint = null\n", "")
    );
}

/// A script that saves many scenes gets a short answer: the summary counts the repairs and names
/// a few, and resource_repairs lists the first ones with the total.
#[tokio::test]
async fn run_script_keeps_the_answer_short_when_it_repairs_many_files() {
    let project = pond_project();
    let root = project.path();
    write_script(root, "many.gd", b"extends SceneTree\n");
    let tools = manager_in(root, saving_godot(root));

    let run = call_with(&tools, json!({"script": "many.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "{run_text}");
    let body = answer_body(&run_text);
    assert_eq!(body["resource_repairs_total"], 25, "{run_text}");
    let repairs = body["resource_repairs"].as_array().expect("repairs");
    assert_eq!(repairs.len(), 20, "{run_text}");
    let first = &repairs[0];
    assert_eq!(first["path"], "res://many/pond_01.tscn", "{run_text}");
    assert_eq!(first["new_uid"], true, "{run_text}");
    assert!(
        first["uid"]
            .as_str()
            .is_some_and(|uid| uid.starts_with("uid://")),
        "{run_text}"
    );
    assert_eq!(first["ext_resource_uids_restored"], 1, "{run_text}");
    assert_eq!(
        first["removed_null_shader_parameters"],
        json!(["tint"]),
        "{run_text}"
    );
    let summary = body["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("repaired 25 files, among them res://many/pond_01.tscn, res://many/pond_02.tscn, res://many/pond_03.tscn and 22 more: 25 uids written back (25 new), 25 ext_resource uids restored, 25 null shader parameters removed; resource_repairs lists the first 20 of 25 (resource_repairs_total)."),
        "{summary}"
    );
    assert!(!summary.contains("pond_04"), "{summary}");
    assert!(
        run_text.len() < 8_000,
        "{} bytes: {run_text}",
        run_text.len()
    );
}

/// `.godot/uid_cache.bin` as Godot's `ResourceUID::save_to_cache` writes it.
fn uid_cache_bytes(entries: &[(u64, &str)]) -> Vec<u8> {
    let mut bytes = (entries.len() as u32).to_le_bytes().to_vec();
    for (id, path) in entries {
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&(path.len() as u32).to_le_bytes());
        bytes.extend_from_slice(path.as_bytes());
    }
    bytes
}

/// The `(id, path)` entries of a uid cache file.
fn uid_cache_entries(bytes: &[u8]) -> Vec<(u64, String)> {
    let count = u32::from_le_bytes(bytes[0..4].try_into().expect("count"));
    let mut at = 4;
    let mut entries = Vec::new();
    for _ in 0..count {
        let id = u64::from_le_bytes(bytes[at..at + 8].try_into().expect("id"));
        let length =
            u32::from_le_bytes(bytes[at + 8..at + 12].try_into().expect("length")) as usize;
        let path = String::from_utf8(bytes[at + 12..at + 12 + length].to_vec()).expect("path");
        at += 12 + length;
        entries.push((id, path));
    }
    assert_eq!(at, bytes.len(), "no bytes after the entries");
    entries
}

/// Godot's `ResourceUID::text_to_id`.
fn uid_text_to_id(text: &str) -> u64 {
    text.trim_start_matches("uid://")
        .bytes()
        .fold(0u64, |id, byte| {
            let digit = if byte.is_ascii_lowercase() {
                byte - b'a'
            } else {
                byte - b'0' + 25
            };
            id * 34 + u64::from(digit)
        })
        & 0x7FFF_FFFF_FFFF_FFFF
}

/// New files get new uids, and only the editor writes the uid cache: without them in it, the next
/// script that loads the files prints an "invalid UID" warning per reference. With no editor
/// holding the project, the server records them in the cache itself.
#[tokio::test]
async fn run_script_records_the_new_uids_in_the_uid_cache() {
    let project = pond_project();
    let root = project.path();
    write_script(root, "many.gd", b"extends SceneTree\n");
    std::fs::create_dir_all(root.join(".godot")).expect(".godot");
    let shader_id = uid_text_to_id("uid://dshader");
    std::fs::write(
        root.join(".godot/uid_cache.bin"),
        uid_cache_bytes(&[(shader_id, "res://water.gdshader")]),
    )
    .expect("uid cache");
    let tools = manager_in(root, saving_godot(root));

    let run = call_with(&tools, json!({"script": "many.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "{run_text}");
    let body = answer_body(&run_text);
    assert_eq!(
        body["uid_cache"],
        json!({"file": ".godot/uid_cache.bin", "recorded": 25}),
        "{run_text}"
    );
    assert_eq!(body["uid_cache_stale"], Value::Null, "{run_text}");
    assert!(
        body["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("Recorded 25 uids in .godot/uid_cache.bin")),
        "{run_text}"
    );
    let cache =
        uid_cache_entries(&std::fs::read(root.join(".godot/uid_cache.bin")).expect("cache"));
    assert_eq!(cache.len(), 26, "{cache:?}");
    assert_eq!(cache[0], (shader_id, "res://water.gdshader".to_string()));
    for index in 1..=25 {
        let path = format!("res://many/pond_{index:02}.tscn");
        let scene = std::fs::read_to_string(root.join(format!("many/pond_{index:02}.tscn")))
            .expect("scene");
        let uid = scene
            .split("uid=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("header uid");
        assert!(
            cache.contains(&(uid_text_to_id(uid), path.clone())),
            "{path} {uid} in {cache:?}"
        );
    }

    // A second run that rewrites the same files records nothing new.
    let again = call_with(&tools, json!({"script": "edit.gd", "project_path": root})).await;
    let body = answer_body(&text(&again));
    assert_eq!(
        body["uid_cache"]["recorded"], 1,
        "pond.tscn was not in the cache yet"
    );
    let again = call_with(&tools, json!({"script": "edit.gd", "project_path": root})).await;
    let body = answer_body(&text(&again));
    assert_eq!(body["uid_cache"]["recorded"], 0, "{body}");
}

/// A project the editor never scanned has no uid cache; the server does not make one up, and the
/// answer says the uids are not cached and how to fix it.
#[tokio::test]
async fn run_script_reports_a_missing_uid_cache_as_stale() {
    let project = pond_project();
    let root = project.path();
    let tools = manager_in(root, saving_godot(root));

    let run = call_with(&tools, json!({"script": "edit.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "{run_text}");
    let body = answer_body(&run_text);
    assert_eq!(body["uid_cache"], Value::Null, "{run_text}");
    let stale = body["uid_cache_stale"].as_str().expect("uid_cache_stale");
    assert!(stale.contains("no .godot/uid_cache.bin"), "{stale}");
    assert!(stale.contains("godot_resave_resources"), "{stale}");
    assert!(!root.join(".godot/uid_cache.bin").exists());
}

/// An editor that holds the project keeps its own uid cache and refreshes it from the repaired
/// files; the server leaves the file to it.
#[tokio::test]
async fn run_script_leaves_the_uid_cache_to_a_connected_editor() {
    let project = pond_project();
    let root = project.path();
    std::fs::create_dir_all(root.join(".godot")).expect(".godot");
    let cache = uid_cache_bytes(&[(uid_text_to_id("uid://dshader"), "res://water.gdshader")]);
    std::fs::write(root.join(".godot/uid_cache.bin"), &cache).expect("uid cache");
    let (_bridge, tools) =
        manager_with_editor(root, &["resave_resources"], saving_godot(root)).await;

    let run = call_with(&tools, json!({"script": "edit.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "{run_text}");
    let body = answer_body(&run_text);
    assert_eq!(body["resource_repairs_total"], 1, "{run_text}");
    assert_eq!(body["uid_cache"], Value::Null, "{run_text}");
    assert_eq!(body["uid_cache_stale"], Value::Null, "{run_text}");
    assert_eq!(
        std::fs::read(root.join(".godot/uid_cache.bin")).expect("cache"),
        cache
    );
}

/// A script that rewrites a shader with FileAccess leaves no scene to repair, yet the editor still
/// holds the old Shader: saving a scene then pins its old uniform defaults. The server has the
/// connected editor refresh and reload the shader.
#[tokio::test]
async fn run_script_has_the_editor_reload_a_shader_the_script_rewrote() {
    let project = pond_project();
    let root = project.path();
    std::fs::write(
        root.join("water.gdshader"),
        "shader_type spatial;\nuniform float foam_pulse = 0.35;\n",
    )
    .expect("shader");
    std::fs::write(
        root.join("shader.txt"),
        "shader_type spatial;\nuniform float foam_speed = 1.0;\nuniform float foam_pulse = 0.5;\n",
    )
    .expect("new shader");
    write_script(root, "shader.gd", b"extends SceneTree\n");
    let (bridge, tools) =
        manager_with_editor(root, &["resave_resources"], saving_godot(root)).await;

    let run = call_with(&tools, json!({"script": "shader.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "{run_text}");
    let body = answer_body(&run_text);
    assert_eq!(body["resource_repairs"], json!([]), "{run_text}");
    assert_eq!(
        body["editor_refresh"],
        json!({"from_editor": "resave_resources"}),
        "{run_text}"
    );
    let resave = bridge
        .received()
        .into_iter()
        .find(|command| command["type"] == "resave_resources")
        .expect("the editor was asked to refresh");
    assert_eq!(
        resave["params"]["paths"],
        json!(["res://water.gdshader"]),
        "{resave}"
    );
    assert!(
        body["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("reloaded the shaders")),
        "{run_text}"
    );

    // A run that writes nothing does not bother the editor.
    let before = bridge.received().len();
    let quiet = call_with(&tools, json!({"script": "quiet.gd", "project_path": root})).await;
    assert!(!quiet.is_error, "{}", text(&quiet));
    assert!(
        bridge.received()[before..]
            .iter()
            .all(|command| command["type"] != "resave_resources"),
        "{:?}",
        bridge.received()
    );
}

/// Gives `root` a res://art/east.glb whose import cache is an hour older than the source, the
/// way a model regenerated outside Godot leaves it.
fn stale_glb(root: &Path) {
    std::fs::create_dir_all(root.join("art")).expect("art");
    std::fs::create_dir_all(root.join(".godot/imported")).expect("cache dir");
    let cache = root.join(".godot/imported/east.glb-abc.scn");
    std::fs::write(root.join("art/east.glb"), "new model").expect("source");
    std::fs::write(&cache, "old import").expect("cache");
    std::fs::write(
        root.join("art/east.glb.import"),
        "path=\"res://.godot/imported/east.glb-abc.scn\"\n",
    )
    .expect("sidecar");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&cache)
        .and_then(|file| file.set_modified(old))
        .expect("age the cache");
}

#[tokio::test]
async fn run_script_warns_about_stale_imports_without_an_editor() {
    let project = pond_project();
    let root = project.path();
    let tools = manager_in(root, saving_godot(root));

    let current = call_with(&tools, json!({"script": "quiet.gd", "project_path": root})).await;
    let current_text = text(&current);
    assert!(!current.is_error, "{current_text}");
    let body = answer_body(&current_text);
    assert_eq!(body["stale_imports"], Value::Null, "{current_text}");
    assert_eq!(body["import_warning"], Value::Null, "{current_text}");

    stale_glb(root);
    let run = call_with(&tools, json!({"script": "quiet.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "the script still runs: {run_text}");
    assert!(
        run_text.starts_with("Warning: ") && run_text.contains("godot_resave_resources"),
        "{run_text}"
    );
    let body = answer_body(&run_text);
    assert_eq!(
        body["stale_imports"],
        json!({"paths": ["res://art/east.glb"], "total": 1, "reimported": false}),
        "{run_text}"
    );
    let warning = body["import_warning"].as_str().expect("import_warning");
    assert!(
        warning.contains("res://art/east.glb") && warning.contains("godot_resave_resources"),
        "{warning}"
    );
    assert!(
        body["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains(warning)),
        "{run_text}"
    );
}

#[tokio::test]
async fn run_script_has_the_editor_reimport_stale_imports_before_the_script_starts() {
    let project = pond_project();
    let root = project.path();
    stale_glb(root);
    let (bridge, tools) =
        manager_with_editor(root, &["resave_resources"], saving_godot(root)).await;

    let run = call_with(&tools, json!({"script": "quiet.gd", "project_path": root})).await;
    let run_text = text(&run);
    assert!(!run.is_error, "{run_text}");
    let body = answer_body(&run_text);
    assert_eq!(
        body["stale_imports"],
        json!({"paths": ["res://art/east.glb"], "total": 1, "reimported": true}),
        "{run_text}"
    );
    assert_eq!(body["import_warning"], Value::Null, "{run_text}");
    assert!(
        body["summary"].as_str().is_some_and(|summary| summary
            .contains("Reimported stale resources before the run: res://art/east.glb")),
        "{run_text}"
    );
    let resaves: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "resave_resources")
        .collect();
    assert_eq!(resaves.len(), 1, "{:?}", bridge.received());
    assert_eq!(
        resaves[0]["params"]["paths"],
        json!(["res://art/east.glb"]),
        "{}",
        resaves[0]
    );
}

#[tokio::test]
async fn run_script_names_the_uids_and_null_shader_parameters_it_could_not_repair() {
    let project = pond_project();
    let root = project.path();
    let tools = manager_in(root, saving_godot(root));

    // lock.gd leaves pond.tscn read-only, so the server cannot write the uids back.
    let saved = call_with(&tools, json!({"script": "lock.gd", "project_path": root})).await;
    let saved_text = text(&saved);
    let pond = root.join("pond.tscn");
    let mut writable = std::fs::metadata(&pond).expect("pond").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    std::fs::set_permissions(&pond, writable).expect("unlock");
    assert!(!saved.is_error, "{saved_text}");
    assert!(
        saved_text.starts_with("WARNING") && saved_text.contains("res://pond.tscn"),
        "{saved_text}"
    );
    let body = answer_body(&saved_text);
    assert_eq!(body["resource_repairs"], json!([]), "{saved_text}");
    assert_eq!(
        body["resource_damage"],
        json!([{
            "path": "res://pond.tscn",
            "lost_uid": "uid://cpond",
            "ext_resources_without_uid": [{"path": "res://water.gdshader", "uid": "uid://dshader"}],
            "null_shader_parameters": ["tint"],
        }])
    );
}

#[tokio::test]
async fn run_script_warns_that_a_headless_multimesh_save_lost_its_instances() {
    let project = pond_project();
    let root = project.path();
    // What headless Godot writes for a MultiMesh of 12 instances: no buffer.
    std::fs::write(
        root.join("multimesh.txt"),
        "[gd_resource type=\"MultiMesh\" format=3]\n\n[resource]\ntransform_format = 1\nuse_colors = true\ninstance_count = 12\n",
    )
    .expect("headless output");
    write_script(root, "multimesh.gd", b"extends SceneTree\n");
    let tools = manager_in(root, saving_godot(root));

    let quiet = call_with(&tools, json!({"script": "quiet.gd", "project_path": root})).await;
    let quiet_text = text(&quiet);
    assert_eq!(
        answer_body(&quiet_text)["headless_data_loss"],
        Value::Null,
        "{quiet_text}"
    );

    let saved = call_with(
        &tools,
        json!({"script": "multimesh.gd", "project_path": root}),
    )
    .await;
    let saved_text = text(&saved);
    assert!(
        saved_text.starts_with("WARNING") && saved_text.contains("res://grass.tres"),
        "{saved_text}"
    );
    let body = answer_body(&saved_text);
    assert_eq!(
        body["headless_data_loss"],
        json!([{
            "path": "res://grass.tres",
            "multimeshes_without_buffer": [{"id": "resource", "instance_count": 12}],
        }]),
        "{saved_text}"
    );
    assert_eq!(body["resource_damage"], json!([]), "{saved_text}");
    assert!(
        body["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("no buffer")),
        "{saved_text}"
    );
}

/// A Godot stand-in that, for edit.gd and lock.gd, overwrites pond.tscn with headless.txt; lock.gd
/// then makes it read-only. For shader.gd it overwrites water.gdshader with shader.txt, for
/// multimesh.gd it writes multimesh.txt to grass.tres, and for
/// many.gd it writes headless.txt to many/pond_01.tscn .. many/pond_25.tscn.
fn saving_godot(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("saving_godot.sh");
        std::fs::write(
            &path,
            r#"#!/bin/sh
prev=
proj=
for arg in "$@"; do
  if [ "$prev" = "--path" ]; then
    proj=$arg
  fi
  prev=$arg
done
case "$*" in
  *edit.gd*) cp "$proj/headless.txt" "$proj/pond.tscn" ;;
  *lock.gd*) cp "$proj/headless.txt" "$proj/pond.tscn"; chmod a-w "$proj/pond.tscn" ;;
  *shader.gd*) cp "$proj/shader.txt" "$proj/water.gdshader" ;;
  *multimesh.gd*) cp "$proj/multimesh.txt" "$proj/grass.tres" ;;
  *many.gd*) mkdir -p "$proj/many"; for i in $(seq -w 1 25); do cp "$proj/headless.txt" "$proj/many/pond_$i.tscn"; done ;;
esac
exit 0
"#,
        )
        .expect("write saving godot");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
    #[cfg(windows)]
    {
        let path = dir.join("saving_godot.bat");
        std::fs::write(
            &path,
            "@echo off\r\nsetlocal enabledelayedexpansion\r\nset PREV=\r\nset PROJ=\r\nfor %%A in (%*) do (\r\n  if \"!PREV!\"==\"--path\" set PROJ=%%~A\r\n  set PREV=%%A\r\n)\r\necho %* | findstr edit.gd >nul\r\nif %errorlevel%==0 copy /Y \"%PROJ%\\headless.txt\" \"%PROJ%\\pond.tscn\" >nul\r\necho %* | findstr lock.gd >nul\r\nif %errorlevel%==0 (\r\n  copy /Y \"%PROJ%\\headless.txt\" \"%PROJ%\\pond.tscn\" >nul\r\n  attrib +r \"%PROJ%\\pond.tscn\"\r\n)\r\necho %* | findstr shader.gd >nul\r\nif %errorlevel%==0 copy /Y \"%PROJ%\\shader.txt\" \"%PROJ%\\water.gdshader\" >nul\r\necho %* | findstr multimesh.gd >nul\r\nif %errorlevel%==0 copy /Y \"%PROJ%\\multimesh.txt\" \"%PROJ%\\grass.tres\" >nul\r\necho %* | findstr many.gd >nul\r\nif %errorlevel%==0 (\r\n  mkdir \"%PROJ%\\many\" 2>nul\r\n  for /L %%I in (101,1,125) do (\r\n    set N=%%I\r\n    copy /Y \"%PROJ%\\headless.txt\" \"%PROJ%\\many\\pond_!N:~1!.tscn\" >nul\r\n  )\r\n)\r\nexit /b 0\r\n",
        )
        .expect("write saving godot");
        path
    }
}

#[tokio::test]
async fn run_script_reports_a_script_that_godot_did_not_load_as_a_failure() {
    let project = project_dir();
    write_script(project.path(), "wrongbase.gd", b"extends SceneTree\n");
    write_script(
        project.path(),
        "broken.gd",
        b"extends SceneTree\nfunc _init():\n\tvar x =\n",
    );
    write_script(project.path(), "gone.gd", b"extends SceneTree\n");
    let tools = manager_in(project.path(), scripted_godot(project.path()));

    // Godot 4.8 exits 0 for each of these, so the exit code alone looked like success.
    let wrong = call_with(
        &tools,
        json!({"script": "wrongbase.gd", "project_path": project.path()}),
    )
    .await;
    let wrong_text = text(&wrong);
    assert!(wrong.is_error, "{wrong_text}");
    assert!(wrong_text.contains("did not run"), "{wrong_text}");
    assert!(
        wrong_text.contains("doesn't inherit from SceneTree or MainLoop"),
        "{wrong_text}"
    );
    assert!(
        !wrong_text.contains("\"script_errors\": []"),
        "script_errors stayed empty: {wrong_text}"
    );
    assert!(
        wrong_text.contains("\"file\": \"res://wrongbase.gd\""),
        "{wrong_text}"
    );

    let broken = call_with(
        &tools,
        json!({"script": "broken.gd", "project_path": project.path()}),
    )
    .await;
    let broken_text = text(&broken);
    assert!(broken.is_error, "{broken_text}");
    assert!(
        broken_text.contains("did not run") && broken_text.contains("res://broken.gd:3"),
        "{broken_text}"
    );
    assert!(
        broken_text.contains("\"load_error\": \"Failed to load script"),
        "{broken_text}"
    );

    let gone = call_with(
        &tools,
        json!({"script": "gone.gd", "project_path": project.path()}),
    )
    .await;
    let gone_text = text(&gone);
    assert!(gone.is_error, "{gone_text}");
    assert!(
        gone_text.contains("did not run") && gone_text.contains("Can't load script"),
        "{gone_text}"
    );

    // A script that loads and fails on its own still reports its own error, not a load failure.
    write_script(project.path(), "fine.gd", b"extends SceneTree\n");
    let fine = call_with(
        &tools,
        json!({"script": "fine.gd", "project_path": project.path()}),
    )
    .await;
    let fine_text = text(&fine);
    assert!(
        !fine_text.contains("\"load_error\"") && !fine_text.contains("did not run"),
        "{fine_text}"
    );
}

#[tokio::test]
async fn resave_without_an_editor_imports_headless_and_names_a_missing_sidecar() {
    let project = project_dir();
    let root = project.path();
    std::fs::create_dir_all(root.join("art/models")).unwrap();
    std::fs::write(root.join("art/models/x.glb"), b"glb").unwrap();
    std::fs::write(root.join("art/models/y.glb"), b"glb").unwrap();
    // The imported data the stand-in's sidecar names, as an earlier import of x.glb left it.
    std::fs::create_dir_all(root.join(".godot/imported")).unwrap();
    std::fs::write(root.join(".godot/imported/x.glb-deadbeef.scn"), b"scene").unwrap();
    std::fs::write(
        root.join(".godot/imported/x.glb-deadbeef.md5"),
        // The md5 of b"glb".
        "source_md5=\"f9091f3defa83aede49cdf349390d0b3\"\n",
    )
    .unwrap();
    let tools = manager_in(root, importing_godot(root));
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_resave_resources",
            json!({
                "project_path": root,
                "paths": ["res://art/models/x.glb", "res://art/models/y.glb"]
            }),
        )
        .await;
    let body = text(&result);
    assert!(!result.is_error, "{body}");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["mode"], "headless_import");
    assert!(
        parsed["command"]
            .as_str()
            .unwrap_or("")
            .contains("--import"),
        "{body}"
    );
    let imported = parsed["imported"].as_array().expect("imported");
    assert!(
        imported
            .iter()
            .any(|item| item["path"] == "res://art/models/x.glb"),
        "{body}"
    );
    assert!(
        !imported
            .iter()
            .any(|item| item["path"] == "res://art/models/y.glb"),
        "{body}"
    );
    assert_eq!(parsed["imported_count"], 1, "{body}");
    let missing = parsed["not_scanned"].as_array().expect("not_scanned");
    assert!(
        missing.iter().any(|path| path == "res://art/models/y.glb"),
        "{body}"
    );
    assert!(root.join("art/models/x.glb.import").is_file());
    assert!(!root.join("art/models/y.glb.import").exists());
}

/// A model rewritten with new bytes of the same size: the headless import lists it with its kind
/// when Godot reimports it (the sidecar text stays the same), names it under still_stale when
/// Godot's cache skips it, and force makes Godot import it again.
#[cfg(unix)]
#[tokio::test]
async fn resave_lists_a_reimported_model_names_a_skipped_one_and_forces_it() {
    let project = project_dir();
    let root = project.path();
    std::fs::create_dir_all(root.join("art")).unwrap();
    std::fs::write(root.join("art/m.glb"), b"glb one").unwrap();
    let tools = manager_in(root, cached_importing_godot(root));
    let resave = |args: Value| {
        let tools = Arc::clone(&tools);
        async move {
            let result = tools.call_tool("godot_resave_resources", args).await;
            let body = text(&result);
            // An error carries the same JSON between a prefix and its recovery hints.
            let start = body.find('{').unwrap_or(0);
            let end = body.rfind("\n}").map_or(body.len(), |end| end + 2);
            let parsed: Value =
                serde_json::from_str(&body[start..end]).unwrap_or_else(|_| panic!("json: {body}"));
            (result.is_error, parsed, body)
        }
    };
    let paths = json!(["res://art/m.glb"]);

    let (failed, first, body) = resave(json!({"project_path": root, "paths": paths})).await;
    assert!(!failed, "{body}");
    assert_eq!(
        first["imported"],
        json!([{"path": "res://art/m.glb", "kind": "scene", "type": "PackedScene"}]),
        "{body}"
    );
    assert_eq!(first["still_stale"], json!([]), "{body}");

    // New bytes of the same size. This Godot stand-in trusts its cache, as Godot does for a
    // source rewritten within the second its last scan saw.
    std::fs::write(root.join("art/m.glb"), b"glb two").unwrap();
    let (failed, skipped, body) = resave(json!({"project_path": root, "paths": paths})).await;
    assert!(failed, "{body}");
    assert_eq!(skipped["imported"], json!([]), "{body}");
    assert_eq!(
        skipped["still_stale"][0]["path"], "res://art/m.glb",
        "{body}"
    );
    assert_eq!(
        skipped["still_stale"][0]["reason"], "source_changed",
        "{body}"
    );
    assert!(body.contains("force: true"), "{body}");

    let (failed, forced, body) =
        resave(json!({"project_path": root, "paths": paths, "force": true})).await;
    assert!(!failed, "{body}");
    assert_eq!(forced["forced"], json!(["res://art/m.glb"]), "{body}");
    assert_eq!(forced["imported"][0]["path"], "res://art/m.glb", "{body}");
    assert_eq!(forced["imported"][0]["kind"], "scene", "{body}");
    assert_eq!(forced["still_stale"], json!([]), "{body}");
    assert_eq!(
        std::fs::read(root.join(".godot/imported/m.glb-abc.scn")).unwrap(),
        b"glb two"
    );

    let wrong = Arc::clone(&tools)
        .call_tool(
            "godot_resave_resources",
            json!({"project_path": root, "paths": paths, "force": 1}),
        )
        .await;
    let body = text(&wrong);
    assert!(wrong.is_error && body.contains("'force'"), "{body}");
}

/// A Godot stand-in that imports `art/m.glb` the way Godot does when its cache does not vouch for
/// it: only while Godot's `.md5` record of it is missing. It writes the same sidecar text on every
/// import, as Godot does for a model whose options did not change.
#[cfg(unix)]
fn cached_importing_godot(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("cached_importing_godot.sh");
    std::fs::write(
        &path,
        r#"#!/bin/sh
prev=
proj=
for arg in "$@"; do
  if [ "$prev" = "--path" ]; then
    proj=$arg
  fi
  prev=$arg
done
src="$proj/art/m.glb"
md5="$proj/.godot/imported/m.glb-abc.md5"
[ -f "$src" ] || exit 0
[ -f "$md5" ] && exit 0
mkdir -p "$proj/.godot/imported"
cp "$src" "$proj/.godot/imported/m.glb-abc.scn"
if command -v md5sum >/dev/null 2>&1; then
  sum=$(md5sum "$src" | cut -d' ' -f1)
else
  sum=$(md5 -q "$src")
fi
printf 'source_md5="%s"
dest_md5="0"
' "$sum" > "$md5"
printf '%s
' '[remap]' '' 'importer="scene"' 'type="PackedScene"' 'uid="uid://b1"' \
  'path="res://.godot/imported/m.glb-abc.scn"' > "$src.import"
exit 0
"#,
    )
    .expect("write cached importing godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

#[tokio::test]
async fn resave_without_a_project_names_the_headless_import_command() {
    let result = call("godot_resave_resources", json!({})).await;
    let body = text(&result);
    assert!(result.is_error, "{body}");
    assert!(body.contains("godot --headless --path"), "{body}");
    assert!(body.contains("--import"), "{body}");
}

/// A Godot stand-in that writes an `.import` sidecar for `x.glb` and leaves `y.glb` alone.
fn importing_godot(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("importing_godot.sh");
        std::fs::write(
            &path,
            r#"#!/bin/sh
prev=
proj=
for arg in "$@"; do
  if [ "$prev" = "--path" ]; then
    proj=$arg
  fi
  prev=$arg
done
if [ -n "$proj" ] && [ -f "$proj/art/models/x.glb" ]; then
  printf '%s\n' 'path="res://.godot/imported/x.glb-deadbeef.scn"' > "$proj/art/models/x.glb.import"
fi
exit 0
"#,
        )
        .expect("write importing godot");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
    #[cfg(windows)]
    {
        let path = dir.join("importing_godot.bat");
        std::fs::write(
            &path,
            "@echo off\r\nsetlocal enabledelayedexpansion\r\nset PREV=\r\nset PROJ=\r\nfor %%A in (%*) do (\r\n  if \"!PREV!\"==\"--path\" set PROJ=%%A\r\n  set PREV=%%A\r\n)\r\nif exist \"%PROJ%\\art\\models\\x.glb\" (\r\n  echo path=\"res://.godot/imported/x.glb-deadbeef.scn\" > \"%PROJ%\\art\\models\\x.glb.import\"\r\n)\r\nexit /b 0\r\n",
        )
        .expect("write importing godot");
        path
    }
}

async fn call_with(tools: &Arc<ToolManager>, args: Value) -> ToolResult {
    Arc::clone(tools).call_tool("godot_run_script", args).await
}

/// A Godot stand-in: prints a SCRIPT ERROR for boom.gd, sleeps (with a child) for hang.gd, and
/// prints what Godot 4.8 prints, with exit code 0, when it cannot load wrongbase.gd, broken.gd or
/// gone.gd.
fn scripted_godot(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("scripted_godot.sh");
        std::fs::write(
            &path,
            r#"#!/bin/sh
echo "ARGS $*"
case "$*" in
  *hang.gd*)
    echo HANGING
    sleep 30 &
    wait
    ;;
  *lines.gd*)
    i=1
    while [ $i -le 200 ]; do echo "out line $i"; i=$((i + 1)); done
    i=1
    while [ $i -le 50 ]; do echo "err line $i" >&2; i=$((i + 1)); done
    sleep 30 &
    wait
    ;;
  *spill.gd*)
    i=1
    while [ $i -le 6000 ]; do echo "spill line $i with some more text to fill it up"; i=$((i + 1)); done
    exit 0
    ;;
  *wrongbase.gd*)
    echo 'ERROR: Can'"'"'t load the script "wrongbase.gd" as it doesn'"'"'t inherit from SceneTree or MainLoop.' >&2
    echo '   at: start (main/main.cpp:4409)' >&2
    exit 0
    ;;
  *broken.gd*)
    echo 'SCRIPT ERROR: Parse Error: Expected expression for variable initial value after "=".' >&2
    echo '          at: GDScript::reload (res://broken.gd:3)' >&2
    echo 'ERROR: Failed to load script "res://broken.gd" with error "Parse error".' >&2
    exit 0
    ;;
  *gone.gd*)
    echo "ERROR: Attempt to open script 'res://gone.gd' resulted in error 'File not found'." >&2
    echo "ERROR: Can't load script: gone.gd" >&2
    exit 0
    ;;
  *idle.gd*)
    echo 'SCRIPT ERROR: Parse Error: unexpected.'
    echo '   at: _init (res://idle.gd:3)'
    sleep 30
    ;;
  *)
    echo 'SCRIPT ERROR: Assertion failed.'
    echo '   at: _initialize (res://scripts/boom.gd:4)'
    exit 3
    ;;
esac
"#,
        )
        .expect("write scripted godot");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
    #[cfg(windows)]
    {
        let path = dir.join("scripted_godot.bat");
        std::fs::write(
            &path,
            "@echo off\r\necho ARGS %*\r\necho %* | findstr hang.gd >nul\r\nif %errorlevel%==0 (\r\n  echo HANGING\r\n  ping -n 30 127.0.0.1 >nul\r\n  exit /b 0\r\n)\r\necho %* | findstr lines.gd >nul\r\nif %errorlevel%==0 (\r\n  for /L %%i in (1,1,200) do echo out line %%i\r\n  for /L %%i in (1,1,50) do echo err line %%i 1>&2\r\n  ping -n 30 127.0.0.1 >nul\r\n  exit /b 0\r\n)\r\necho %* | findstr spill.gd >nul\r\nif %errorlevel%==0 (\r\n  for /L %%i in (1,1,6000) do echo spill line %%i with some more text to fill it up\r\n  exit /b 0\r\n)\r\necho %* | findstr wrongbase.gd >nul\r\nif %errorlevel%==0 (\r\n  echo ERROR: Can't load the script \"wrongbase.gd\" as it doesn't inherit from SceneTree or MainLoop. 1>&2\r\n  exit /b 0\r\n)\r\necho %* | findstr broken.gd >nul\r\nif %errorlevel%==0 (\r\n  echo SCRIPT ERROR: Parse Error: Expected expression. 1>&2\r\n  echo           at: GDScript::reload ^(res://broken.gd:3^) 1>&2\r\n  echo ERROR: Failed to load script \"res://broken.gd\" with error \"Parse error\". 1>&2\r\n  exit /b 0\r\n)\r\necho %* | findstr gone.gd >nul\r\nif %errorlevel%==0 (\r\n  echo ERROR: Can't load script: gone.gd 1>&2\r\n  exit /b 0\r\n)\r\necho %* | findstr idle.gd >nul\r\nif %errorlevel%==0 (\r\n  echo SCRIPT ERROR: Parse Error: unexpected.\r\n  echo    at: _init ^(res://idle.gd:3^)\r\n  ping -n 30 127.0.0.1 >nul\r\n  exit /b 0\r\n)\r\necho SCRIPT ERROR: Assertion failed.\r\necho    at: _initialize (res://scripts/boom.gd:4)\r\nexit /b 3\r\n",
        )
        .expect("write scripted godot");
        path
    }
}

#[tokio::test]
async fn creates_project_without_engine_and_preserves_existing_work() {
    let dir = tempfile::tempdir().expect("directory");
    std::fs::write(dir.path().join("AGENTS.md"), "keep").expect("documentation");
    let args = json!({"project_path": dir.path(), "name": "Frog \"World\"\nPond"});
    let result = call("godot_create_project", args.clone()).await;
    assert!(!result.is_error, "{}", text(&result));
    let body = std::fs::read_to_string(dir.path().join("project.godot")).expect("project");
    assert!(body.contains("config_version=5"));
    assert!(body.contains("gl_compatibility"));
    // The quote and the line break of the name stay inside one quoted value, so the name cannot
    // start a new entry or section of project.godot.
    assert!(
        body.contains(r#"config/name="Frog \"World\"\nPond""#),
        "{body}"
    );
    assert_eq!(body.lines().filter(|line| line.starts_with('[')).count(), 2);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("AGENTS.md")).expect("docs"),
        "keep"
    );
    // A project without a main scene cannot be run, so the answer says what is missing.
    let answer: Value = serde_json::from_str(&text(&result)).expect("json answer");
    let next = answer["next_step"].as_str().unwrap_or_default();
    assert!(next.contains("main scene"), "{answer}");
    assert!(next.contains("godot_set_project_setting"), "{answer}");
    let second = call("godot_create_project", args).await;
    assert!(second.is_error);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("project.godot")).expect("unchanged"),
        body
    );
}

#[tokio::test]
async fn project_creation_validates_before_creating_directories() {
    let dir = tempfile::tempdir().expect("directory");
    let target = dir.path().join("new-project");
    for args in [
        json!({"project_path": target, "name": " "}),
        json!({"project_path": "relative/project", "name": "Pond"}),
        json!({"project_path": format!("{}/new/../other", dir.path().display()), "name": "Pond"}),
        json!({"project_path": target, "name": 123}),
    ] {
        assert!(call("godot_create_project", args).await.is_error);
    }
    assert!(!target.exists());
    let result = call(
        "godot_create_project",
        json!({"project_path": target, "name": "Pond"}),
    )
    .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(target.join("project.godot").is_file());
}

#[tokio::test]
async fn a_scenario_is_refused_before_a_game_exists() {
    let no_game = call("godot_game_scenario", json!({"steps": [{"frames": 1}]})).await;
    assert!(
        no_game.is_error && text(&no_game).contains("managed process"),
        "{}",
        text(&no_game)
    );
    let editor = call(
        "godot_game_scenario",
        json!({"run_id": "editor", "steps": [{"frames": 1}]}),
    )
    .await;
    assert!(
        editor.is_error && text(&editor).contains("mode process"),
        "{}",
        text(&editor)
    );
    let empty = call("godot_game_scenario", json!({})).await;
    assert!(text(&empty).contains("steps"), "{}", text(&empty));
    let wide = call("godot_game_scenario", json!({"steps": [{"frames": 601}]})).await;
    assert!(text(&wide).contains("600"), "{}", text(&wide));
    for input in [
        json!({"actions": [{"action": "jump"}]}),
        json!({"pointers": [{"pointer": "mouse", "phase": "tap", "x": 1, "y": 1}]}),
    ] {
        let mut step = input;
        step["frames"] = json!(0);
        let instant = call("godot_game_scenario", json!({"steps": [step]})).await;
        assert!(
            instant.is_error && text(&instant).contains("frames 0"),
            "{}",
            text(&instant)
        );
    }
    let strength = call(
        "godot_game_scenario",
        json!({"steps": [{"frames": 1, "actions": [{"action": "jump", "strength": 2}]}]}),
    )
    .await;
    assert!(text(&strength).contains("strength"), "{}", text(&strength));
    let tools = ToolManager::list_tools();
    let scenario = tools
        .iter()
        .find(|tool| tool.name == "godot_game_scenario")
        .expect("scenario tool");
    let description = scenario.description.to_lowercase();
    for word in [
        "deterministic",
        "physics",
        "pause",
        "characterbody",
        "screenshot",
        "released",
    ] {
        assert!(description.contains(word), "{word} missing: {description}");
    }
}

/// The input map tools edit through the editor only. A request that could never be applied is
/// refused before the editor is asked, and project.godot is never written by hand.
#[tokio::test]
async fn input_action_edits_are_checked_first_and_never_write_project_godot() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let before = std::fs::read_to_string(&project_file).expect("project.godot");
    let key_e = json!({"type": "key", "key": "E"});
    for (args, needle) in [
        (json!({"action": ""}), "action"),
        (json!({"action": "a/b", "add_events": [key_e]}), "action"),
        (
            json!({"action": "say \"hi\"", "add_events": [key_e]}),
            "action",
        ),
        (json!({"action": "tongue"}), "nothing to change"),
        (
            json!({"action": "tongue", "add_events": [{"type": "gesture"}]}),
            "type",
        ),
        (
            json!({"action": "tongue", "add_events": [{"type": "key"}]}),
            "key",
        ),
        (
            json!({"action": "tongue", "add_events": [{"type": "mouse_button", "button": "nose"}]}),
            "button",
        ),
        (
            json!({"action": "tongue", "add_events": [{"type": "joypad_button", "button": 200}]}),
            "button",
        ),
        (
            json!({"action": "tongue", "add_events": [{"type": "joypad_motion", "axis": 1, "axis_value": 0}]}),
            "axis_value",
        ),
        (json!({"action": "tongue", "deadzone": 2}), "deadzone"),
        (
            json!({"action": "tongue", "delete": true, "add_events": [key_e]}),
            "delete",
        ),
        (json!({"action": "ui_accept", "delete": true}), "built-in"),
    ] {
        let refused = call("godot_edit_input_action", args.clone()).await;
        assert!(refused.is_error, "{args}: {}", text(&refused));
        assert!(
            text(&refused).contains(needle),
            "{args}: expected {needle:?} in {}",
            text(&refused)
        );
        assert!(
            !text(&refused).contains("bridge is not reachable"),
            "{args} reached the editor: {}",
            text(&refused)
        );
    }

    // A valid request without an editor names the editor and leaves project.godot alone.
    let unreachable = call(
        "godot_edit_input_action",
        json!({"action": "tongue", "add_events": [key_e], "deadzone": 0.5}),
    )
    .await;
    assert!(unreachable.is_error, "{}", text(&unreachable));
    assert!(
        text(&unreachable).contains("godot_launch_editor"),
        "{}",
        text(&unreachable)
    );
    let as_setting = call(
        "godot_set_project_setting",
        json!({"key": "input/tongue", "value": "E", "project_path": project.path()}),
    )
    .await;
    assert!(as_setting.is_error, "{}", text(&as_setting));
    assert!(
        text(&as_setting).contains("godot_edit_input_action"),
        "{}",
        text(&as_setting)
    );
    let listed = call("godot_get_input_map", json!({})).await;
    assert!(listed.is_error, "{}", text(&listed));
    assert!(
        text(&listed).contains("godot_launch_editor"),
        "{}",
        text(&listed)
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot again"),
        before
    );

    let tools = ToolManager::list_tools();
    let edit = tools
        .iter()
        .find(|tool| tool.name == "godot_edit_input_action")
        .expect("edit tool listed");
    for word in ["undo", "physical", "deadzone", "joypad"] {
        assert!(
            edit.description.to_lowercase().contains(word),
            "{word} missing: {}",
            edit.description
        );
    }
    assert!(tools.iter().any(|tool| tool.name == "godot_get_input_map"));
}

/// A key misspelled inside an event or a step used to be dropped: the call reported success for
/// an input nobody asked for, or for a check that never ran.
#[tokio::test]
async fn a_misspelled_key_inside_an_event_or_step_is_refused() {
    for (tool, args, key, place) in [
        (
            "godot_edit_input_action",
            json!({"action": "save", "create": true,
                   "add_events": [{"type": "key", "key": "S", "control": true}]}),
            "control",
            "add_events[0]",
        ),
        (
            "godot_game_scenario",
            json!({"steps": [{"frames": 1}, {"frames": 5, "action": "jump"}]}),
            "action",
            "steps[1]",
        ),
        (
            "godot_game_input",
            json!({"steps": [{"type": "action", "action": "jump", "strenght": 0.5}]}),
            "strenght",
            "steps[0]",
        ),
        (
            "godot_game_physics",
            json!({"until": {"node": "Player", "propery": "hp"}}),
            "propery",
            "until",
        ),
        (
            "godot_run_project",
            json!({"movie": {"path": "res://clip.avi", "quality": 0.9}}),
            "quality",
            "movie",
        ),
    ] {
        let refused = call(tool, args.clone()).await;
        let shown = text(&refused);
        assert!(refused.is_error, "{tool} {args}: {shown}");
        assert!(
            shown.contains(&format!("Unknown key '{key}' in {place}")),
            "{tool} {args}: {shown}"
        );
    }

    // An event as godot_get_input_map lists it can be given back.
    let listed = json!({"type": "key", "key": "S", "physical": true, "shift": false, "ctrl": true,
                        "alt": false, "meta": false, "text": "Ctrl+S (Physical)"});
    let pad = json!({"type": "joypad_motion", "axis": 1, "axis_value": -1, "device": -1,
                     "text": "Joypad Motion on Axis 1"});
    let passed = call(
        "godot_edit_input_action",
        json!({"action": "save", "remove_events": [listed, pad]}),
    )
    .await;
    assert!(
        text(&passed).contains("godot_launch_editor"),
        "only the editor is missing: {}",
        text(&passed)
    );
}

/// Without an editor, godot_delete_file deletes on disk: a script with its .uid, an imported
/// image with its .import and imported data. A file a scene still names is refused (nothing is
/// deleted while anything is refused) unless force is set, and protected paths never go.
#[tokio::test]
async fn files_are_deleted_on_disk_with_their_companions_unless_still_referenced() {
    let project = project_dir();
    let root = project.path();
    let write = |name: &str, text: &str| {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, text).expect("fixture file");
    };
    write("old.gd", "extends Node\n");
    write("old.gd.uid", "uid://oldscript\n");
    write("used.gd", "extends Node\n");
    write("used.gd.uid", "uid://usedscript\n");
    write(
        "main.tscn",
        "[gd_scene format=3 uid=\"uid://mainscene\"]\n\n[ext_resource type=\"Script\" uid=\"uid://usedscript\" path=\"res://used.gd\" id=\"1\"]\n\n[node name=\"Main\" type=\"Node\"]\nscript = ExtResource(\"1\")\n",
    );
    write("used.gdshader", "shader_type canvas_item;\n");
    write("art/icon.png", "png bytes");
    write(
        "art/icon.png.import",
        "[remap]\n\nimporter=\"texture\"\ntype=\"CompressedTexture2D\"\nuid=\"uid://iconpng\"\npath=\"res://.godot/imported/icon.png-0123.ctex\"\n\n[deps]\n\nsource_file=\"res://art/icon.png\"\ndest_files=[\"res://.godot/imported/icon.png-0123.ctex\"]\n",
    );
    write(".godot/imported/icon.png-0123.ctex", "texture");
    write(".godot/imported/icon.png-0123.md5", "md5");
    write("empty/.keep_out_of_git", "");
    std::fs::create_dir_all(root.join("hollow")).expect("empty folder");
    let delete = |args: Value| async move {
        let mut args = args;
        args["project_path"] = json!(root);
        call("godot_delete_file", args).await
    };

    // A referenced file is refused, and the unreferenced file in the same call stays too.
    let refused = delete(json!({"paths": ["res://used.gd", "res://old.gd"]})).await;
    assert!(refused.is_error, "{}", text(&refused));
    let message = text(&refused);
    assert!(message.contains("Nothing was deleted"), "{message}");
    assert!(message.contains("res://main.tscn"), "{message}");
    assert!(message.contains("force"), "{message}");
    assert!(
        message.contains("\"uid\""),
        "matched by path and uid: {message}"
    );
    assert!(
        !message.contains("used.gdshader"),
        "a longer name is not a mention: {message}"
    );
    assert!(root.join("used.gd").exists() && root.join("old.gd").exists());

    // A dry run reports and keeps everything.
    let dry = delete(json!({"paths": ["res://art/icon.png"], "dry_run": true})).await;
    assert!(!dry.is_error, "{}", text(&dry));
    assert!(
        text(&dry).contains("res://.godot/imported/icon.png-0123.ctex"),
        "{}",
        text(&dry)
    );
    assert!(root.join("art/icon.png").exists());

    let deleted = delete(json!({"paths": ["res://old.gd", "res://art/icon.png"]})).await;
    assert!(!deleted.is_error, "{}", text(&deleted));
    let report: Value = serde_json::from_str(&text(&deleted)).expect("JSON report");
    assert_eq!(report["source"], "disk", "{report}");
    assert_eq!(report["rescan_needed"], true, "{report}");
    let companions = report["deleted"][1]["companions"].to_string();
    for gone in [
        "old.gd",
        "old.gd.uid",
        "art/icon.png",
        "art/icon.png.import",
        ".godot/imported/icon.png-0123.ctex",
        ".godot/imported/icon.png-0123.md5",
    ] {
        assert!(!root.join(gone).exists(), "{gone} still exists: {report}");
    }
    assert!(companions.contains("res://art/icon.png.import"), "{report}");
    assert_eq!(
        report["deleted"][0]["companions"],
        json!(["res://old.gd.uid"])
    );

    // force deletes a referenced file and still lists who referenced it.
    let forced = delete(json!({"paths": ["res://used.gd"], "force": true})).await;
    assert!(!forced.is_error, "{}", text(&forced));
    assert!(
        text(&forced).contains("res://main.tscn"),
        "{}",
        text(&forced)
    );
    assert!(!root.join("used.gd").exists() && !root.join("used.gd.uid").exists());

    for (path, needle) in [
        ("res://project.godot", "project file"),
        ("res://Project.godot", "project file"),
        ("res://project.godot.", "another file"),
        ("res://.godot/imported", ".godot"),
        ("res://addons/godot_mcp/plugin.cfg", "addon"),
        ("res://main.tscn.uid", "belongs to main.tscn"),
        ("res://hollow", "allow_empty_dir"),
        ("res://empty", "allow_empty_dir"),
        ("res://../outside.gd", ".."),
        ("res://missing.gd", "does not exist"),
    ] {
        let refused = delete(json!({"paths": [path]})).await;
        assert!(refused.is_error, "{path}: {}", text(&refused));
        assert!(
            text(&refused).contains(needle),
            "{path}: {}",
            text(&refused)
        );
    }
    std::fs::write(root.join("keep.gd"), "extends Node\n").expect("keep.gd");
    std::fs::write(root.join("keep.gd.uid"), "uid://keep\n").expect("keep.gd.uid");
    let sidecar = delete(json!({"paths": ["res://keep.gd.uid"]})).await;
    assert!(
        text(&sidecar).contains("delete keep.gd instead"),
        "{}",
        text(&sidecar)
    );
    assert!(root.join("keep.gd.uid").exists());
    assert!(root.join("project.godot").exists());

    let not_empty = delete(json!({"paths": ["res://empty"], "allow_empty_dir": true})).await;
    assert!(
        text(&not_empty).contains("not empty"),
        "{}",
        text(&not_empty)
    );
    let hollow = delete(json!({"paths": ["res://hollow"], "allow_empty_dir": true})).await;
    assert!(!hollow.is_error, "{}", text(&hollow));
    assert!(!root.join("hollow").exists());

    let tools = ToolManager::list_tools();
    let tool = tools
        .iter()
        .find(|tool| tool.name == "godot_delete_file")
        .expect("delete tool listed");
    for word in ["force", ".uid", ".import", "trash", "rescan", "dry_run"] {
        assert!(
            tool.description.contains(word),
            "{word} missing: {}",
            tool.description
        );
    }
}

/// A tool script that only saves a generated file names its path without using it: deleting
/// the file is not refused, and the answer says which script writes it. A script that loads the
/// file still refuses it without force, and every reference reports its kind.
#[tokio::test]
async fn a_file_only_written_by_a_generator_script_is_deleted_without_force() {
    let project = project_dir();
    let root = project.path();
    let write = |name: &str, text: &str| {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, text).expect("fixture file");
    };
    let scene = "[gd_scene format=3]\n\n[node name=\"Preview\" type=\"Node3D\"]\n";
    write("previews/bed_relief_preview.tscn", scene);
    write("previews/loaded_preview.tscn", scene);
    write(
        "scripts/tools/preview_bed_relief.gd",
        "@tool\nextends EditorScript\n\nconst OUT := \"res://previews/bed_relief_preview.tscn\"\n\nfunc _run() -> void:\n\tvar packed := PackedScene.new()\n\tpacked.pack(Node3D.new())\n\tDirAccess.make_dir_recursive_absolute(OUT.get_base_dir())\n\tResourceSaver.save(packed, OUT)\n\tprint(\"Saved \", OUT)\n",
    );
    write(
        "scripts/tools/preview_loaded.gd",
        "@tool\nextends EditorScript\n\nconst OUT := \"res://previews/loaded_preview.tscn\"\n\nfunc _run() -> void:\n\tResourceSaver.save(PackedScene.new(), OUT)\n\tvar again: PackedScene = load(OUT)\n",
    );
    let delete = |args: Value| async move {
        let mut args = args;
        args["project_path"] = json!(root);
        call("godot_delete_file", args).await
    };

    let used = delete(json!({"paths": ["res://previews/loaded_preview.tscn"]})).await;
    assert!(used.is_error, "{}", text(&used));
    let message = text(&used);
    assert!(message.contains("still used by 1 file(s)"), "{message}");
    assert!(message.contains("\"kind\": \"used\""), "{message}");
    assert!(root.join("previews/loaded_preview.tscn").exists());

    let dry =
        delete(json!({"paths": ["res://previews/bed_relief_preview.tscn"], "dry_run": true})).await;
    assert!(!dry.is_error, "{}", text(&dry));
    let report: Value = serde_json::from_str(&text(&dry)).expect("JSON report");
    assert_eq!(report["refused"], json!([]), "{report}");
    assert_eq!(report["references"][0]["written"], 1, "{report}");
    assert_eq!(report["references"][0]["used"], 0, "{report}");
    assert_eq!(
        report["references"][0]["referenced_by"][0],
        json!({"file": "res://scripts/tools/preview_bed_relief.gd", "by": ["path"], "kind": "written"}),
        "{report}"
    );
    assert!(
        report["warnings"].to_string().contains(
            "named only as a file that 1 script(s) write: res://scripts/tools/preview_bed_relief.gd"
        ),
        "{report}"
    );

    let deleted = delete(json!({"paths": ["res://previews/bed_relief_preview.tscn"]})).await;
    assert!(!deleted.is_error, "{}", text(&deleted));
    assert!(!root.join("previews/bed_relief_preview.tscn").exists());
    assert!(root.join("scripts/tools/preview_bed_relief.gd").exists());
}

/// Without an editor, godot_move_file moves a script with its .uid and a whole folder (scenes, an
/// imported image with its .import) on disk, renames the imported data to the name Godot derives
/// from the new path, rewrites every res:// mention in text files (project.godot and the moved
/// files included), updates the uid and global class caches, and names the binary resources that
/// still hold an old path. A dry run and every refusal leave the project as it was.
#[tokio::test]
async fn files_and_folders_are_moved_on_disk_with_their_references_rewritten() {
    let project = project_dir();
    let root = project.path();
    let write = |name: &str, bytes: &[u8]| {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, bytes).expect("fixture file");
    };
    let read = |name: &str| std::fs::read_to_string(root.join(name)).expect("readable file");
    let md5 = |path: &str| {
        // The md5 Godot names the imported data after.
        use md5::{Digest, Md5};
        Md5::digest(path.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let old_base = format!("icon.png-{}", md5("res://levels/level_01/icon.png"));
    let new_base = format!("icon.png-{}", md5("res://legacy/level_01/icon.png"));
    write(
        "project.godot",
        b"config_version=5\n\n[application]\n\nrun/main_scene=\"res://main.tscn\"\n\n[autoload]\n\nPlayer=\"*res://scripts/player.gd\"\n",
    );
    write("scripts/player.gd", b"class_name Player\nextends Node\n");
    write("scripts/player.gd.uid", b"uid://playerscript\n");
    write("scripts/player.gdshader", b"shader_type canvas_item;\n");
    write(
        "main.tscn",
        b"[gd_scene format=3 uid=\"uid://mainscene\"]\n\n[ext_resource type=\"Script\" uid=\"uid://playerscript\" path=\"res://scripts/player.gd\" id=\"1\"]\n[ext_resource type=\"PackedScene\" uid=\"uid://levelone\" path=\"res://levels/level_01/level.tscn\" id=\"2\"]\n[ext_resource type=\"Shader\" path=\"res://scripts/player.gdshader\" id=\"3\"]\n\n[node name=\"Main\" type=\"Node\"]\nscript = ExtResource(\"1\")\n",
    );
    write(
        "levels/level_01/level.tscn",
        b"[gd_scene format=3 uid=\"uid://levelone\"]\n\n[ext_resource type=\"Script\" uid=\"uid://enemyscript\" path=\"res://levels/level_01/enemy.gd\" id=\"1\"]\n[ext_resource type=\"Texture2D\" uid=\"uid://iconpng\" path=\"res://levels/level_01/icon.png\" id=\"2\"]\n\n[node name=\"Level\" type=\"Node\"]\nscript = ExtResource(\"1\")\n",
    );
    write(
        "levels/level_01/enemy.gd",
        b"extends Node\n\nconst ICON := preload(\"res://levels/level_01/icon.png\")\nconst FOLDER := \"res://levels/level_01\"\nconst OTHER := \"res://levels/level_010/x.tscn\"\n",
    );
    write("levels/level_01/enemy.gd.uid", b"uid://enemyscript\n");
    write("levels/level_01/icon.png", b"png bytes");
    write(
        "levels/level_01/icon.png.import",
        format!("[remap]\n\nimporter=\"texture\"\ntype=\"CompressedTexture2D\"\nuid=\"uid://iconpng\"\npath=\"res://.godot/imported/{old_base}.ctex\"\n\n[deps]\n\nsource_file=\"res://levels/level_01/icon.png\"\ndest_files=[\"res://.godot/imported/{old_base}.ctex\"]\n").as_bytes(),
    );
    write(&format!(".godot/imported/{old_base}.ctex"), b"texture");
    write(
        &format!(".godot/imported/{old_base}.md5"),
        b"source_md5=\"x\"\n",
    );
    write(
        "levels/old.scn",
        b"RSRC\x00\x00\x00\x17res://scripts/player.gd\x00binary",
    );
    // An empty uid cache, as Godot writes it: a zero entry count.
    write(".godot/uid_cache.bin", &[0, 0, 0, 0]);
    write(
        ".godot/global_script_class_cache.cfg",
        b"list=[{\n\"class\": &\"Player\",\n\"path\": \"res://scripts/player.gd\"\n}]\n",
    );
    let snapshot = || {
        let mut files = Vec::new();
        for entry in walk(root) {
            files.push((
                entry.strip_prefix(root).expect("inside").to_path_buf(),
                std::fs::read(&entry).expect("readable"),
            ));
        }
        files
    };
    let before = snapshot();
    let mv = |args: Value| async move {
        let mut args = args;
        args["project_path"] = json!(root);
        call("godot_move_file", args).await
    };
    let both = json!([
        {"from": "res://scripts/player.gd", "to": "res://scripts/actors/player.gd"},
        {"from": "res://levels/level_01", "to": "res://legacy/"},
    ]);

    // A dry run lists the moves and the rewrites and changes nothing.
    let dry = mv(json!({"moves": both, "dry_run": true})).await;
    assert!(!dry.is_error, "{}", text(&dry));
    let report: Value = serde_json::from_str(&text(&dry)).expect("JSON report");
    assert_eq!(report["source"], "disk", "{report}");
    assert_eq!(
        report["would_move"][1]["to"], "res://legacy/level_01",
        "{report}"
    );
    assert_eq!(
        report["files_moved"], 4,
        "player.gd, enemy.gd, icon.png, level.tscn: {report}"
    );
    let listed = report["would_rewrite"]["listed"].to_string();
    for file in [
        "res://main.tscn",
        "res://project.godot",
        "res://legacy/level_01/level.tscn",
        "res://legacy/level_01/enemy.gd",
        "res://legacy/level_01/icon.png.import",
    ] {
        assert!(listed.contains(file), "{file}: {report}");
    }
    assert_eq!(
        report["binary_references"],
        json!(["res://levels/old.scn"]),
        "{report}"
    );
    assert!(snapshot() == before, "a dry run changed files");

    // Every refusal names its reason, and nothing moves while anything is refused.
    std::fs::write(root.join("taken.gd"), "extends Node\n").expect("taken.gd");
    let before = snapshot();
    for (moves, needle) in [
        (
            json!([{"from": "res://scripts/player.gd", "to": "res://taken.gd"}]),
            "already exists",
        ),
        (
            json!([{"from": "res://scripts/player.gd", "to": "res://.godot/player.gd"}]),
            ".godot",
        ),
        (
            json!([{"from": "res://project.godot", "to": "res://other.godot"}]),
            "project file",
        ),
        (
            json!([{"from": "res://scripts/player.gd.uid", "to": "res://x.gd.uid"}]),
            "move player.gd instead",
        ),
        (
            json!([{"from": "res://levels", "to": "res://levels/inner/levels"}]),
            "into itself",
        ),
        (
            json!([{"from": "res://missing.gd", "to": "res://found.gd"}]),
            "does not exist",
        ),
        (
            json!([{"from": "res://../outside.gd", "to": "res://inside.gd"}]),
            "..",
        ),
        (
            json!([{"from": "res://scripts/player.gd", "to": "res://scripts/player.gd"}]),
            "already at",
        ),
        (
            json!([{"from": "res://taken.gd", "to": "res://addons/godot_mcp/taken.gd"}]),
            "addon",
        ),
        (
            json!([
                {"from": "res://levels/level_01", "to": "res://legacy/level_01"},
                {"from": "res://levels/level_01/enemy.gd", "to": "res://enemy.gd"},
            ]),
            "overlaps",
        ),
        (
            json!([
                {"from": "res://scripts/player.gd", "to": "res://actors/player.gd"},
                {"from": "res://taken.gd", "to": "res://actors/player.gd"},
            ]),
            "overlaps",
        ),
    ] {
        let refused = mv(json!({"moves": moves})).await;
        assert!(refused.is_error, "{moves}: {}", text(&refused));
        assert!(
            text(&refused).contains("Nothing was moved"),
            "{moves}: {}",
            text(&refused)
        );
        assert!(
            text(&refused).contains(needle),
            "{moves}: expected {needle:?} in {}",
            text(&refused)
        );
    }
    let mixed = mv(json!({"moves": [
        {"from": "res://scripts/player.gd", "to": "res://scripts/actors/player.gd"},
        {"from": "res://taken.gd", "to": "res://main.tscn"},
    ]}))
    .await;
    assert!(mixed.is_error, "{}", text(&mixed));
    assert!(snapshot() == before, "a refused call changed files");
    std::fs::remove_file(root.join("taken.gd")).expect("remove taken.gd");

    let moved = mv(json!({"moves": both})).await;
    assert!(!moved.is_error, "{}", text(&moved));
    let report: Value = serde_json::from_str(&text(&moved)).expect("JSON report");
    assert_eq!(report["rescan_needed"], true, "{report}");
    assert_eq!(
        report["moved"][0]["companions"],
        json!(["res://scripts/actors/player.gd.uid"]),
        "{report}"
    );
    assert_eq!(
        report["binary_references"],
        json!(["res://levels/old.scn"]),
        "{report}"
    );
    assert!(
        report["warnings"].to_string().contains("binary"),
        "{report}"
    );
    assert!(
        report["created_dirs"].to_string().contains("res://legacy"),
        "{report}"
    );
    for gone in [
        "scripts/player.gd",
        "scripts/player.gd.uid",
        "levels/level_01",
    ] {
        assert!(!root.join(gone).exists(), "{gone} still exists: {report}");
    }
    assert_eq!(read("scripts/actors/player.gd.uid"), "uid://playerscript\n");
    assert!(root.join("legacy/level_01/enemy.gd.uid").is_file());
    assert!(read("project.godot").contains("Player=\"*res://scripts/actors/player.gd\""));
    let main = read("main.tscn");
    assert!(
        main.contains("path=\"res://scripts/actors/player.gd\""),
        "{main}"
    );
    assert!(
        main.contains("path=\"res://legacy/level_01/level.tscn\""),
        "{main}"
    );
    assert!(
        main.contains("path=\"res://scripts/player.gdshader\""),
        "a longer name stays: {main}"
    );
    let level = read("legacy/level_01/level.tscn");
    assert!(
        level.contains("path=\"res://legacy/level_01/enemy.gd\""),
        "{level}"
    );
    assert!(
        level.contains("path=\"res://legacy/level_01/icon.png\""),
        "{level}"
    );
    let enemy = read("legacy/level_01/enemy.gd");
    assert!(
        enemy.contains("preload(\"res://legacy/level_01/icon.png\")"),
        "{enemy}"
    );
    assert!(
        enemy.contains("FOLDER := \"res://legacy/level_01\""),
        "{enemy}"
    );
    assert!(
        enemy.contains("\"res://levels/level_010/x.tscn\""),
        "another folder stays: {enemy}"
    );
    let import = read("legacy/level_01/icon.png.import");
    assert!(
        import.contains("source_file=\"res://legacy/level_01/icon.png\""),
        "{import}"
    );
    assert!(
        import.contains(&format!("res://.godot/imported/{new_base}.ctex")),
        "{import}"
    );
    assert!(!import.contains(&old_base), "{import}");
    for suffix in ["ctex", "md5"] {
        assert!(
            root.join(format!(".godot/imported/{new_base}.{suffix}"))
                .is_file(),
            "{suffix}"
        );
        assert!(
            !root
                .join(format!(".godot/imported/{old_base}.{suffix}"))
                .exists(),
            "{suffix}"
        );
    }
    let cache = std::fs::read(root.join(".godot/uid_cache.bin")).expect("uid cache");
    let cached = String::from_utf8_lossy(&cache);
    assert!(
        cached.contains("res://scripts/actors/player.gd"),
        "{cached}"
    );
    assert!(
        cached.contains("res://legacy/level_01/level.tscn"),
        "{cached}"
    );
    assert!(
        read(".godot/global_script_class_cache.cfg").contains("res://scripts/actors/player.gd")
    );

    // A file renamed in place; the old binary file is untouched.
    let renamed =
        mv(json!({"moves": [{"from": "res://main.tscn", "to": "res://start.tscn"}]})).await;
    assert!(!renamed.is_error, "{}", text(&renamed));
    assert!(read("project.godot").contains("run/main_scene=\"res://start.tscn\""));
    assert!(
        std::fs::read(root.join("levels/old.scn"))
            .expect("old.scn")
            .ends_with(b"binary")
    );

    // A single imported file takes its rewritten .import and its imported data along.
    let logo_base = format!("logo.png-{}", md5("res://art/logo.png"));
    let image = mv(
        json!({"moves": [{"from": "res://legacy/level_01/icon.png", "to": "res://art/logo.png"}]}),
    )
    .await;
    assert!(!image.is_error, "{}", text(&image));
    assert!(!root.join("legacy/level_01/icon.png.import").exists());
    let import = read("art/logo.png.import");
    assert!(
        import.contains("source_file=\"res://art/logo.png\""),
        "{import}"
    );
    assert!(
        import.contains(&format!("res://.godot/imported/{logo_base}.ctex")),
        "{import}"
    );
    assert!(
        root.join(format!(".godot/imported/{logo_base}.ctex"))
            .is_file()
    );
    assert!(read("legacy/level_01/level.tscn").contains("path=\"res://art/logo.png\""));

    let tools = ToolManager::list_tools();
    let tool = tools
        .iter()
        .find(|tool| tool.name == "godot_move_file")
        .expect("move tool listed");
    for word in [
        ".uid",
        ".import",
        "uid://",
        "dry_run",
        "binary",
        "rescan",
        ".godot/",
        "already exists",
    ] {
        assert!(
            tool.description.contains(word),
            "{word} missing: {}",
            tool.description
        );
    }
}

/// Every file under `dir`, sorted.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder)
            .expect("readable folder")
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn every_tool_declares_all_four_hints() {
    let listed = serde_json::to_value(ToolManager::list_tools()).expect("tools serialize");
    let tools = listed.as_array().expect("tool array");
    let hints = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"))["annotations"]
            .clone()
    };
    for tool in tools {
        let name = &tool["name"];
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(tool["annotations"][hint].is_boolean(), "{name} {hint}");
        }
        if tool["annotations"]["readOnlyHint"] == true {
            assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
            assert_eq!(tool["annotations"]["idempotentHint"], true, "{name}");
        }
    }
    for name in [
        "godot_get_scene_tree",
        "godot_read_script",
        "godot_read_shader",
        "godot_validate_shader",
        "godot_game_tree",
        "godot_code_references",
    ] {
        assert_eq!(hints(name)["readOnlyHint"], true, "{name}");
    }
    for name in [
        "godot_delete_file",
        "godot_move_file",
        "godot_remove_node",
        "godot_reparent_node",
        "godot_disconnect_signal",
        "godot_edit_script",
        "godot_edit_shader",
        "godot_create_shader",
        "godot_run_script",
        "godot_save_scene",
    ] {
        assert_eq!(hints(name)["readOnlyHint"], false, "{name}");
        assert_eq!(hints(name)["destructiveHint"], true, "{name}");
    }
    assert_eq!(hints("godot_add_node")["destructiveHint"], false);
    assert_eq!(hints("godot_edit_script")["idempotentHint"], false);
    assert_eq!(hints("godot_edit_shader")["idempotentHint"], false);
    assert_eq!(hints("godot_submit_feedback")["openWorldHint"], true);
    assert_eq!(hints("godot_get_scene_tree")["openWorldHint"], false);
}

#[tokio::test]
async fn the_project_tools_check_their_arguments_before_a_game_is_asked() {
    let many: Vec<String> = (0..65).map(|index| format!("state{index}")).collect();
    let long = "x".repeat(257);
    for (tool, args, needle) in [
        ("godot_game_state", json!({"names": many}), "64"),
        ("godot_game_state", json!({"names": [""]}), "names"),
        ("godot_game_state", json!({"names": [long.clone()]}), "256"),
        ("godot_game_state", json!({"names": [1]}), "names"),
        ("godot_game_command", json!({}), "name"),
        ("godot_game_command", json!({"name": ""}), "name"),
        ("godot_game_command", json!({"name": long}), "256"),
        (
            "godot_game_command",
            json!({"name": "grant", "args": [1]}),
            "args",
        ),
    ] {
        let result = call(tool, args.clone()).await;
        assert!(result.is_error, "{tool} {args}: {}", text(&result));
        assert!(
            text(&result).contains(needle),
            "{tool} {args}: expected {needle:?} in {}",
            text(&result)
        );
    }
    // A valid call without a game fails on the game, not on the arguments.
    for (tool, args) in [
        ("godot_game_state", json!({"names": ["level"]})),
        (
            "godot_game_command",
            json!({"name": "grant", "args": {"name": "x"}}),
        ),
    ] {
        let result = call(tool, args).await;
        assert!(result.is_error, "{tool}: {}", text(&result));
    }
}

#[test]
fn the_project_tools_are_listed_with_their_hints_and_say_what_a_command_may_do() {
    let listed = serde_json::to_value(ToolManager::list_tools()).expect("tools serialize");
    let tools = listed.as_array().expect("tool array");
    let find = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
            .clone()
    };
    let state = find("godot_game_state");
    assert_eq!(state["annotations"]["readOnlyHint"], true);
    assert_eq!(state["annotations"]["idempotentHint"], true);
    assert_eq!(state["inputSchema"]["properties"]["names"]["type"], "array");
    let command = find("godot_game_command");
    assert_eq!(command["annotations"]["readOnlyHint"], false);
    assert_eq!(command["annotations"]["destructiveHint"], true);
    assert_eq!(command["annotations"]["idempotentHint"], false);
    assert_eq!(command["inputSchema"]["required"], json!(["name"]));
    assert_eq!(
        command["inputSchema"]["properties"]["args"]["type"],
        "object"
    );
    let described = command["description"].as_str().unwrap_or("").to_lowercase();
    for word in ["project wrote", "files", "godot_mcp/adapter", "await"] {
        assert!(described.contains(word), "{word} missing: {described}");
    }
    let described = state["description"].as_str().unwrap_or("").to_lowercase();
    for word in ["godot_mcp/adapter", "commands", "bytes"] {
        assert!(described.contains(word), "{word} missing: {described}");
    }
}

#[test]
fn add_node_lists_a_scene_to_instance_beside_the_node_type() {
    let listed = serde_json::to_value(ToolManager::list_tools()).expect("tools serialize");
    let add = listed
        .as_array()
        .expect("tool array")
        .iter()
        .find(|tool| tool["name"] == "godot_add_node")
        .expect("godot_add_node")
        .clone();
    let schema = &add["inputSchema"];
    assert_eq!(schema["properties"]["scene"]["type"], "string", "{add}");
    assert_eq!(
        schema["properties"]["properties"]["type"], "object",
        "{add}"
    );
    assert!(schema.get("required").is_none(), "{add}");
    let described = add["description"].as_str().unwrap_or("");
    for word in ["scene", "node_type", "instance", "undo"] {
        assert!(described.contains(word), "{word} missing: {described}");
    }
}

#[tokio::test]
async fn add_node_needs_exactly_one_of_node_type_and_scene_before_the_editor_is_asked() {
    for (args, needle) in [
        (json!({"parent_node_path": "."}), "node_type or scene"),
        (
            json!({"node_type": "Node2D", "scene": "res://snag.tscn"}),
            "not both",
        ),
        (json!({"scene": " "}), "node_type or scene"),
    ] {
        let result = call("godot_add_node", args.clone()).await;
        assert!(result.is_error, "{args}: {}", text(&result));
        assert!(text(&result).contains(needle), "{args}: {}", text(&result));
        assert!(
            !text(&result).contains("bridge is not reachable"),
            "{args}: refused only after asking the editor: {}",
            text(&result)
        );
    }
}

/// A stand-in for the Godot executable that stays alive for a minute, like an editor left open.
fn lingering_godot(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("lingering_godot.bat");
        std::fs::write(&path, "@echo off\r\nping -n 61 127.0.0.1 > nul\r\n")
            .expect("write lingering godot");
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("lingering_godot.sh");
        std::fs::write(&path, "#!/bin/sh\nexec sleep 60\n").expect("write lingering godot");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod lingering godot");
        path
    }
}

/// Whether a process with this id still runs (Unix only: `kill -0` sends no signal).
#[cfg(unix)]
fn process_runs(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn launched_pid(result: &ToolResult) -> u32 {
    let shown = text(result);
    shown
        .split("PID: ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("no PID in {shown}"))
}

#[test]
fn close_editor_schema_offers_project_discard_and_timeout() {
    let listed = ToolManager::list_tools();
    let close = listed
        .iter()
        .find(|tool| tool.name == "godot_close_editor")
        .expect("godot_close_editor is listed");
    let schema = &close.input_schema;
    assert_eq!(schema["properties"]["project_path"]["type"], "string");
    assert_eq!(schema["properties"]["discard"]["type"], "boolean");
    assert_eq!(schema["properties"]["timeout_seconds"]["type"], "integer");
    assert!(schema.get("required").is_none(), "{schema}");
    for word in ["unsaved", "discard", "another project", "PID"] {
        assert!(
            close.description.contains(word),
            "{word} missing: {}",
            close.description
        );
    }
}

#[tokio::test]
async fn close_editor_asks_the_connected_editor_to_quit_and_waits_for_its_process() {
    use common::{MockBridge, Reply};
    use std::sync::Mutex;

    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    // The process that plays the editor; the fake bridge ends it when asked to quit.
    let editor = std::process::Command::new(lingering_godot(engine.path()))
        .spawn()
        .expect("spawn stand-in editor");
    let pid = editor.id();
    let editor = Arc::new(Mutex::new(Some(editor)));
    let dir = project.path().to_string_lossy().to_string();
    let bridge = MockBridge::start({
        let editor = Arc::clone(&editor);
        move |command| match command["type"].as_str() {
            Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
            Some("close_editor") => {
                let quitting = editor.lock().expect("editor lock").take();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    if let Some(mut child) = quitting {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                });
                Reply::Ok(json!({"closing": true, "pid": pid, "discarded_scenes": [], "discarded_scripts": []}))
            }
            _ => Reply::Ok(json!({})),
        }
    })
    .await;
    let cwd = tempfile::tempdir().expect("working dir");
    let manager = Arc::new(
        ToolManager::new(
            BridgeClient::new(bridge.port),
            CliRunner::new(PathBuf::from("unused-godot")),
        )
        .with_working_dir(cwd.path().to_path_buf()),
    );

    let result = Arc::clone(&manager)
        .call_tool(
            "godot_close_editor",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let shown = text(&result);
    assert!(shown.contains(&pid.to_string()), "{shown}");
    assert!(shown.contains("exited"), "{shown}");
    let close = bridge
        .received()
        .into_iter()
        .find(|command| command["type"] == "close_editor")
        .expect("close_editor was sent");
    assert_eq!(close["params"]["discard"], false, "{close}");
}

#[tokio::test]
async fn close_editor_reports_unsaved_changes_instead_of_closing() {
    use common::{MockBridge, Reply};

    let project = project_dir();
    let dir = project.path().to_string_lossy().to_string();
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some("close_editor") => Reply::Ok(json!({
            "closing": false,
            "unsaved_scenes": ["res://main.tscn"],
            "unsaved_scripts": ["res://player.gd"],
        })),
        _ => Reply::Ok(json!({})),
    })
    .await;
    let manager = Arc::new(
        ToolManager::new(
            BridgeClient::new(bridge.port),
            CliRunner::new(PathBuf::from("unused-godot")),
        )
        .with_working_dir(project.path().to_path_buf()),
    );

    let result = manager
        .clone()
        .call_tool("godot_close_editor", json!({}))
        .await;
    assert!(result.is_error, "{}", text(&result));
    let shown = text(&result);
    for needle in [
        "res://main.tscn",
        "res://player.gd",
        "discard",
        "not closed",
    ] {
        assert!(shown.contains(needle), "{needle} missing: {shown}");
    }
}

#[tokio::test]
async fn close_editor_never_closes_an_editor_that_has_another_project_open() {
    use common::{MockBridge, Reply};

    let mine = project_dir();
    let theirs = project_dir();
    let dir = theirs.path().to_string_lossy().to_string();
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        _ => Reply::Ok(json!({"closing": true, "pid": 1})),
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));

    let result = Arc::clone(&manager)
        .call_tool(
            "godot_close_editor",
            json!({"project_path": mine.path(), "discard": true}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let shown = text(&result);
    assert!(
        shown.contains(&theirs.path().display().to_string()),
        "the answer names the editor's own project: {shown}"
    );
    assert!(
        bridge
            .received()
            .iter()
            .all(|command| command["type"] != "close_editor"),
        "an editor of another project was asked to quit: {:?}",
        bridge.received()
    );
}

#[tokio::test]
async fn close_editor_without_any_editor_says_there_is_nothing_to_close() {
    let project = project_dir();
    let result = call(
        "godot_close_editor",
        json!({"project_path": project.path(), "discard": true}),
    )
    .await;
    assert!(result.is_error, "{}", text(&result));
    let shown = text(&result);
    assert!(shown.contains("No Godot editor"), "{shown}");
    assert!(shown.contains("did not launch"), "{shown}");
}

#[cfg(unix)]
#[tokio::test]
async fn close_editor_stops_an_editor_it_launched_only_with_discard_when_no_bridge_answers() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let manager = manager_in(project.path(), lingering_godot(engine.path()));

    let launched = Arc::clone(&manager)
        .call_tool("godot_launch_editor", json!({}))
        .await;
    assert!(!launched.is_error, "{}", text(&launched));
    let pid = launched_pid(&launched);
    assert!(process_runs(pid));

    let refused = Arc::clone(&manager)
        .call_tool("godot_close_editor", json!({}))
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    let shown = text(&refused);
    assert!(shown.contains(&pid.to_string()), "{shown}");
    assert!(shown.contains("discard"), "{shown}");
    assert!(process_runs(pid), "the editor was stopped without discard");

    let closed = Arc::clone(&manager)
        .call_tool("godot_close_editor", json!({"discard": true}))
        .await;
    assert!(!closed.is_error, "{}", text(&closed));
    assert!(
        text(&closed).contains(&pid.to_string()),
        "{}",
        text(&closed)
    );
    assert!(!process_runs(pid), "the editor still runs");

    let again = manager
        .call_tool("godot_close_editor", json!({"discard": true}))
        .await;
    assert!(again.is_error, "{}", text(&again));
    assert!(text(&again).contains("No Godot editor"), "{}", text(&again));
}

#[cfg(unix)]
#[tokio::test]
async fn close_editor_leaves_an_editor_launched_for_another_project_running() {
    let mine = project_dir();
    let theirs = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let manager = manager_in(cwd.path(), lingering_godot(engine.path()));

    let launched = Arc::clone(&manager)
        .call_tool(
            "godot_launch_editor",
            json!({"project_path": theirs.path()}),
        )
        .await;
    assert!(!launched.is_error, "{}", text(&launched));
    let pid = launched_pid(&launched);

    let result = Arc::clone(&manager)
        .call_tool(
            "godot_close_editor",
            json!({"project_path": mine.path(), "discard": true}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(process_runs(pid), "the other project's editor was stopped");

    let cleanup = manager
        .call_tool(
            "godot_close_editor",
            json!({"project_path": theirs.path(), "discard": true}),
        )
        .await;
    assert!(!cleanup.is_error, "{}", text(&cleanup));
}

/// The presets answer the stand-in engine gives for the preset script: one preset, "Data".
#[cfg(unix)]
const ONE_PRESET: &str = r#"GODOT_MCP_PRESETS={"file_exists":true,"presets":[{"index":0,"name":"Data","platform":"Linux","export_path":"build/data.pck","options":{}}]}"#;

/// A stand-in for the Godot executable for the export tools. It appends each command line to
/// `calls.txt` in `dir`, answers the preset script with `presets`, succeeds on `--import`, and on
/// an export runs `on_export` with the output path as `$out`.
#[cfg(unix)]
fn exporting_godot(dir: &Path, presets: &str, on_export: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("calls.txt");
    let path = dir.join("exporting_godot.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nfor out; do :; done\ncase \" $* \" in\n  *' --script '*) echo '{presets}' ;;\n  *' --import '*) echo 'imported' ;;\n  *' --export-'*) {on_export} ;;\nesac\n",
            calls.display()
        ),
    )
    .expect("write exporting godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod exporting godot");
    (path, calls)
}

#[cfg(unix)]
#[tokio::test]
async fn an_export_imports_first_and_reports_the_written_pack() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = exporting_godot(
        engine.path(),
        ONE_PRESET,
        "echo 'savepack: end' ; printf 'GDPC0123456789' > \"$out\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Data", "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(report["mode"], "pack");
    assert_eq!(report["size_bytes"], 14);
    assert_eq!(report["import"]["ran"], true);
    assert!(report["log"].as_str().unwrap_or("").contains("savepack"));
    let output = report["output_path"].as_str().expect("output path");
    assert!(
        Path::new(output).is_absolute() && output.ends_with("build/data.pck"),
        "the preset's export_path, made absolute: {output}"
    );

    let calls = std::fs::read_to_string(&calls).expect("calls");
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 3, "presets, import, export: {calls}");
    assert!(lines[1].ends_with("--import"), "{calls}");
    assert!(
        lines[2].ends_with(&format!("--export-pack Data {output}")),
        "{calls}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_export_runs_the_godot_executable_named_by_godot_path() {
    let project = project_dir();
    let configured = tempfile::tempdir().expect("configured engine dir");
    let (default_godot, default_calls) = exporting_godot(configured.path(), ONE_PRESET, "exit 1");
    let custom = tempfile::tempdir().expect("custom engine dir");
    let (custom_godot, custom_calls) = exporting_godot(
        custom.path(),
        ONE_PRESET,
        "printf 'GDPC0123456789' > \"$out\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    // The person lists the custom build next to another executable, separated as PATH is.
    let listed = std::env::join_paths([cwd.path().join("other_godot"), custom_godot.clone()])
        .expect("join paths");
    let tools = Arc::new(
        ToolManager::new(
            BridgeClient::new(free_port()),
            CliRunner::new(default_godot),
        )
        .with_working_dir(cwd.path().to_path_buf())
        .with_godot_paths(Some(PathBuf::from(listed))),
    );
    let result = tools
        .call_tool(
            "godot_export_project",
            json!({
                "preset": "Data",
                "project_path": project.path(),
                "godot_path": custom_godot,
            }),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(
        report["godot_path"],
        custom_godot.display().to_string(),
        "the answer names the executable that exported"
    );
    let calls = std::fs::read_to_string(&custom_calls).expect("custom calls");
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 3, "presets, import, export: {calls}");
    assert!(lines[1].ends_with("--import"), "{calls}");
    assert!(lines[2].contains("--export-pack Data "), "{calls}");
    assert!(
        !default_calls.exists(),
        "GODOT_PATH is not run when godot_path is given"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_godot_path_that_is_not_an_absolute_executable_is_refused_before_godot_runs() {
    use std::os::unix::fs::PermissionsExt;
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = exporting_godot(engine.path(), ONE_PRESET, "exit 1");
    let plain = engine.path().join("not_executable");
    std::fs::write(&plain, "#!/bin/sh\n").expect("write plain file");
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let cases = [
        json!("godot.macos.editor.arm64"),
        json!("-v"),
        json!(engine.path().join("missing_godot")),
        json!(engine.path()),
        json!(plain),
        json!(""),
    ];
    let cwd = tempfile::tempdir().expect("working dir");
    let tools = manager_in(cwd.path(), godot);
    for godot_path in cases {
        let result = Arc::clone(&tools)
            .call_tool(
                "godot_export_project",
                json!({
                    "preset": "Data",
                    "project_path": project.path(),
                    "godot_path": godot_path,
                }),
            )
            .await;
        assert!(result.is_error, "{godot_path} is refused");
        let message = text(&result);
        assert!(message.contains("godot_path"), "{godot_path}: {message}");
        assert!(
            message.contains("absolute path"),
            "says what to pass: {message}"
        );
    }
    assert!(!calls.exists(), "no Godot ran: the default one either");
}

/// An executable the person did not list in GODOT_MCP_GODOT_PATHS is refused before anything
/// runs, even when it is a working Godot: a call steered by text in a project must not choose
/// the programs the server runs. A link to a listed executable is that executable.
#[cfg(unix)]
#[tokio::test]
async fn a_godot_path_the_person_did_not_allow_is_refused_before_godot_runs() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = exporting_godot(engine.path(), ONE_PRESET, "exit 1");
    let other = tempfile::tempdir().expect("other engine dir");
    let (unlisted, unlisted_calls) = exporting_godot(
        other.path(),
        ONE_PRESET,
        "printf 'GDPC0123456789' > \"$out\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let tools = manager_in(cwd.path(), godot.clone());
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_export_project",
            json!({
                "preset": "Data",
                "project_path": project.path(),
                "godot_path": unlisted,
            }),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(
        message.contains("not one of the Godot executables"),
        "{message}"
    );
    assert!(
        message.contains("GODOT_MCP_GODOT_PATHS"),
        "names the setting: {message}"
    );
    assert!(!calls.exists(), "GODOT_PATH did not run");
    assert!(
        !unlisted_calls.exists(),
        "the unlisted executable did not run"
    );

    // GODOT_PATH itself, named through a link, is always allowed.
    let link = cwd.path().join("godot_link");
    std::os::unix::fs::symlink(&godot, &link).expect("link");
    let through_link = tools
        .call_tool(
            "godot_export_project",
            json!({
                "preset": "Data",
                "project_path": project.path(),
                "godot_path": link,
            }),
        )
        .await;
    assert!(
        !text(&through_link).contains("not one of the Godot executables"),
        "{}",
        text(&through_link)
    );
    assert!(calls.exists(), "GODOT_PATH ran through the link");
}

/// A link that names an allowed executable is checked once and then not followed again: the
/// server runs the executable the person listed, so a link changed after the check cannot
/// swap in another program.
#[cfg(unix)]
#[tokio::test]
async fn a_godot_path_given_through_a_link_runs_the_listed_executable() {
    let project = project_dir();
    let configured = tempfile::tempdir().expect("configured engine dir");
    let (default_godot, _) = exporting_godot(configured.path(), ONE_PRESET, "exit 1");
    let custom = tempfile::tempdir().expect("custom engine dir");
    let (custom_godot, custom_calls) = exporting_godot(
        custom.path(),
        ONE_PRESET,
        "printf 'GDPC0123456789' > \"$out\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let link = cwd.path().join("godot_link");
    std::os::unix::fs::symlink(&custom_godot, &link).expect("link");
    let tools = Arc::new(
        ToolManager::new(
            BridgeClient::new(free_port()),
            CliRunner::new(default_godot),
        )
        .with_working_dir(cwd.path().to_path_buf())
        .with_godot_paths(Some(custom_godot.clone())),
    );
    let result = tools
        .call_tool(
            "godot_export_project",
            json!({
                "preset": "Data",
                "project_path": project.path(),
                "godot_path": link,
            }),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(
        report["godot_path"],
        custom_godot.display().to_string(),
        "the listed executable ran, not the link"
    );
    assert!(custom_calls.exists(), "the listed executable exported");
}

#[cfg(unix)]
#[tokio::test]
async fn an_unknown_preset_is_refused_before_anything_is_imported() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = exporting_godot(engine.path(), ONE_PRESET, "exit 1");
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Web", "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(message.contains("\"Data\""), "names the presets: {message}");
    assert!(message.contains("godot_set_export_preset"), "{message}");
    let calls = std::fs::read_to_string(&calls).expect("calls");
    assert_eq!(
        calls.lines().count(),
        1,
        "only the preset list ran: {calls}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_missing_export_template_is_named_with_a_way_out() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(
        engine.path(),
        ONE_PRESET,
        "echo 'ERROR: Cannot export project with preset \"Data\" due to configuration errors:' >&2; echo 'No export template found at the expected path:' >&2; exit 1",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Data", "mode": "release", "output_path": "build/game.x86_64",
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(message.contains("exit code 1"), "{message}");
    assert!(message.contains("Manage Export Templates"), "{message}");
    assert!(message.contains("custom_template/release"), "{message}");
    assert!(message.contains("Cannot export project"), "{message}");
}

#[cfg(unix)]
#[tokio::test]
async fn an_export_that_writes_no_file_is_an_error() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(engine.path(), ONE_PRESET, "exit 0");
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Data", "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    assert!(text(&result).contains("wrote no file"), "{}", text(&result));
}

/// Presets of the Apple platforms whose exports write folders: a macOS .app and an iOS Xcode project.
#[cfg(unix)]
const APPLE_PRESETS: &str = r#"GODOT_MCP_PRESETS={"file_exists":true,"presets":[{"index":0,"name":"Mac","platform":"macOS","export_path":"build/mac/Game.app","options":{}},{"index":1,"name":"Phone","platform":"iOS","export_path":"build/ios/Game.ipa","options":{"application/export_project_only":true}}]}"#;

#[cfg(unix)]
#[tokio::test]
async fn a_macos_export_to_an_app_bundle_reports_the_bundle() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(
        engine.path(),
        APPLE_PRESETS,
        "rm -rf \"$out/Contents\"; mkdir -p \"$out/Contents/MacOS\" && printf '<plist/>' > \"$out/Contents/Info.plist\" && printf 'BIN' > \"$out/Contents/MacOS/Game\" && ln -s MacOS/Game \"$out/Contents/link\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let manager = manager_in(cwd.path(), godot);
    for attempt in ["first export", "export over the existing bundle"] {
        let result = manager
            .clone()
            .call_tool(
                "godot_export_project",
                json!({"preset": "Mac", "mode": "release", "project_path": project.path()}),
            )
            .await;
        assert!(!result.is_error, "{attempt}: {}", text(&result));
        let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
        assert_eq!(report["ok"], true, "{attempt}");
        assert_eq!(report["output_kind"], "app_bundle", "{attempt}");
        assert_eq!(
            report["size_bytes"], 11,
            "{attempt}: files only, links not followed"
        );
        // Directory mtimes have one-second resolution on some file systems.
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_app_bundle_without_info_plist_is_an_error() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(
        engine.path(),
        APPLE_PRESETS,
        "mkdir -p \"$out/Contents/MacOS\" && printf 'BIN' > \"$out/Contents/MacOS/Game\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Mac", "mode": "release", "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    assert!(
        text(&result).contains("Contents/Info.plist"),
        "{}",
        text(&result)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_stale_app_bundle_is_not_taken_for_a_new_export() {
    let project = project_dir();
    let bundle = project.path().join("build/mac/Game.app/Contents");
    std::fs::create_dir_all(&bundle).expect("old bundle");
    std::fs::write(bundle.join("Info.plist"), "<plist/>").expect("old plist");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(engine.path(), APPLE_PRESETS, "exit 0");
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Mac", "mode": "release", "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    assert!(text(&result).contains("wrote no file"), "{}", text(&result));
}

#[cfg(unix)]
#[tokio::test]
async fn a_tvos_project_only_export_reports_the_xcode_project_without_a_zip() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(
        engine.path(),
        r#"GODOT_MCP_PRESETS={"file_exists":true,"presets":[{"index":0,"name":"TV","platform":"tvOS","export_path":"build/Game.zip","options":{"application/export_project_only":true}}]}"#,
        r#"d=$(dirname "$out"); mkdir -p "$d/Game.xcodeproj" && printf 'pbx' > "$d/Game.xcodeproj/project.pbxproj""#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "TV", "mode": "release", "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(report["output_kind"], "xcode_project");
    assert!(
        report["xcode_project"]
            .as_str()
            .is_some_and(|path| path.ends_with("build/Game.xcodeproj")),
        "{report}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_ios_project_only_export_reports_the_xcode_project() {
    let project = project_dir();
    // A package from an earlier full export stays next to the new project.
    std::fs::create_dir_all(project.path().join("build/ios")).expect("ios folder");
    std::fs::write(project.path().join("build/ios/Game.ipa"), "old").expect("old package");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = exporting_godot(
        engine.path(),
        APPLE_PRESETS,
        "d=$(dirname \"$out\"); mkdir -p \"$d/Game.xcodeproj\" \"$d/Game\" && printf 'pbx' > \"$d/Game.xcodeproj/project.pbxproj\" && printf 'PCK' > \"$d/Game/Game.pck\"",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_export_project",
            json!({"preset": "Phone", "mode": "release", "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(report["output_kind"], "xcode_project");
    assert!(
        report["xcode_project"]
            .as_str()
            .is_some_and(|path| path.ends_with("build/ios/Game.xcodeproj")),
        "{report}"
    );
    assert_eq!(report["size_bytes"], 3);
}

#[cfg(unix)]
#[tokio::test]
async fn export_outputs_and_preset_names_are_checked_before_godot_runs() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = exporting_godot(engine.path(), ONE_PRESET, "exit 0");
    let cwd = tempfile::tempdir().expect("working dir");
    let manager = manager_in(cwd.path(), godot);
    for (args, expected) in [
        (json!({"preset": "--script"}), "starts with '-'"),
        (
            json!({"preset": "Data", "output_path": "../outside.pck"}),
            "Parent directory",
        ),
        (
            json!({"preset": "Data", "output_path": "build/data.exe"}),
            ".pck or .zip",
        ),
        (
            json!({"preset": "Data", "output_path": "project.godot", "mode": "release"}),
            "project file",
        ),
    ] {
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = Arc::clone(&manager)
            .call_tool("godot_export_project", args.clone())
            .await;
        assert!(result.is_error, "{args}");
        assert!(
            text(&result).contains(expected),
            "{args}: {}",
            text(&result)
        );
    }
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        !calls.contains("--export-") && !calls.contains("--import"),
        "nothing was imported or exported: {calls}"
    );
}

/// A stand-in for the Godot executable for `godot_run_pack`. It appends its working directory
/// and its command line to `calls.txt` in `dir`, then runs `body`.
#[cfg(unix)]
fn pack_running_godot(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("calls.txt");
    let path = dir.join("pack_godot.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$PWD|$*\" >> '{}'\n{body}\n",
            calls.display()
        ),
    )
    .expect("write pack godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod pack godot");
    (path, calls)
}

/// A project with an exported pack at build/game.pck.
#[cfg(unix)]
fn project_with_pack() -> tempfile::TempDir {
    let project = project_dir();
    std::fs::create_dir_all(project.path().join("build")).expect("build dir");
    std::fs::write(project.path().join("build/game.pck"), "GDPC").expect("pack");
    project
}

#[cfg(unix)]
#[tokio::test]
async fn a_pack_run_names_the_files_the_trimmed_pack_lacks() {
    let project = project_with_pack();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = pack_running_godot(
        engine.path(),
        "echo 'Godot Engine v4.8.beta1 - https://godotengine.org'\necho 'game started'\n\
         echo 'ERROR: Resource file not found: res://levels/two.tscn (expected type: PackedScene)' >&2\n\
         echo '   at: _load (core/io/resource_loader.cpp:345)' >&2\n\
         echo \"ERROR: Can't open file from path 'res://data/items.json'.\" >&2\n\
         echo '   at: get_file_as_string (core/io/file_access.cpp:870)' >&2\n\
         echo 'ERROR: Resource file not found: res://levels/two.tscn (expected type: PackedScene)' >&2\n\
         echo 'WARNING: slow frame' >&2\n\
         sleep 30",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_run_pack",
            json!({"pack_path": "res://build/game.pck", "scene": "res://main.tscn",
                   "user_args": ["--skip-intro"], "seconds": 1,
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error, "a pack that misses files fails");
    let message = text(&result);
    assert!(message.contains("2 file(s)"), "{message}");
    assert!(
        message.contains("export_files"),
        "says how to fix it: {message}"
    );
    let details = message
        .split_once("Details:\n")
        .map(|(_, rest)| rest)
        .expect("details");
    let report: Value = serde_json::from_str(&details[..details.rfind('}').expect("JSON end") + 1])
        .expect("JSON details");
    assert_eq!(report["ok"], false);
    assert_eq!(report["ran_full_time"], true, "{report}");
    assert_eq!(
        report["missing_resources"],
        json!(["res://levels/two.tscn", "res://data/items.json"]),
        "each missing file once, in the order Godot named them: {report}"
    );
    assert_eq!(
        report["errors"].as_array().map(Vec::len),
        Some(3),
        "{report}"
    );
    assert_eq!(report["warnings"], json!(["WARNING: slow frame"]));
    assert!(
        report["log"]
            .as_str()
            .unwrap_or("")
            .contains("game started")
    );
    assert!(
        !report["log"]
            .as_str()
            .unwrap_or("")
            .contains("Godot Engine v")
    );

    let calls = std::fs::read_to_string(&calls).expect("calls");
    let (dir, line) = calls.trim().split_once('|').expect("cwd and arguments");
    let pack = std::fs::canonicalize(project.path().join("build/game.pck")).expect("pack");
    assert!(
        line.starts_with(&format!(
            "--main-pack {} --headless --scene res://main.tscn -- --skip-intro",
            pack.display()
        )) || line.starts_with(&format!(
            "--main-pack {} --headless --scene res://main.tscn -- --skip-intro",
            project.path().join("build/game.pck").display()
        )),
        "{line}"
    );
    let project_real = std::fs::canonicalize(project.path()).expect("project");
    assert!(
        !Path::new(dir).starts_with(&project_real) && !Path::new(dir).starts_with(project.path()),
        "Godot does not run inside the project, whose project.godot would be found: {dir}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_clean_pack_run_is_ok_and_stopped_after_its_time() {
    let project = project_with_pack();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = pack_running_godot(engine.path(), "echo 'hello from the pack'\nsleep 30");
    let cwd = tempfile::tempdir().expect("working dir");
    let started = std::time::Instant::now();
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_run_pack",
            json!({"pack_path": "build/game.pck", "headless": false, "seconds": 1,
                   "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(report["ran_full_time"], true);
    assert_eq!(report["exit_code"], Value::Null);
    assert_eq!(report["missing_resources"], json!([]));
    assert_eq!(report["errors"], json!([]));
    assert!(
        report["log"]
            .as_str()
            .unwrap_or("")
            .contains("hello from the pack")
    );
    let calls = std::fs::read_to_string(&calls).expect("calls");
    assert!(
        !calls.contains("--headless"),
        "headless false opens a window: {calls}"
    );
    assert!(
        !calls.contains(" -- "),
        "no user args, no separator: {calls}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_pack_that_quits_early_with_an_error_fails() {
    let project = project_with_pack();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = pack_running_godot(
        engine.path(),
        "echo 'Error: Couldn'\\''t load project data at path \".\". Is the .pck file missing?' >&2\nexit 1",
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_run_pack",
            json!({"pack_path": "build/game.pck", "seconds": 5,
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(message.contains("exit code 1"), "{message}");
    assert!(
        message.contains("load project data"),
        "quotes Godot: {message}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_pack_that_quits_cleanly_before_its_time_is_ok() {
    let project = project_with_pack();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = pack_running_godot(engine.path(), "echo 'done'\nexit 0");
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_run_pack",
            json!({"pack_path": "build/game.pck", "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(report["ran_full_time"], false);
    assert_eq!(report["exit_code"], 0);
}

#[cfg(unix)]
#[tokio::test]
async fn pack_run_arguments_are_checked_before_godot_runs() {
    let project = project_with_pack();
    std::fs::write(project.path().join("build/game.exe"), "MZ").expect("exe");
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = pack_running_godot(engine.path(), "exit 0");
    let cwd = tempfile::tempdir().expect("working dir");
    let manager = manager_in(cwd.path(), godot);
    for (args, expected) in [
        (json!({}), "pack_path"),
        (json!({"pack_path": "build/other.pck"}), "no file"),
        (json!({"pack_path": "../outside.pck"}), "Parent directory"),
        (json!({"pack_path": "build/game.exe"}), ".pck or .zip"),
        (
            json!({"pack_path": "build/game.pck", "scene": "main.tscn"}),
            "res://",
        ),
        (
            json!({"pack_path": "build/game.pck", "scene": "res://../x.tscn"}),
            "res://",
        ),
        (
            json!({"pack_path": "build/game.pck", "seconds": 0}),
            "seconds",
        ),
        (
            json!({"pack_path": "build/game.pck", "seconds": 601}),
            "seconds",
        ),
        (
            json!({"pack_path": "build/game.pck", "user_args": ["--godot-mcp-hold"]}),
            "--godot-mcp-",
        ),
    ] {
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = Arc::clone(&manager)
            .call_tool("godot_run_pack", args.clone())
            .await;
        assert!(result.is_error, "{args}");
        assert!(
            text(&result).contains(expected),
            "{args}: {}",
            text(&result)
        );
    }
    assert!(
        std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .is_empty(),
        "Godot never ran"
    );
}

#[tokio::test]
async fn a_preset_is_not_changed_while_the_editor_has_the_project_open() {
    let project = project_dir();
    let bridge = editor_with_open_tab(project.path(), false).await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = Arc::clone(&manager)
        .call_tool(
            "godot_set_export_preset",
            json!({"name": "webOS", "create": true, "platform": "Linux",
                   "options": {"binary_format/architecture": "arm32"},
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error);
    assert!(
        text(&result).contains("godot_close_editor"),
        "{}",
        text(&result)
    );
    assert!(!project.path().join("export_presets.cfg").exists());
}

#[tokio::test]
async fn creating_a_preset_needs_a_platform() {
    let project = project_dir();
    let result = call(
        "godot_set_export_preset",
        json!({"name": "webOS", "create": true, "project_path": project.path()}),
    )
    .await;
    assert!(result.is_error);
    assert!(
        text(&result).contains("platform is required"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn an_export_filter_and_export_files_are_checked_before_godot_runs() {
    let project = project_dir();
    for (args, expected) in [
        (
            json!({"name": "Data", "export_filter": "everything"}),
            "customized",
        ),
        (
            json!({"name": "Data", "export_files": "res://main.tscn"}),
            "must be an array",
        ),
        (
            json!({"name": "Data", "export_files": ["res://../secret.tscn"]}),
            "no '..'",
        ),
        (
            json!({"name": "Data", "export_files": ["/etc/passwd"]}),
            "no absolute path",
        ),
        (
            json!({"name": "Data", "export_files": [7]}),
            "must be a string",
        ),
        (
            json!({"name": "Data", "options": {"storyboard/custom_image\u{ff20}2x": ""}}),
            "ASCII @",
        ),
    ] {
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = call("godot_set_export_preset", args.clone()).await;
        assert!(result.is_error, "{args}");
        assert!(
            text(&result).contains(expected),
            "{args}: {}",
            text(&result)
        );
    }
    assert!(!project.path().join("export_presets.cfg").exists());
}

const WATER: &str = "shader_type spatial;\n\nuniform float depth = 1.0;\n\nvoid fragment() {\n\tALBEDO = vec3(0.1, 0.3, depth);\n}\n";

fn shader_args(project: &Path, path: &str) -> Value {
    json!({"shader_path": path, "project_path": project})
}

#[tokio::test]
async fn create_shader_without_an_editor_writes_the_code_and_a_uid() {
    let project = project_dir();
    let p = project.path();
    let mut args = shader_args(p, "res://themes/world/pond_water.gdshader");
    args["code"] = json!(WATER);
    let answer = script_answer(&call("godot_create_shader", args.clone()).await);
    assert_eq!(answer["path"], "res://themes/world/pond_water.gdshader");
    assert_eq!(answer["created"], true);
    assert_eq!(answer["source"], "file");
    assert_eq!(answer["editor_consulted"], false);
    let file = p.join("themes/world/pond_water.gdshader");
    assert_eq!(
        std::fs::read_to_string(&file).expect("shader"),
        WATER,
        "the code is written as given, tabs included"
    );
    let uid = std::fs::read_to_string(p.join("themes/world/pond_water.gdshader.uid"))
        .expect("a new shader gets a .uid file");
    assert_eq!(answer["uid"], uid.trim());
    assert!(uid.starts_with("uid://") && uid.ends_with('\n'), "{uid:?}");

    // The label is the one a read gives, so an edit can follow at once.
    let read = script_answer(
        &call(
            "godot_read_shader",
            shader_args(p, "res://themes/world/pond_water.gdshader"),
        )
        .await,
    );
    assert_eq!(read["text"], WATER);
    assert_eq!(read["version"], answer["version"]);

    // An existing file is kept unless overwrite is asked for; then its uid is kept too.
    args["code"] = json!("shader_type canvas_item;\n");
    let refused = call("godot_create_shader", args.clone()).await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("overwrite: true"),
        "{}",
        text(&refused)
    );
    assert_eq!(std::fs::read_to_string(&file).expect("shader"), WATER);
    args["overwrite"] = json!(true);
    let replaced = script_answer(&call("godot_create_shader", args).await);
    assert_eq!(replaced["created"], false);
    assert_eq!(replaced["uid"], uid.trim());
    assert_eq!(
        std::fs::read_to_string(&file).expect("shader"),
        "shader_type canvas_item;\n"
    );
    assert_eq!(
        files_in(&p.join("themes/world")),
        vec!["pond_water.gdshader", "pond_water.gdshader.uid"],
        "no temporary file is left"
    );

    // An include is a shader file too; its existing .uid is not replaced.
    std::fs::write(p.join("common.gdshaderinc.uid"), "uid://bkeepme\n").expect("uid");
    let mut include = shader_args(p, "res://common.gdshaderinc");
    include["code"] = json!("float wave(float x) {\n\treturn sin(x);\n}\n");
    let answer = script_answer(&call("godot_create_shader", include).await);
    assert_eq!(answer["uid"], "uid://bkeepme");
}

#[tokio::test]
async fn shader_tools_refuse_what_they_should_with_a_fix() {
    let project = project_dir();
    let p = project.path();
    std::fs::write(p.join("water.gdshader"), WATER).expect("shader");
    std::fs::write(p.join("notes.txt"), "hello\n").expect("notes");
    let before = files_in(p);
    let refused = |tool: &'static str, args: Value, needle: &'static str| async move {
        let result = call(tool, args).await;
        assert!(result.is_error, "{tool} should refuse: {}", text(&result));
        assert!(
            text(&result).contains(needle),
            "{tool}: {:?} should mention {needle:?}",
            text(&result)
        );
    };
    let with_code = |path: &str| {
        let mut args = shader_args(p, path);
        args["code"] = json!("shader_type spatial;\n");
        args
    };
    refused(
        "godot_create_shader",
        with_code("res://water.gd"),
        ".gdshader",
    )
    .await;
    refused(
        "godot_create_shader",
        with_code("res://../outside.gdshader"),
        "..",
    )
    .await;
    refused(
        "godot_create_shader",
        shader_args(p, "res://new.gdshader"),
        "code",
    )
    .await;
    let mut big = shader_args(p, "res://big.gdshader");
    big["code"] = json!("/".repeat(1_048_577));
    refused("godot_create_shader", big, "1 MiB").await;
    refused(
        "godot_read_shader",
        shader_args(p, "res://missing.gdshader"),
        "godot_create_shader",
    )
    .await;
    refused(
        "godot_read_shader",
        shader_args(p, "res://notes.txt"),
        ".gdshader",
    )
    .await;
    let edit = |old: &str, new: &str| {
        let mut args = shader_args(p, "res://water.gdshader");
        args["old_text"] = json!(old);
        args["new_text"] = json!(new);
        args
    };
    refused("godot_edit_shader", edit("depth = 3.0", "x"), "0 times").await;
    refused("godot_edit_shader", edit("depth", "x"), "2 times").await;
    let mut stale = edit("depth = 1.0", "depth = 2.0");
    stale["version"] = json!("0000000000000000");
    refused("godot_edit_shader", stale, "godot_read_shader").await;
    refused(
        "godot_validate_shader",
        shader_args(p, "res://missing.gdshader"),
        "godot_create_shader",
    )
    .await;
    refused(
        "godot_validate_shader",
        shader_args(p, "res://notes.txt"),
        ".gdshader",
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(p.join("water.gdshader")).expect("shader"),
        WATER
    );
    assert_eq!(files_in(p), before, "a refusal writes nothing");
}

#[tokio::test]
async fn edit_shader_without_an_editor_replaces_one_fragment() {
    let project = project_dir();
    let p = project.path();
    std::fs::write(p.join("water.gdshader"), WATER.replace('\n', "\r\n")).expect("shader");
    let read =
        script_answer(&call("godot_read_shader", shader_args(p, "res://water.gdshader")).await);
    assert_eq!(read["text"], WATER, "text is given with \\n");
    let mut args = shader_args(p, "res://water.gdshader");
    args["old_text"] = json!("\tALBEDO = vec3(0.1, 0.3, depth);");
    args["new_text"] = json!("\tALBEDO = vec3(0.1, 0.3, depth);\n\tROUGHNESS = 0.2;");
    args["version"] = read["version"].clone();
    let answer = script_answer(&call("godot_edit_shader", args).await);
    assert_eq!(answer["replaced"], 1);
    assert_eq!(answer["source"], "file");
    assert_eq!(
        std::fs::read_to_string(p.join("water.gdshader")).expect("shader"),
        WATER
            .replace("depth);\n", "depth);\n\tROUGHNESS = 0.2;\n")
            .replace('\n', "\r\n"),
        "the file keeps its line endings"
    );
}

#[tokio::test]
async fn shader_tools_ask_the_editor_first() {
    use common::{MockBridge, Reply};
    let project = project_dir();
    std::fs::write(project.path().join("water.gdshader"), WATER).expect("shader");
    let open_dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": open_dir})),
        Some("read_shader") => Reply::Ok(json!({
            "path": "res://water.gdshader", "text": "// typed\n", "source": "editor",
            "dirty": true, "version": "0123456789abcdef"
        })),
        Some("create_shader") => Reply::Err(
            "res://water.gdshader has unsaved changes in the shader editor, so it was not overwritten."
                .into(),
        ),
        _ => Reply::Err("unexpected command".into()),
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let read = manager
        .clone()
        .call_tool(
            "godot_read_shader",
            shader_args(project.path(), "res://water.gdshader"),
        )
        .await;
    let read = script_answer(&read);
    assert_eq!(read["source"], "editor");
    assert_eq!(
        read["project_dir"],
        project.path().to_string_lossy().replace('\\', "/")
    );

    // A refusal from a live editor is returned as it is; the file is not written instead.
    let mut args = shader_args(project.path(), "res://water.gdshader");
    args["code"] = json!("shader_type spatial;\n");
    args["overwrite"] = json!(true);
    let refused = manager.clone().call_tool("godot_create_shader", args).await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("unsaved changes"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("water.gdshader")).expect("shader"),
        WATER
    );
    let sent: Vec<Value> = bridge.received();
    assert!(sent.iter().any(|command| command["type"] == "create_shader"
        && command["params"]["code"] == "shader_type spatial;\n"));
}

/// A project with an imported texture, res://sky.png, and its .import sidecar.
fn project_with_texture() -> tempfile::TempDir {
    let project = project_dir();
    std::fs::write(project.path().join("sky.png"), b"png").expect("sky.png");
    std::fs::write(
        project.path().join("sky.png.import"),
        "[remap]\n\nimporter=\"texture\"\ntype=\"CompressedTexture2D\"\n\n[params]\n\ncompress/mode=0\n",
    )
    .expect("sky.png.import");
    project
}

#[tokio::test]
async fn import_params_of_a_file_never_imported_are_refused_with_the_resave_tool() {
    let project = project_dir();
    std::fs::write(project.path().join("new.png"), b"png").expect("new.png");
    for (tool, args) in [
        ("godot_get_import_params", json!({"path": "res://new.png"})),
        (
            "godot_set_import_params",
            json!({"path": "res://new.png", "params": {"compress/mode": 2}}),
        ),
    ] {
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = call(tool, args).await;
        assert!(result.is_error, "{tool}");
        let message = text(&result);
        assert!(message.contains("no .import file yet"), "{message}");
        assert!(message.contains("godot_resave_resources"), "{message}");
    }
    assert!(!project.path().join("new.png.import").exists());
}

#[tokio::test]
async fn import_params_need_a_change_and_a_copy_source_with_a_sidecar() {
    let project = project_with_texture();
    std::fs::write(project.path().join("other.png"), b"png").expect("other.png");
    for (args, expected) in [
        (json!({"path": "res://sky.png"}), "Nothing to change"),
        (
            json!({"path": "res://sky.png", "copy_from": "res://other.png"}),
            "godot_resave_resources",
        ),
        (
            json!({"path": "res://sky.png", "copy_from": "sky.png"}),
            "itself",
        ),
        (
            json!({"path": "res://sky.png.import", "params": {"compress/mode": 2}}),
            "Pass res://sky.png",
        ),
        (
            json!({"path": "../sky.png", "params": {"compress/mode": 2}}),
            "Parent directory",
        ),
        (
            json!({"path": "res://sky.png", "params": {"compress mode": 2}}),
            "not one an importer uses",
        ),
    ] {
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = call("godot_set_import_params", args.clone()).await;
        assert!(result.is_error, "{args}");
        assert!(
            text(&result).contains(expected),
            "{args}: {}",
            text(&result)
        );
    }
}

#[tokio::test]
async fn import_params_go_through_the_editor_that_has_the_project_and_name_dropped_options() {
    use common::{MockBridge, Reply};
    let project = project_with_texture();
    std::fs::write(project.path().join("far.png"), b"png").expect("far.png");
    std::fs::write(
        project.path().join("far.png.import"),
        "[remap]\n\nimporter=\"texture\"\n",
    )
    .expect("far.png.import");
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some("import_params") => Reply::Ok(json!({
            "importer": "texture",
            "changed": ["compress/mode", "compres/high_quality"],
            "new_options": ["compres/high_quality"],
            "copied": 1,
            "reimported": true,
            "after": {"importer": "texture", "params": {"compress/mode": 2}}
        })),
        _ => Reply::Ok(json!({})),
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = Arc::clone(&manager)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "far.png", "copy_from": "res://sky.png",
                   "params": {"compress/mode": 2, "compres/high_quality": true}}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["source"], "editor");
    assert_eq!(report["path"], "res://far.png");
    assert_eq!(report["copy_from"], "res://sky.png");
    assert_eq!(report["new_options"], json!(["compres/high_quality"]));
    assert_eq!(report["ignored_options"], json!(["compres/high_quality"]));
    assert!(
        report["warning"]
            .as_str()
            .unwrap_or("")
            .contains("compres/high_quality"),
        "{report}"
    );
    let received = bridge.received.lock().expect("received").clone();
    let sent = received
        .iter()
        .find(|command| command["type"] == "import_params")
        .expect("import_params sent");
    assert_eq!(sent["params"]["path"], "res://far.png");
    assert_eq!(sent["params"]["copy_from"], "res://sky.png");
    assert_eq!(sent["params"]["action"], "set");
    assert_eq!(sent["params"]["params"]["compress/mode"], 2);
}

/// A stand-in engine for import parameter calls: a `--script` run answers `set` or `get` by the
/// request in its throw-away project, `--import` succeeds. Every call is logged.
#[cfg(unix)]
fn import_params_godot(dir: &Path, set_answer: &str, get_answer: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("calls.txt");
    let path = dir.join("import_params_godot.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nwhile [ $# -gt 0 ]; do [ \"$1\" = --path ] && dir=\"$2\"; shift; done\ncase \"$(cat \"$dir/request.json\" 2>/dev/null)\" in\n  *'\"action\":\"get\"'*) echo 'GODOT_MCP_IMPORT={get_answer}' ;;\n  *'\"action\":\"set\"'*) echo 'GODOT_MCP_IMPORT={set_answer}' ;;\n  *) echo imported ;;\nesac\n",
            calls.display()
        ),
    )
    .expect("write import params godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod import params godot");
    (path, calls)
}

#[cfg(unix)]
#[tokio::test]
async fn without_the_editor_import_params_are_stored_then_imported_headless_and_read_back() {
    let project = project_with_texture();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = import_params_godot(
        engine.path(),
        r#"{"importer":"texture","changed":["compress/mode","bogus/option"],"new_options":["bogus/option"],"copied":0}"#,
        r#"{"importer":"texture","type":"CompressedTexture2D","params":{"compress/mode":2},"types":{"compress/mode":"int"}}"#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "params": {"compress/mode": 2, "bogus/option": 1},
                   "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["source"], "headless");
    assert_eq!(report["reimported"], true);
    assert_eq!(report["after"]["params"]["compress/mode"], 2);
    assert_eq!(report["ignored_options"], json!(["bogus/option"]));
    let calls = std::fs::read_to_string(&calls).expect("calls");
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 3, "set, import, read back: {calls}");
    assert!(lines[0].contains("--script"), "{calls}");
    assert!(lines[1].ends_with("--import"), "{calls}");
    assert!(lines[2].contains("--script"), "{calls}");
}

#[cfg(unix)]
#[tokio::test]
async fn import_params_that_change_nothing_are_not_imported_again() {
    let project = project_with_texture();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = import_params_godot(
        engine.path(),
        r#"{"importer":"texture","changed":[],"new_options":[],"copied":0}"#,
        r#"{"importer":"texture","params":{"compress/mode":0},"types":{}}"#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "params": {"compress/mode": 0},
                   "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["reimported"], false);
    assert!(
        report["note"]
            .as_str()
            .unwrap_or("")
            .contains("Nothing changed")
    );
    let calls = std::fs::read_to_string(&calls).expect("calls");
    assert!(!calls.contains("--import"), "{calls}");
}

#[tokio::test]
async fn an_importer_is_checked_against_the_ones_godot_offers_for_the_file() {
    let project = project_with_texture();
    for (importer, expected) in [
        ("wav", "3d_texture"),
        ("svg", "Godot offers"),
        ("3d texture", "letters, digits and _"),
    ] {
        let result = call(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "importer": importer,
                   "project_path": project.path()}),
        )
        .await;
        assert!(result.is_error, "{importer}");
        assert!(
            text(&result).contains(expected),
            "{importer}: {}",
            text(&result)
        );
    }
    let sidecar = std::fs::read_to_string(project.path().join("sky.png.import")).expect("sidecar");
    assert!(sidecar.contains("importer=\"texture\""), "{sidecar}");
}

#[cfg(unix)]
#[tokio::test]
async fn without_the_editor_a_new_importer_is_stored_imported_headless_and_reported() {
    let project = project_with_texture();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = import_params_godot(
        engine.path(),
        r#"{"importer":"3d_texture","previous_importer":"texture","importer_changed":true,"changed":["slices/horizontal"],"new_options":["slices/horizontal"],"copied":0}"#,
        r#"{"importer":"3d_texture","type":"CompressedTexture3D","params":{"slices/horizontal":33,"slices/vertical":1},"types":{}}"#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "importer": "3d_texture",
                   "params": {"slices/horizontal": 33}, "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["importer"], "3d_texture");
    assert_eq!(report["previous_importer"], "texture");
    assert_eq!(report["importer_changed"], true);
    assert_eq!(report["type"], "CompressedTexture3D");
    assert_eq!(report["reimported"], true);
    let calls = std::fs::read_to_string(&calls).expect("calls");
    assert!(calls.contains("--import"), "{calls}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_new_importer_alone_is_a_change_and_one_godot_does_not_take_is_an_error() {
    let project = project_with_texture();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = import_params_godot(
        engine.path(),
        r#"{"importer":"my_plugin_importer","previous_importer":"texture","importer_changed":true,"changed":[],"new_options":[],"copied":0}"#,
        r#"{"importer":"texture","type":"CompressedTexture2D","params":{},"types":{}}"#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "importer": "my_plugin_importer",
                   "project_path": project.path()}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(message.contains("my_plugin_importer"), "{message}");
    assert!(message.contains("imported it with texture"), "{message}");
}

#[tokio::test]
async fn an_importer_change_goes_to_the_editor_that_has_the_project() {
    use common::{MockBridge, Reply};
    let project = project_with_texture();
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some("import_params") => Reply::Ok(json!({
            "importer": "3d_texture",
            "previous_importer": "texture",
            "importer_changed": true,
            "changed": ["slices/horizontal"],
            "new_options": ["slices/horizontal"],
            "copied": 0,
            "reimported": true,
            "after": {"importer": "3d_texture", "type": "CompressedTexture3D",
                      "params": {"slices/horizontal": 33}}
        })),
        _ => Reply::Ok(json!({})),
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = Arc::clone(&manager)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "sky.png", "importer": "3d_texture",
                   "params": {"slices/horizontal": 33}}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["source"], "editor");
    assert_eq!(report["type"], "CompressedTexture3D");
    assert_eq!(report["previous_importer"], "texture");
    let received = bridge.received.lock().expect("received").clone();
    let sent = received
        .iter()
        .find(|command| command["type"] == "import_params")
        .expect("import_params sent");
    assert_eq!(sent["params"]["importer"], "3d_texture");
}

/// Import settings of a file's own, unlike the defaults of its importer.
const OWN_SIDECAR: &str = "[remap]\n\nimporter=\"texture\"\ntype=\"CompressedTexture2D\"\n\n[params]\n\ncompress/mode=2\ncompress/high_quality=true\n";

/// What Godot writes when it has no importer by the stored name: the default importer of the
/// file type with its default options.
const DEFAULT_SIDECAR: &str = "[remap]\n\nimporter=\"texture\"\ntype=\"CompressedTexture2D\"\n\n[params]\n\ncompress/mode=0\n";

/// A fake editor of `project` that has no importer called `nope`: importing a file that names it
/// writes `DEFAULT_SIDECAR`, and any other import leaves the sidecar alone.
async fn editor_without_the_nope_importer(project: &Path) -> common::MockBridge {
    use common::{MockBridge, Reply};
    let root = project.to_path_buf();
    let dir = project.to_string_lossy().replace('\\', "/");
    MockBridge::start(move |command| {
        let params = &command["params"];
        let sidecar = |res: &Value| {
            let relative = res.as_str().unwrap_or_default().replace("res://", "");
            root.join(format!("{relative}.import"))
        };
        let importer = |res: &Value| {
            let text = std::fs::read_to_string(sidecar(res)).expect("sidecar");
            let nope = text.contains("importer=\"nope\"");
            if nope { "nope" } else { "texture" }
        };
        let import = |res: &Value| {
            if importer(res) == "nope" {
                std::fs::write(sidecar(res), DEFAULT_SIDECAR).expect("default settings");
            }
        };
        match command["type"].as_str() {
            Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
            Some("import_params") if params["action"] == "get" => {
                Reply::Ok(json!({"importer": importer(&params["path"]), "params": {}, "types": {}}))
            }
            Some("import_params") => {
                let path = &params["path"];
                let previous = importer(path);
                let wanted = params["importer"].as_str().unwrap_or(previous);
                std::fs::write(sidecar(path), format!("[remap]\n\nimporter=\"{wanted}\"\n"))
                    .expect("changed settings");
                if params["reimport"] != false {
                    import(path);
                }
                Reply::Ok(json!({
                    "importer": wanted,
                    "previous_importer": previous,
                    "importer_changed": wanted != previous,
                    "changed": ["compress/mode"],
                    "new_options": [],
                    "copied": 0,
                    "reimported": params["reimport"] != false,
                    "after": {"importer": importer(path), "params": {}}
                }))
            }
            Some("resave_resources") => {
                for path in params["paths"].as_array().expect("paths") {
                    import(path);
                }
                Reply::Ok(json!({"reimported": params["paths"]}))
            }
            _ => Reply::Ok(json!({})),
        }
    })
    .await
}

fn manager_of(bridge: &common::MockBridge) -> Arc<ToolManager> {
    Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ))
}

#[tokio::test]
async fn an_importer_the_editor_does_not_have_leaves_the_file_as_it_was() {
    let project = project_with_texture();
    let sidecar = project.path().join("sky.png.import");
    std::fs::write(&sidecar, OWN_SIDECAR).expect("own settings");
    let bridge = editor_without_the_nope_importer(project.path()).await;
    let result = manager_of(&bridge)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "importer": "nope"}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(message.contains("no nope importer"), "{message}");
    assert!(message.contains("were put back"), "{message}");
    assert_eq!(
        std::fs::read_to_string(&sidecar).expect("sidecar"),
        OWN_SIDECAR
    );
    let imports: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "resave_resources")
        .collect();
    assert_eq!(imports.len(), 1, "imported again with the former settings");
    assert_eq!(imports[0]["params"]["paths"], json!(["res://sky.png"]));
}

#[tokio::test]
async fn an_importer_the_editor_does_not_have_leaves_a_batch_as_it_was() {
    let project = project_with_textures();
    let art = project.path().join("art");
    std::fs::write(art.join("b.png.import"), OWN_SIDECAR).expect("own settings");
    let former = std::fs::read_to_string(art.join("a.png.import")).expect("a");
    let bridge = editor_without_the_nope_importer(project.path()).await;
    let result = manager_of(&bridge)
        .call_tool(
            "godot_set_import_params",
            json!({"paths": ["res://art/a.png", "res://art/b.png"], "importer": "nope"}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(message.contains("no nope importer"), "{message}");
    assert!(message.contains("were put back"), "{message}");
    for (file, settings) in [
        ("a.png.import", former.as_str()),
        ("b.png.import", OWN_SIDECAR),
    ] {
        assert_eq!(
            std::fs::read_to_string(art.join(file)).expect("sidecar"),
            settings,
            "{file}"
        );
    }
    let imports: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "resave_resources")
        .collect();
    assert_eq!(imports.len(), 2, "one import for all, then one back");
    assert_eq!(
        imports[1]["params"]["paths"],
        json!(["res://art/a.png", "res://art/b.png"])
    );
}

/// The file's own importer is missing, such as that of a disabled plugin: every import replaces
/// its settings, so they are put back and not imported again.
#[tokio::test]
async fn settings_of_a_missing_importer_survive_a_change_of_their_options() {
    let project = project_with_texture();
    let sidecar = project.path().join("sky.png.import");
    let own = "[remap]\n\nimporter=\"nope\"\n\n[params]\n\nscale=3\n";
    for args in [
        json!({"path": "res://sky.png", "params": {"scale": 4}}),
        json!({"path": "res://sky.png", "params": {"scale": 4}, "importer": "nope"}),
        json!({"paths": ["res://sky.png"], "params": {"scale": 4}}),
    ] {
        std::fs::write(&sidecar, own).expect("own settings");
        let bridge = editor_without_the_nope_importer(project.path()).await;
        let result = manager_of(&bridge)
            .call_tool("godot_set_import_params", args.clone())
            .await;
        assert!(result.is_error, "{args}: {}", text(&result));
        let message = text(&result);
        assert!(message.contains("no nope importer"), "{args}: {message}");
        assert!(message.contains("plugin"), "{args}: {message}");
        assert_eq!(
            std::fs::read_to_string(&sidecar).expect("sidecar"),
            own,
            "{args}"
        );
    }
}

#[tokio::test]
async fn settings_that_could_not_be_imported_again_are_reported() {
    use common::{MockBridge, Reply};
    let project = project_with_texture();
    let sidecar = project.path().join("sky.png.import");
    std::fs::write(&sidecar, OWN_SIDECAR).expect("own settings");
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let file = sidecar.clone();
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some("import_params") => {
            std::fs::write(&file, DEFAULT_SIDECAR).expect("default settings");
            Reply::Ok(json!({
                "importer": "nope", "previous_importer": "texture", "importer_changed": true,
                "changed": [], "new_options": [], "copied": 0, "reimported": true,
                "after": {"importer": "texture", "params": {"compress/mode": 0}}
            }))
        }
        Some("resave_resources") => Reply::Err("A resource import is already in progress".into()),
        _ => Reply::Ok(json!({})),
    })
    .await;
    let result = manager_of(&bridge)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://sky.png", "importer": "nope"}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(message.contains("already in progress"), "{message}");
    assert!(message.contains("godot_resave_resources"), "{message}");
    assert_eq!(
        std::fs::read_to_string(&sidecar).expect("sidecar"),
        OWN_SIDECAR,
        "the settings are back even though the import has to be repeated"
    );
}

/// A stand-in engine without an importer called `nope`: a change stores it in every sidecar, and
/// `--import` replaces a sidecar that names it with the default settings.
#[cfg(unix)]
fn engine_without_the_nope_importer(
    dir: &Path,
    sidecars: &[PathBuf],
    set_answer: &str,
    get_answer: &str,
) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("calls.txt");
    let path = dir.join("engine_without_nope.sh");
    std::fs::write(dir.join("default.import"), DEFAULT_SIDECAR).expect("default settings");
    let files: Vec<String> = sidecars
        .iter()
        .map(|file| format!("'{}'", file.display()))
        .collect();
    let files = files.join(" ");
    let default = dir.join("default.import");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nwhile [ $# -gt 0 ]; do [ \"$1\" = --path ] && dir=\"$2\"; [ \"$1\" = --import ] && import=1; shift; done\nif [ \"$import\" = 1 ]; then\n  for file in {files}; do grep -q nope \"$file\" && cat '{}' > \"$file\"; done\n  exit 0\nfi\ncase \"$(cat \"$dir/request.json\" 2>/dev/null)\" in\n  *'\"action\":\"get'*) echo 'GODOT_MCP_IMPORT={get_answer}' ;;\n  *'\"action\":\"set'*) for file in {files}; do echo 'importer=\"nope\"' > \"$file\"; done; echo 'GODOT_MCP_IMPORT={set_answer}' ;;\nesac\n",
            calls.display(),
            default.display()
        ),
    )
    .expect("write engine");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod engine");
    (path, calls)
}

#[cfg(unix)]
#[tokio::test]
async fn an_importer_a_headless_godot_does_not_have_leaves_the_files_as_they_were() {
    let set = r#"{"importer":"nope","previous_importer":"texture","importer_changed":true,"changed":[],"new_options":[],"copied":0}"#;
    let get = r#"{"importer":"texture","params":{"compress/mode":0},"types":{}}"#;
    for (args, set_answer, get_answer) in [
        (
            json!({"path": "res://sky.png", "importer": "nope"}),
            set.to_string(),
            get.to_string(),
        ),
        (
            json!({"paths": ["res://sky.png"], "importer": "nope"}),
            format!(r#"{{"results":[{set}]}}"#),
            format!(r#"{{"results":[{get}]}}"#),
        ),
    ] {
        let project = project_with_texture();
        let sidecar = project.path().join("sky.png.import");
        std::fs::write(&sidecar, OWN_SIDECAR).expect("own settings");
        let engine = tempfile::tempdir().expect("engine dir");
        let (godot, calls) = engine_without_the_nope_importer(
            engine.path(),
            std::slice::from_ref(&sidecar),
            &set_answer,
            &get_answer,
        );
        let cwd = tempfile::tempdir().expect("working dir");
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = manager_in(cwd.path(), godot)
            .call_tool("godot_set_import_params", args.clone())
            .await;
        assert!(result.is_error, "{args}: {}", text(&result));
        let message = text(&result);
        assert!(message.contains("no nope importer"), "{args}: {message}");
        assert!(message.contains("were put back"), "{args}: {message}");
        assert_eq!(
            std::fs::read_to_string(&sidecar).expect("sidecar"),
            OWN_SIDECAR,
            "{args}"
        );
        let calls = std::fs::read_to_string(&calls).expect("calls");
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.ends_with("--import"))
                .count(),
            2,
            "imported again with the former settings: {calls}"
        );
    }
}

/// A project with three imported textures under res://art and an imported sound.
fn project_with_textures() -> tempfile::TempDir {
    let project = project_dir();
    let art = project.path().join("art");
    std::fs::create_dir_all(&art).expect("art");
    for name in ["a", "b", "c"] {
        std::fs::write(art.join(format!("{name}.png")), b"png").expect("png");
        std::fs::write(
            art.join(format!("{name}.png.import")),
            "[remap]\n\nimporter=\"texture\"\n\n[params]\n\ncompress/mode=0\n",
        )
        .expect("sidecar");
    }
    std::fs::write(art.join("hit.wav"), b"wav").expect("wav");
    std::fs::write(art.join("hit.wav.import"), "[remap]\n\nimporter=\"wav\"\n").expect("wav");
    project
}

/// A stand-in engine for batch import parameter calls: `set_many` and `get_many` requests get
/// the given answers, `--import` succeeds. Every call is logged.
#[cfg(unix)]
fn batch_import_godot(dir: &Path, set_answer: &str, get_answer: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("calls.txt");
    let path = dir.join("batch_import_godot.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nwhile [ $# -gt 0 ]; do [ \"$1\" = --path ] && dir=\"$2\"; shift; done\ncase \"$(cat \"$dir/request.json\" 2>/dev/null)\" in\n  *'\"action\":\"get_many\"'*) echo 'GODOT_MCP_IMPORT={get_answer}' ;;\n  *'\"action\":\"set_many\"'*) echo 'GODOT_MCP_IMPORT={set_answer}' ;;\n  *) echo imported ;;\nesac\n",
            calls.display()
        ),
    )
    .expect("write batch import godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod batch import godot");
    (path, calls)
}

#[cfg(unix)]
#[tokio::test]
async fn a_pattern_changes_every_matched_texture_in_one_run_and_one_import() {
    let project = project_with_textures();
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, calls) = batch_import_godot(
        engine.path(),
        r#"{"results":[{"importer":"texture","changed":["compress/mode","bogus/option"],"new_options":["bogus/option"]},{"importer":"texture","changed":[],"new_options":[]},{"error":"TYPE","option":"compress/mode","expected":"int","current":0}]}"#,
        r#"{"results":[{"importer":"texture","type":"CompressedTexture2D","params":{"compress/mode":1},"types":{}}]}"#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_set_import_params",
            json!({"path": "res://art/**/*.png", "params": {"compress/mode": 1, "bogus/option": 1},
                   "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["source"], "headless");
    assert_eq!(report["matched"], 3);
    assert_eq!(report["changed"], 1);
    assert_eq!(report["unchanged"], 1);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["changed_paths"], json!(["res://art/a.png"]));
    assert_eq!(report["failures"][0]["path"], "res://art/c.png");
    assert!(
        report["failures"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("holds a int"),
        "{report}"
    );
    assert_eq!(report["reimported"], true);
    assert_eq!(report["importer"], "texture");
    assert_eq!(report["ignored_options"], json!(["bogus/option"]));
    for key in ["params", "types", "after"] {
        assert!(report.get(key).is_none(), "{key} in {report}");
    }
    let calls = std::fs::read_to_string(&calls).expect("calls");
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 3, "set_many, import, get_many: {calls}");
    assert!(lines[1].ends_with("--import"), "{calls}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_batch_that_changes_nothing_is_not_imported() {
    let project = project_with_textures();
    let engine = tempfile::tempdir().expect("engine dir");
    let unchanged = r#"{"importer":"texture","changed":[],"new_options":[]}"#;
    let (godot, calls) = batch_import_godot(
        engine.path(),
        &format!(r#"{{"results":[{unchanged},{unchanged}]}}"#),
        r#"{"results":[]}"#,
    );
    let cwd = tempfile::tempdir().expect("working dir");
    let result = manager_in(cwd.path(), godot)
        .call_tool(
            "godot_set_import_params",
            json!({"paths": ["res://art/a.png", "art/b.png", "res://art/a.png"],
                   "params": {"compress/mode": 0}, "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["matched"], 2);
    assert_eq!(report["unchanged"], 2);
    assert_eq!(report["reimported"], false);
    assert!(
        report["note"]
            .as_str()
            .unwrap_or("")
            .contains("Nothing changed"),
        "{report}"
    );
    let calls = std::fs::read_to_string(&calls).expect("calls");
    assert!(!calls.contains("--import"), "{calls}");
}

#[tokio::test]
async fn a_batch_is_refused_whole_before_anything_is_written() {
    let project = project_with_textures();
    std::fs::write(project.path().join("art/new.png"), b"png").expect("new.png");
    std::fs::write(project.path().join("sound.ogg"), b"ogg").expect("ogg");
    std::fs::write(
        project.path().join("sound.ogg.import"),
        "[remap]\n\nimporter=\"oggvorbisstr\"\n",
    )
    .expect("ogg sidecar");
    for (args, expected) in [
        (
            json!({"path": "res://art/*.png", "params": {"compress/mode": 1}}),
            "res://art/new.png",
        ),
        (
            json!({"path": "res://art/*.png", "params": {"compress/mode": 1}}),
            "godot_resave_resources",
        ),
        (
            json!({"path": "res://none/**/*.png", "params": {"compress/mode": 1}}),
            "No imported file of the project matches",
        ),
        (
            json!({"paths": ["res://art/a.png", "res://art/hit.wav"], "params": {"compress/mode": 1}}),
            "different importers: texture (1), wav (1)",
        ),
        (
            json!({"paths": ["res://art/a.png"], "copy_from": "res://sound.ogg"}),
            "oggvorbisstr importer",
        ),
        (
            json!({"paths": ["res://art/a.png", "res://art/hit.wav"], "importer": "3d_texture"}),
            "does not fit 1 matched file",
        ),
        (
            json!({"paths": "res://art/*.png", "params": {"compress/mode": 1}}),
            "must be an array",
        ),
        (
            json!({"path": "res://../*.png", "params": {"compress/mode": 1}}),
            "Parent directory",
        ),
        (json!({"paths": ["res://art"]}), "Nothing to change"),
    ] {
        let mut args = args;
        args["project_path"] = json!(project.path());
        let result = call("godot_set_import_params", args.clone()).await;
        assert!(result.is_error, "{args}");
        assert!(
            text(&result).contains(expected),
            "{args}: {}",
            text(&result)
        );
    }
    let sidecar = std::fs::read_to_string(project.path().join("art/a.png.import")).expect("a");
    assert!(sidecar.contains("compress/mode=0"), "{sidecar}");
}

#[tokio::test]
async fn a_batch_through_the_editor_changes_each_file_then_reimports_them_together() {
    use common::{MockBridge, Reply};
    let project = project_with_textures();
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some("import_params") if command["params"]["action"] == "get" => Reply::Ok(json!({
            "importer": "texture", "type": "CompressedTexture2D",
            "params": {"compress/mode": 1}, "types": {}
        })),
        Some("import_params") if command["params"]["path"] == "res://art/b.png" => {
            Reply::Ok(json!({"importer": "texture", "changed": [], "new_options": []}))
        }
        Some("import_params") => Reply::Ok(json!({
            "importer": "texture", "changed": ["compress/mode"], "new_options": []
        })),
        Some("resave_resources") => Reply::Ok(json!({
            "reimported": ["res://art/a.png", "res://art/c.png"]
        })),
        _ => Reply::Ok(json!({})),
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let result = Arc::clone(&manager)
        .call_tool(
            "godot_set_import_params",
            json!({"paths": ["res://art/*.png"], "params": {"compress/mode": 1},
                   "project_path": project.path()}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["source"], "editor");
    assert_eq!(report["matched"], 3, "{report}");
    assert_eq!(report["changed"], 2);
    assert_eq!(report["unchanged"], 1);
    assert_eq!(report["reimported"], true);
    assert_eq!(
        report["changed_paths"],
        json!(["res://art/a.png", "res://art/c.png"])
    );
    let received = bridge.received.lock().expect("received").clone();
    let sets: Vec<&Value> = received
        .iter()
        .filter(|command| {
            command["type"] == "import_params" && command["params"]["action"] == "set"
        })
        .collect();
    assert_eq!(sets.len(), 3);
    assert!(
        sets.iter()
            .all(|command| command["params"]["reimport"] == false)
    );
    let reimports: Vec<&Value> = received
        .iter()
        .filter(|command| command["type"] == "resave_resources")
        .collect();
    assert_eq!(reimports.len(), 1);
    assert_eq!(
        reimports[0]["params"]["paths"],
        json!(["res://art/a.png", "res://art/c.png"])
    );
}

/// A project holding the addon of an older server, and a fake editor of it that runs that addon:
/// it knows `get_project_info` and answers every command in `unknown` as the old addon does.
async fn editor_with_old_addon(
    unknown: &'static [&'static str],
) -> (tempfile::TempDir, common::MockBridge) {
    use common::{MockBridge, Reply};
    let project = project_dir();
    let addon = project.path().join("addons/godot_mcp");
    std::fs::create_dir_all(&addon).expect("addon dir");
    std::fs::write(
        addon.join("plugin.cfg"),
        "[plugin]\n\nname=\"Godot MCP Bridge\"\nversion=\"0.11.1-dev+godot.4.8\"\nscript=\"plugin.gd\"\n",
    )
    .expect("old manifest");
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({"project_dir": dir})),
        Some(other) if unknown.contains(&other) => {
            Reply::Err(format!("Unknown command type: {other}"))
        }
        _ => Reply::Ok(json!({})),
    })
    .await;
    (project, bridge)
}

fn editor_manager(bridge: &common::MockBridge) -> Arc<ToolManager> {
    Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ))
}

#[tokio::test]
async fn a_command_the_editors_addon_lacks_names_both_versions_and_the_update() {
    let (project, bridge) = editor_with_old_addon(&["get_scene_tree"]).await;
    let result = editor_manager(&bridge)
        .call_tool("godot_get_scene_tree", json!({}))
        .await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(message.contains("0.11.1-dev+godot.4.8"), "{message}");
    assert!(
        message.contains(env!("CARGO_PKG_VERSION")),
        "the server's version: {message}"
    );
    assert!(message.contains("get_scene_tree"), "{message}");
    assert!(message.contains("godot_update_addon"), "{message}");
    // The hint names the project as the editor reports it, with forward slashes on every OS.
    assert!(
        message.contains(&project.path().to_string_lossy().replace('\\', "/")),
        "the project to update: {message}"
    );
    assert!(!message.contains("retry in a moment"), "{message}");
}

#[tokio::test]
async fn a_parameter_the_editors_addon_lacks_is_explained_before_the_call_is_sent() {
    use common::{MockBridge, Reply};
    let project = project_dir();
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_version") => Reply::Ok(json!({
            "version_string": "4.5.stable", "protocol": 2,
            "commands": {"open_scene": ["scene_path"], "get_project_info": []}
        })),
        Some("get_project_info") => {
            Reply::Ok(json!({"project_dir": dir, "addon_version": "0.15.0"}))
        }
        _ => Reply::Ok(json!({"opened": true})),
    })
    .await;
    let result = editor_manager(&bridge)
        .call_tool(
            "godot_open_scene",
            json!({"scene_path": "res://main.tscn", "reload": true}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(message.contains("older than this server"), "{message}");
    assert!(
        message.contains("'open_scene' command has no parameter 'reload'"),
        "{message}"
    );
    assert!(message.contains("0.15.0"), "{message}");
    assert!(message.contains("godot_update_addon"), "{message}");
    assert!(
        bridge
            .received()
            .iter()
            .all(|command| command["type"] != "open_scene"),
        "the call was sent to an addon that would ignore reload"
    );
}

#[tokio::test]
async fn an_addon_too_old_to_list_its_commands_is_served_and_updated_as_before() {
    let (project, bridge) = editor_with_old_addon(&[]).await;
    let tools = editor_manager(&bridge);
    let opened = Arc::clone(&tools)
        .call_tool(
            "godot_open_scene",
            json!({"scene_path": "res://main.tscn", "reload": true}),
        )
        .await;
    assert!(!opened.is_error, "{}", text(&opened));
    let received = bridge.received();
    let sent = received
        .iter()
        .find(|command| command["type"] == "open_scene")
        .expect("open_scene was sent");
    assert_eq!(sent["params"]["reload"], true);

    // The recovery path keeps working against it: the update names the old addon and asks for
    // the editor to be restarted.
    let update = tools
        .call_tool(
            "godot_update_addon",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(update.is_error, "{}", text(&update));
    assert!(
        text(&update).contains("restart_editor: true"),
        "{}",
        text(&update)
    );
    assert!(text(&update).contains("0.11.1-dev"), "{}", text(&update));
}

#[tokio::test]
async fn shaders_are_read_and_edited_in_their_file_when_the_editors_addon_is_older() {
    let (project, bridge) = editor_with_old_addon(&["read_shader", "edit_shader"]).await;
    let shader = "shader_type spatial;\n\nuniform float sway = 1.0;\n";
    std::fs::write(project.path().join("wind.gdshader"), shader).expect("shader");
    let tools = editor_manager(&bridge);

    let read = Arc::clone(&tools)
        .call_tool(
            "godot_read_shader",
            json!({"shader_path": "res://wind.gdshader", "project_path": project.path()}),
        )
        .await;
    assert!(!read.is_error, "{}", text(&read));
    let answer: Value = serde_json::from_str(&text(&read)).expect("JSON answer");
    assert!(
        answer.to_string().contains("uniform float sway"),
        "{answer}"
    );
    assert_eq!(answer["addon_version"], "0.11.1-dev+godot.4.8");
    assert!(
        answer["note"]
            .as_str()
            .unwrap_or_default()
            .contains("godot_update_addon"),
        "{answer}"
    );

    let edit = tools
        .call_tool(
            "godot_edit_shader",
            json!({"shader_path": "res://wind.gdshader", "project_path": project.path(),
                   "old_text": "uniform float sway = 1.0;",
                   "new_text": "uniform float sway = 1.0;\nuniform float gust = 0.5;"}),
        )
        .await;
    assert!(!edit.is_error, "{}", text(&edit));
    assert!(
        text(&edit).contains("older than this server"),
        "{}",
        text(&edit)
    );
    assert!(
        std::fs::read_to_string(project.path().join("wind.gdshader"))
            .expect("shader")
            .contains("uniform float gust = 0.5;")
    );
}

#[tokio::test]
async fn the_addon_is_installed_from_this_build_and_enabled() {
    let project = project_dir();
    let addon = project.path().join("addons/godot_mcp");
    std::fs::create_dir_all(&addon).expect("addon dir");
    std::fs::write(addon.join("plugin.cfg"), "version=\"0.11.1\"\n").expect("old manifest");
    std::fs::write(addon.join("retired.gd"), "extends RefCounted\n").expect("old script");
    std::fs::write(project.path().join("keep.txt"), "mine").expect("project file");

    let result = call(
        "godot_update_addon",
        json!({"project_path": project.path()}),
    )
    .await;
    assert!(!result.is_error, "{}", text(&result));
    let report: Value = serde_json::from_str(&text(&result)).expect("JSON report");
    assert_eq!(report["previous_version"], "0.11.1");
    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["installed"], true);
    assert_eq!(report["removed"], json!(["retired.gd"]));
    assert_eq!(report["enabled_now"], true);
    let manifest = std::fs::read_to_string(addon.join("plugin.cfg")).expect("manifest");
    assert!(manifest.contains(env!("CARGO_PKG_VERSION")), "{manifest}");
    assert!(addon.join("bridge_server.gd").is_file());
    assert!(!addon.join("retired.gd").exists());
    assert_eq!(
        std::fs::read_to_string(project.path().join("keep.txt")).expect("kept"),
        "mine"
    );
    let settings = std::fs::read_to_string(project.path().join("project.godot")).expect("project");
    assert!(
        settings.contains("enabled=PackedStringArray(\"res://addons/godot_mcp/plugin.cfg\")"),
        "{settings}"
    );

    let again = call(
        "godot_update_addon",
        json!({"project_path": project.path()}),
    )
    .await;
    let again: Value = serde_json::from_str(&text(&again)).expect("JSON report");
    assert_eq!(again["installed"], false, "{again}");
    assert_eq!(again["enabled_now"], false, "{again}");
}

#[tokio::test]
async fn the_addon_is_not_replaced_under_a_connected_editor_without_restart_editor() {
    let (project, bridge) = editor_with_old_addon(&[]).await;
    let result = editor_manager(&bridge)
        .call_tool(
            "godot_update_addon",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("restart_editor: true"),
        "{}",
        text(&result)
    );
    let manifest = std::fs::read_to_string(project.path().join("addons/godot_mcp/plugin.cfg"))
        .expect("manifest");
    assert!(manifest.contains("0.11.1"), "untouched: {manifest}");
}

#[tokio::test]
async fn the_servers_own_source_tree_is_not_overwritten_by_the_update() {
    let result = call(
        "godot_update_addon",
        json!({"project_path": env!("CARGO_MANIFEST_DIR")}),
    )
    .await;
    assert!(result.is_error);
    assert!(text(&result).contains("source tree"), "{}", text(&result));
}

#[tokio::test]
async fn an_update_passes_discard_to_the_editor_it_closes() {
    use common::{MockBridge, Reply};
    let project = project_dir();
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => {
            Reply::Ok(json!({"project_dir": dir, "addon_version": "0.11.1"}))
        }
        Some("close_editor") => Reply::Ok(json!({
            "closing": false, "unsaved_scenes": ["res://level.tscn"], "unsaved_scripts": []
        })),
        _ => Reply::Ok(json!({})),
    })
    .await;
    let tools = editor_manager(&bridge);
    for discard in [false, true] {
        let result = Arc::clone(&tools)
            .call_tool(
                "godot_update_addon",
                json!({"project_path": project.path(), "restart_editor": true, "discard": discard}),
            )
            .await;
        assert!(result.is_error, "{}", text(&result));
        let message = text(&result);
        assert!(message.contains("res://level.tscn"), "{message}");
        assert!(message.contains("discard: true"), "{message}");
        let received = bridge.received.lock().expect("received").clone();
        let close = received
            .iter()
            .rev()
            .find(|command| command["type"] == "close_editor")
            .expect("close_editor sent");
        assert_eq!(close["params"]["discard"], discard, "{close}");
    }
    assert!(
        !project.path().join("addons/godot_mcp").exists(),
        "nothing installed"
    );
}

/// A fake editor of `project` whose addon has this server's version and the given build
/// fingerprint, and that refuses set_node_properties as an older addon did.
async fn editor_with_addon_build(project: &Path, build: String) -> common::MockBridge {
    use common::{MockBridge, Reply};
    let dir = project.to_string_lossy().replace('\\', "/");
    MockBridge::start(move |command| match command["type"].as_str() {
        Some("get_project_info") => Reply::Ok(json!({
            "project_dir": dir,
            "addon_version": env!("CARGO_PKG_VERSION"),
            "addon_build": build,
        })),
        Some("set_node_properties") => {
            Reply::Err("Invalid property values: outpost: expected Object but got String".into())
        }
        _ => Reply::Ok(json!({})),
    })
    .await
}

#[tokio::test]
async fn an_error_from_an_addon_of_the_same_version_but_another_build_says_to_update_it() {
    let project = project_dir();
    let bridge = editor_with_addon_build(project.path(), "0123456789abcdef".into()).await;
    let tools = editor_manager(&bridge);
    let set = || {
        Arc::clone(&tools).call_tool(
            "godot_set_node_properties",
            json!({"node_path": "Slice", "properties": {"outpost": "../Outpost"}}),
        )
    };
    let result = set().await;
    assert!(result.is_error);
    let message = text(&result);
    assert!(
        message.contains("expected Object but got String"),
        "{message}"
    );
    assert!(message.contains("another build"), "{message}");
    assert!(message.contains("godot_update_addon"), "{message}");
    assert!(
        message.contains(&project.path().to_string_lossy().replace('\\', "/")),
        "the project to update: {message}"
    );

    // The editor's addon is read once per connection.
    let again = set().await;
    assert!(text(&again).contains("another build"), "{}", text(&again));
    let infos = bridge
        .received()
        .iter()
        .filter(|command| command["type"] == "get_project_info")
        .count();
    assert_eq!(infos, 1);
}

#[tokio::test]
async fn an_error_from_the_servers_own_addon_build_is_left_as_it_is() {
    let project = project_dir();
    let bridge =
        editor_with_addon_build(project.path(), godot_mcp::addon::server_build().into()).await;
    let result = editor_manager(&bridge)
        .call_tool(
            "godot_set_node_properties",
            json!({"node_path": "Slice", "properties": {"outpost": "../Outpost"}}),
        )
        .await;
    assert!(result.is_error);
    assert!(
        !text(&result).contains("another build"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn an_update_restarts_an_editor_that_loaded_another_build_of_the_same_version() {
    let project = project_dir();
    godot_mcp::addon::install(project.path()).expect("current addon on disk");
    let bridge = editor_with_addon_build(project.path(), "0123456789abcdef".into()).await;
    let result = editor_manager(&bridge)
        .call_tool(
            "godot_update_addon",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    let message = text(&result);
    assert!(message.contains("another build"), "{message}");
    assert!(message.contains("restart_editor: true"), "{message}");
}

/// godot_run_script keeps the leak reports Godot prints while it shuts down (leaked instance
/// dependencies, RID allocations, ObjectDB instances...) but shows a repeated one once with its
/// count, counts them by kind in exit_leaks, says in hint what causes them, and leaves every
/// other line where it was.
#[cfg(unix)]
#[tokio::test]
async fn run_script_collapses_repeated_exit_time_leaks_and_says_what_causes_them() {
    use std::os::unix::fs::PermissionsExt;
    let project = project_dir();
    std::fs::write(
        project.path().join("place.gd"),
        "extends SceneTree\n\nfunc _initialize() -> void:\n\tquit()\n",
    )
    .expect("write script");
    let godot = project.path().join("leaking_godot.sh");
    let mut script = String::from(
        "#!/bin/sh\necho 'placed 100 zones'\necho \"ERROR: 7 RID allocations of type 'N13RendererDummy9DummyMeshE' were leaked at exit.\"\n",
    );
    script.push_str("echo 'ERROR: Failed to load resource res://zones/missing.tscn.' >&2\n");
    script.push_str("echo '   at: _load (core/io/resource_loader.cpp:283)' >&2\n");
    for _ in 0..150 {
        script.push_str(
            "echo 'WARNING: Leaked instance dependency: Bug - did not call instance_notify_deleted when freeing.' >&2\n",
        );
        script.push_str(
            "echo '     at: ~DependencyTracker (servers/rendering/renderer_rd/storage_rd/utilities.h:79)' >&2\n",
        );
    }
    script.push_str("echo 'WARNING: 5 ObjectDB instances were leaked at exit (run with `--verbose` for details).' >&2\n");
    script.push_str("echo '   at: cleanup (core/object/object.cpp:2609)' >&2\n");
    script.push_str(
        "echo 'ERROR: 3 resources still in use at exit (run with --verbose for details).' >&2\n",
    );
    script.push_str("echo '   at: clear (core/io/resource.cpp:599)' >&2\n");
    script.push_str("echo 'ERROR: Pages in use exist at exit in PagedAllocator: N7Skeleton' >&2\n");
    script.push_str("echo '   at: ~PagedAllocator (./core/templates/paged_allocator.h:170)' >&2\n");
    std::fs::write(&godot, script).expect("write fake godot");
    std::fs::set_permissions(&godot, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake godot");

    let result = manager_in(project.path(), godot)
        .call_tool("godot_run_script", json!({"script": "res://place.gd"}))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let answer: Value = serde_json::from_str(&text(&result)).expect("json answer");
    assert_eq!(
        answer["exit_leaks"],
        json!({
            "leaked_instance_dependency": 150,
            "objectdb_instances": 1,
            "paged_allocator": 1,
            "resources_in_use": 1,
            "rid_allocations": 1,
        }),
        "{answer}"
    );
    assert_eq!(
        answer["stdout"],
        "placed 100 zones\nERROR: 7 RID allocations of type 'N13RendererDummy9DummyMeshE' were leaked at exit.",
        "{answer}"
    );
    assert_eq!(
        answer["stderr"],
        concat!(
            "ERROR: Failed to load resource res://zones/missing.tscn.\n",
            "   at: _load (core/io/resource_loader.cpp:283)\n",
            "WARNING: Leaked instance dependency: Bug - did not call instance_notify_deleted when freeing. ×150\n",
            "     at: ~DependencyTracker (servers/rendering/renderer_rd/storage_rd/utilities.h:79)\n",
            "WARNING: 5 ObjectDB instances were leaked at exit (run with `--verbose` for details).\n",
            "   at: cleanup (core/object/object.cpp:2609)\n",
            "ERROR: 3 resources still in use at exit (run with --verbose for details).\n",
            "   at: clear (core/io/resource.cpp:599)\n",
            "ERROR: Pages in use exist at exit in PagedAllocator: N7Skeleton\n",
            "   at: ~PagedAllocator (./core/templates/paged_allocator.h:170)",
        ),
        "{answer}"
    );
    let hint = answer["hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains("free()") && hint.contains("quit()") && hint.contains("--verbose"),
        "{answer}"
    );
}

/// A run with no exit-time reports answers exit_leaks and hint null.
#[cfg(unix)]
#[tokio::test]
async fn run_script_without_exit_time_leaks_answers_exit_leaks_null() {
    let project = project_dir();
    std::fs::write(
        project.path().join("place.gd"),
        "extends SceneTree\n\nfunc _initialize() -> void:\n\tquit()\n",
    )
    .expect("write script");
    let result = manager_in(project.path(), fake_godot(project.path()))
        .call_tool("godot_run_script", json!({"script": "res://place.gd"}))
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let answer: Value = serde_json::from_str(&text(&result)).expect("json answer");
    assert!(answer["exit_leaks"].is_null(), "{answer}");
    assert!(answer["hint"].is_null(), "{answer}");
    assert!(
        answer["stdout"]
            .as_str()
            .is_some_and(|out| out.contains("NOISE_ON_STDOUT")),
        "{answer}"
    );
}

#[tokio::test]
async fn review_assets_is_listed_and_checks_its_request_before_starting_godot() {
    let review = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_review_assets")
        .expect("godot_review_assets is listed");
    let schema = serde_json::to_value(&review).expect("tool");
    assert_eq!(schema["annotations"]["readOnlyHint"], false, "{schema}");
    assert_eq!(schema["annotations"]["destructiveHint"], false, "{schema}");
    for key in [
        "assets",
        "environment",
        "camera",
        "planes",
        "width",
        "height",
    ] {
        assert!(
            schema["inputSchema"]["properties"].get(key).is_some(),
            "{key}: {schema}"
        );
    }
    assert_eq!(schema["inputSchema"]["required"], json!(["assets"]));

    let project = project_dir();
    std::fs::write(project.path().join("rock.tscn"), "").expect("scene");
    let tools = manager_in(
        project.path(),
        PathBuf::from("godot-binary-that-does-not-exist"),
    );
    let outside = Arc::clone(&tools)
        .call_tool(
            "godot_review_assets",
            json!({"assets": [{"scene": "res://../rock.tscn"}]}),
        )
        .await;
    assert!(outside.is_error, "{}", text(&outside));
    assert!(
        text(&outside).contains("assets[0].scene"),
        "{}",
        text(&outside)
    );
    let bad_camera = Arc::clone(&tools)
        .call_tool(
            "godot_review_assets",
            json!({"assets": [{"scene": "res://rock.tscn"}], "camera": {"yaw": "left"}}),
        )
        .await;
    assert!(bad_camera.is_error, "{}", text(&bad_camera));
    assert!(
        text(&bad_camera).contains("camera.yaw"),
        "{}",
        text(&bad_camera)
    );
    // A valid request reaches the engine, which is missing here.
    let no_engine = Arc::clone(&tools)
        .call_tool(
            "godot_review_assets",
            json!({"assets": [{"scene": "res://rock.tscn"}]}),
        )
        .await;
    assert!(no_engine.is_error, "{}", text(&no_engine));
    assert!(
        text(&no_engine).contains("GODOT_PATH"),
        "{}",
        text(&no_engine)
    );
    let names: Vec<String> = std::fs::read_dir(project.path())
        .expect("project")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        !names.iter().any(|name| name.contains("review")),
        "{names:?}"
    );
}

#[tokio::test]
async fn world_map_is_listed_and_checks_its_request_before_starting_godot() {
    let map = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_world_map")
        .expect("godot_world_map is listed");
    let schema = serde_json::to_value(&map).expect("tool");
    assert_eq!(schema["annotations"]["readOnlyHint"], false, "{schema}");
    assert_eq!(schema["annotations"]["destructiveHint"], false, "{schema}");
    for key in [
        "dir",
        "glob",
        "recursive",
        "scenes",
        "rect",
        "pixels_per_metre",
        "view",
        "labels",
        "tile_metres",
    ] {
        assert!(
            schema["inputSchema"]["properties"].get(key).is_some(),
            "{key}: {schema}"
        );
    }

    let project = project_dir();
    std::fs::create_dir_all(project.path().join("zones")).expect("zones");
    std::fs::write(project.path().join("zones/zone_0_0.tscn"), "").expect("scene");
    let tools = manager_in(
        project.path(),
        PathBuf::from("godot-binary-that-does-not-exist"),
    );
    let outside = Arc::clone(&tools)
        .call_tool("godot_world_map", json!({"dir": "res://../zones"}))
        .await;
    assert!(outside.is_error, "{}", text(&outside));
    assert!(text(&outside).contains("dir:"), "{}", text(&outside));
    let unmatched = Arc::clone(&tools)
        .call_tool(
            "godot_world_map",
            json!({"dir": "res://zones", "glob": "tile_*.tscn"}),
        )
        .await;
    assert!(unmatched.is_error, "{}", text(&unmatched));
    assert!(
        text(&unmatched).contains("matches tile_*.tscn")
            && text(&unmatched).contains("Change glob"),
        "{}",
        text(&unmatched)
    );
    // The advice belongs to the argument that is wrong.
    for (args, advice, other) in [
        (json!({}), "Pass dir", "output_path"),
        (
            json!({"dir": "res://zones", "rect": [0, 0, -5, -5]}),
            "rect: [-50, -50, 50, 50]",
            "output_path",
        ),
        (
            json!({"dir": "res://zones", "output_path": "../map.png"}),
            "res://.maps/world.png",
            "detail",
        ),
    ] {
        let refused = Arc::clone(&tools)
            .call_tool("godot_world_map", args.clone())
            .await;
        let shown = text(&refused);
        assert!(
            refused.is_error && shown.contains(advice),
            "{args}: {shown}"
        );
        assert!(!shown.contains(other), "{args}: {shown}");
    }
    // A valid request reaches the engine, which is missing here.
    let no_engine = Arc::clone(&tools)
        .call_tool("godot_world_map", json!({"dir": "res://zones"}))
        .await;
    assert!(no_engine.is_error, "{}", text(&no_engine));
    assert!(
        text(&no_engine).contains("GODOT_PATH"),
        "{}",
        text(&no_engine)
    );
}

#[tokio::test]
async fn a_game_script_is_listed_and_checked_before_reaching_a_game() {
    let listed = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_game_run_script")
        .expect("godot_game_run_script is listed");
    let schema = serde_json::to_value(&listed).expect("tool");
    assert_eq!(schema["annotations"]["destructiveHint"], true, "{schema}");
    assert_eq!(schema["annotations"]["idempotentHint"], false, "{schema}");
    assert_eq!(
        schema["inputSchema"]["required"],
        json!(["script"]),
        "{schema}"
    );
    for key in ["run_id", "script", "function", "args", "timeout_seconds"] {
        assert!(
            schema["inputSchema"]["properties"].get(key).is_some(),
            "{key}: {schema}"
        );
    }

    let outside = call("godot_game_run_script", json!({"script": "/tmp/a.gd"})).await;
    assert!(outside.is_error, "{}", text(&outside));
    assert!(text(&outside).contains("res://"), "{}", text(&outside));
    // With a valid call and no game, the answer says how to start one.
    let no_game = call("godot_game_run_script", json!({"script": "res://a.gd"})).await;
    assert!(no_game.is_error, "{}", text(&no_game));
    assert!(
        text(&no_game).contains("godot_run_project") || text(&no_game).contains("editor"),
        "{}",
        text(&no_game)
    );
}

/// The class names the project's global class cache lists, with their scripts.
fn cached_classes(project: &Path) -> Vec<(String, String)> {
    godot_mcp::godot::class_cache::listed(project)
        .into_iter()
        .collect()
}

#[tokio::test]
async fn create_and_edit_without_an_editor_keep_the_class_cache_up_to_date() {
    let project = project_dir();
    let created = call(
        "godot_create_script",
        json!({"script_path": "res://scripts/part_flight.gd", "extends_class": "RefCounted",
               "class_name": "PartFlight", "project_path": project.path()}),
    )
    .await;
    assert!(!created.is_error, "{}", text(&created));
    assert!(
        text(&created).contains("Registered global class PartFlight"),
        "{}",
        text(&created)
    );
    assert_eq!(
        cached_classes(project.path()),
        [(
            "PartFlight".to_string(),
            "res://scripts/part_flight.gd".to_string()
        )]
    );
    let cache =
        std::fs::read_to_string(project.path().join(".godot/global_script_class_cache.cfg"))
            .expect("cache written");
    assert!(cache.contains("\"base\": &\"RefCounted\""), "{cache}");

    let renamed = call(
        "godot_edit_script",
        json!({"script_path": "res://scripts/part_flight.gd", "old_text": "class_name PartFlight",
               "new_text": "class_name FlightOfParts", "project_path": project.path()}),
    )
    .await;
    assert!(!renamed.is_error, "{}", text(&renamed));
    assert!(
        text(&renamed).contains("Registered global class FlightOfParts"),
        "{}",
        text(&renamed)
    );
    assert_eq!(
        cached_classes(project.path()),
        [(
            "FlightOfParts".to_string(),
            "res://scripts/part_flight.gd".to_string()
        )]
    );

    let removed = call(
        "godot_edit_script",
        json!({"script_path": "res://scripts/part_flight.gd", "old_text": "class_name FlightOfParts\n",
               "new_text": "", "project_path": project.path()}),
    )
    .await;
    assert!(!removed.is_error, "{}", text(&removed));
    assert!(
        text(&removed).contains("Removed global class FlightOfParts"),
        "{}",
        text(&removed)
    );
    assert!(cached_classes(project.path()).is_empty());

    std::fs::write(project.path().join("taken.gd"), "class_name Taken\n").expect("taken");
    let first = call(
        "godot_create_script",
        json!({"script_path": "res://taken.gd", "class_name": "Taken",
               "overwrite": true, "project_path": project.path()}),
    )
    .await;
    assert!(!first.is_error, "{}", text(&first));
    let clash = call(
        "godot_create_script",
        json!({"script_path": "res://clash.gd", "class_name": "Taken",
               "project_path": project.path()}),
    )
    .await;
    assert!(clash.is_error, "{}", text(&clash));
    assert!(
        text(&clash).contains("taken by res://taken.gd"),
        "{}",
        text(&clash)
    );
    assert!(!project.path().join("clash.gd").exists());
    assert_eq!(
        cached_classes(project.path()),
        [("Taken".to_string(), "res://taken.gd".to_string())]
    );
}

#[tokio::test]
async fn validate_script_fails_a_script_that_uses_an_unregistered_class() {
    let project = project_dir();
    std::fs::write(
        project.path().join("part_flight.gd"),
        "extends RefCounted\nclass_name PartFlight\n",
    )
    .expect("class");
    std::fs::write(
        project.path().join("pump_goal.gd"),
        "extends Node\n\nfunc _ready() -> void:\n\tvar flight = PartFlight.new()\n",
    )
    .expect("user");
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let tools = Arc::new(
        ToolManager::new(
            BridgeClient::new(free_port()),
            CliRunner::new(quiet_godot(engine.path())),
        )
        .with_working_dir(cwd.path().to_path_buf())
        .with_lsp_port(free_port()),
    );
    let validate = |path: &'static str| {
        let tools = Arc::clone(&tools);
        let project = project.path().to_path_buf();
        async move {
            tools
                .call_tool(
                    "godot_validate_script",
                    json!({"script_path": path, "project_path": project}),
                )
                .await
        }
    };

    let user = validate("res://pump_goal.gd").await;
    assert!(user.is_error, "{}", text(&user));
    let shown = text(&user);
    assert!(
        shown.contains("uses PartFlight (res://part_flight.gd)")
            && shown.contains("godot_resave_resources"),
        "{shown}"
    );

    let own = validate("res://part_flight.gd").await;
    assert!(!own.is_error, "{}", text(&own));
    assert!(
        text(&own).contains("declares class_name PartFlight"),
        "{}",
        text(&own)
    );

    godot_mcp::godot::class_cache::register(
        project.path(),
        "res://part_flight.gd",
        "extends RefCounted\nclass_name PartFlight\n",
    );
    let after = validate("res://pump_goal.gd").await;
    assert!(!after.is_error, "{}", text(&after));
    assert!(!text(&after).contains("PartFlight"), "{}", text(&after));
}

/// A stand-in for the Godot executable that runs a shell script.
#[cfg(unix)]
fn shell_godot(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("shell_godot.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write shell godot");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod shell godot");
    path
}

#[cfg(unix)]
async fn wait_until_ended(manager: &Arc<ToolManager>, id: &str) -> Value {
    for _ in 0..100 {
        let run = run_in(&status_of(manager).await, id);
        if run["running"] == false {
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("run {id} did not end");
}

#[cfg(unix)]
fn assert_not_about_the_editor(answer: &str) {
    assert!(
        !answer.contains("bridge") && !answer.contains("Launch Godot Editor"),
        "{answer}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_game_that_dies_during_a_call_says_how_and_every_tool_agrees() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let godot = shell_godot(
        tools.path(),
        "echo first-words >&2\necho last-words >&2\nsleep 1\nexit 3",
    );
    let manager = manager_in(project.path(), godot);
    let id = start_fake_run(&manager, project.path()).await;

    // The call is waiting for the game when it dies, and does not wait out any timeout.
    let started = std::time::Instant::now();
    let during = manager
        .clone()
        .call_tool("godot_game_tree", json!({}))
        .await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert!(during.is_error, "{}", text(&during));
    let answer = text(&during);
    assert!(answer.contains(&id), "{answer}");
    assert!(answer.contains("code 3"), "{answer}");
    assert!(answer.contains("did not stop it"), "{answer}");
    assert!(answer.contains("last-words"), "{answer}");
    assert!(answer.contains("game.tree"), "{answer}");
    assert_not_about_the_editor(&answer);

    // The next call, with no run to route to, says the same and not that the editor is missing.
    let next = manager
        .clone()
        .call_tool("godot_game_run_script", json!({"script": "res://check.gd"}))
        .await;
    assert!(next.is_error, "{}", text(&next));
    let answer = text(&next);
    assert!(
        answer.contains(&id) && answer.contains("code 3"),
        "{answer}"
    );
    assert_not_about_the_editor(&answer);

    // Naming the run says the same.
    let named = manager
        .clone()
        .call_tool("godot_game_tree", json!({"run_id": id}))
        .await;
    assert!(text(&named).contains("code 3"), "{}", text(&named));

    let status = status_of(&manager).await;
    let run = run_in(&status, &id);
    assert_eq!(run["running"], false, "{run}");
    assert_eq!(run["exit_code"], 3, "{run}");
    assert!(run["signal"].is_null(), "{run}");
    assert_eq!(run["ended_by"], "game", "{run}");
    assert_eq!(run["last_stderr"], json!(["first-words", "last-words"]));
    let message = status["message"].as_str().unwrap_or("");
    assert!(
        message.contains("Nothing is running") && message.contains(&id),
        "{status}"
    );

    let stopped = manager
        .clone()
        .call_tool("godot_stop_project", json!({}))
        .await;
    assert!(!stopped.is_error, "{}", text(&stopped));
    let stopped = script_answer(&stopped);
    let message = stopped["message"].as_str().unwrap_or("");
    assert!(
        message.contains("Nothing was running") && message.contains("code 3"),
        "{stopped}"
    );
    let ended = &stopped["recently_ended"][0];
    assert_eq!(ended["run_id"], id.as_str(), "{stopped}");
    assert_eq!(ended["exit_code"], 3, "{stopped}");
    assert_eq!(ended["ended_by"], "game", "{stopped}");
    assert_eq!(ended["how_ended"], run["how_ended"], "{stopped}");
    assert_eq!(ended["last_stderr"], run["last_stderr"], "{stopped}");

    // What it printed stays readable without knowing the id.
    let output = manager
        .clone()
        .call_tool("godot_run_output", json!({}))
        .await;
    assert!(!output.is_error, "{}", text(&output));
    let output = script_answer(&output);
    assert_eq!(output["run_id"], id.as_str(), "{output}");
    assert_eq!(output["running"], false, "{output}");
    assert!(output.to_string().contains("last-words"), "{output}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_game_killed_from_outside_names_the_signal() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let manager = manager_in(
        project.path(),
        shell_godot(tools.path(), "sleep 0.2\nkill -KILL $$"),
    );
    let id = start_fake_run(&manager, project.path()).await;
    let run = wait_until_ended(&manager, &id).await;
    assert_eq!(run["signal"], 9, "{run}");
    assert_eq!(run["exit_code"], -1, "{run}");
    assert_eq!(run["ended_by"], "game", "{run}");
    let how = run["how_ended"].as_str().unwrap_or("");
    assert!(how.contains("SIGKILL") && how.contains("outside"), "{how}");
    assert!(how.contains("did not stop it"), "{how}");
    let call = manager
        .clone()
        .call_tool("godot_game_tree", json!({"run_id": id}))
        .await;
    assert!(text(&call).contains("SIGKILL"), "{}", text(&call));
}

#[cfg(unix)]
#[tokio::test]
async fn a_game_this_server_stopped_says_so_afterwards() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let manager = manager_in(project.path(), common::sleeping_godot(tools.path()));
    let id = start_fake_run(&manager, project.path()).await;

    let stopped = manager
        .clone()
        .call_tool("godot_stop_project", json!({}))
        .await;
    let stopped = script_answer(&stopped);
    assert_eq!(stopped["message"], "Stopped 1 managed run(s).", "{stopped}");
    assert_eq!(stopped["stopped"]["runs"][0]["ended_by"], "server");
    assert_eq!(stopped["recently_ended"], json!([]), "{stopped}");

    let again = manager
        .clone()
        .call_tool("godot_stop_project", json!({}))
        .await;
    let again = script_answer(&again);
    let message = again["message"].as_str().unwrap_or("");
    assert!(
        message.contains("Nothing was running") && message.contains("this server stopped it"),
        "{again}"
    );
    assert_eq!(again["recently_ended"][0]["run_id"], id.as_str(), "{again}");

    let call = manager
        .clone()
        .call_tool("godot_game_tree", json!({}))
        .await;
    assert!(
        text(&call).contains("this server stopped it"),
        "{}",
        text(&call)
    );
}

/// Output that is not UTF-8 must not close the pipe: the game's next print would die of SIGPIPE.
#[cfg(unix)]
#[tokio::test]
async fn output_that_is_not_utf8_does_not_kill_the_game() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let manager = manager_in(
        project.path(),
        shell_godot(
            tools.path(),
            "printf 'bad \\377 bytes\\n'\nprintf 'bad \\377 bytes\\n' >&2\nwhile :; do echo still-here; echo still-here >&2; sleep 0.1; done",
        ),
    );
    let id = start_fake_run(&manager, project.path()).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let run = run_in(&status_of(&manager).await, &id);
    assert_eq!(run["running"], true, "{run}");
    let stopped = manager
        .clone()
        .call_tool("godot_stop_project", json!({"run_id": id}))
        .await;
    let stopped = script_answer(&stopped);
    assert_eq!(stopped["ended_by"], "server", "{stopped}");
    let tail = stopped["last_stderr"].to_string();
    assert!(tail.contains("still-here"), "{tail}");
}

/// The frog-world case without an editor: a global shader uniform is a Dictionary holding a
/// Vector4, given as value_text; the engine reads it and its one-line text is written.
#[tokio::test]
async fn project_setting_without_an_editor_stores_a_value_text() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let frog = r#"{"type": "vec4", "value": Vector4(0, -1000, 0, 0)}"#;
    let answer = json!({"value_type": "Dictionary", "text": frog, "defined": false}).to_string();
    let (godot, request) = common::setting_godot(engine.path(), &answer);

    let result = set_with_engine(
        godot,
        json!({"key": "shader_globals/frog_push", "value_text": frog,
               "project_path": project.path()}),
    )
    .await;

    assert!(!result.is_error, "{}", text(&result));
    let asked: Value =
        serde_json::from_str(&std::fs::read_to_string(&request).expect("request")).expect("json");
    assert_eq!(
        asked,
        json!({"key": "shader_globals/frog_push", "text": frog})
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        format!("{FROG_PROJECT}\n[shader_globals]\n\nfrog_push={frog}\n")
    );
}

/// A String stored by an earlier call is not replaced by a value of another type without
/// replace_type, is with it, and the answer says what to do.
#[tokio::test]
async fn project_setting_without_an_editor_replaces_a_stored_string_only_with_replace_type() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let wrong = format!(
        "{FROG_PROJECT}\n[shader_globals]\n\nfrog_push=\"{{\\\"type\\\": \\\"vec4\\\"}}\"\n"
    );
    std::fs::write(&project_file, &wrong).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let frog = r#"{"type": "vec4", "value": Vector4(0, -1000, 0, 0)}"#;
    let answer =
        json!({"type": "String", "value_type": "Dictionary", "text": frog, "defined": false})
            .to_string();
    let set = |replace_type: bool| {
        let (godot, _) = common::setting_godot(engine.path(), &answer);
        set_with_engine(
            godot,
            json!({"key": "shader_globals/frog_push", "value_text": frog,
                   "replace_type": replace_type, "project_path": project.path()}),
        )
    };

    let refused = set(false).await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("replace_type"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        wrong
    );
    let replaced = set(true).await;
    assert!(!replaced.is_error, "{}", text(&replaced));
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        format!("{FROG_PROJECT}\n[shader_globals]\n\nfrog_push={frog}\n")
    );
}

#[tokio::test]
async fn project_setting_without_an_editor_removes_a_setting() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let wrong = format!("{FROG_PROJECT}\n[shader_globals]\n\nfrog_push=\"{{}}\"\n");
    std::fs::write(&project_file, &wrong).expect("project.godot");

    let removed = call(
        "godot_set_project_setting",
        json!({"key": "shader_globals/frog_push", "remove": true, "project_path": project.path()}),
    )
    .await;
    assert!(!removed.is_error, "{}", text(&removed));
    assert!(text(&removed).contains("Removed"), "{}", text(&removed));
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT
    );
    // Removing what is not stored changes nothing and says so.
    let again = call(
        "godot_set_project_setting",
        json!({"key": "shader_globals/frog_push", "remove": true, "project_path": project.path()}),
    )
    .await;
    assert!(!again.is_error, "{}", text(&again));
    assert!(text(&again).contains("not stored"), "{}", text(&again));
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT
    );
}

/// The frog-world case: a feature override (`name.mobile`) is removed on its own; the setting
/// it overrides and the other overrides stay.
#[tokio::test]
async fn project_setting_without_an_editor_removes_a_feature_override() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let renderer = "\n[rendering]\n\nrenderer/rendering_method=\"forward_plus\"\nrenderer/rendering_method.mobile=\"gl_compatibility\"\nrenderer/rendering_method.web=\"gl_compatibility\"\n";
    std::fs::write(&project_file, format!("{FROG_PROJECT}{renderer}")).expect("project.godot");

    let removed = call(
        "godot_set_project_setting",
        json!({"key": "rendering/renderer/rendering_method.mobile", "remove": true,
               "replace_type": false, "project_path": project.path()}),
    )
    .await;
    assert!(!removed.is_error, "{}", text(&removed));
    assert!(text(&removed).contains("Removed"), "{}", text(&removed));
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        format!(
            "{FROG_PROJECT}\n[rendering]\n\nrenderer/rendering_method=\"forward_plus\"\nrenderer/rendering_method.web=\"gl_compatibility\"\n"
        )
    );
}

/// A manager whose bridge is on `port` and whose "Godot" sleeps for 8 seconds, like an editor
/// that is still starting.
fn manager_with_starting_editor(
    project: &Path,
    port: u16,
    engine: &Path,
    wait: std::time::Duration,
) -> Arc<ToolManager> {
    Arc::new(
        ToolManager::new(
            BridgeClient::new(port),
            CliRunner::new(common::sleeping_godot(engine)),
        )
        .with_working_dir(project.to_path_buf())
        .with_editor_connect_wait(wait),
    )
}

/// The frog-world race: right after godot_update_addon restart_editor: true the editor this
/// server launched runs but is not connected yet. A setting written to project.godot then is
/// saved over by the editor, so the call waits for it and goes through it.
#[tokio::test]
async fn project_setting_waits_for_a_launched_editor_that_is_still_connecting() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let stored = format!(
        "{FROG_PROJECT}\n[rendering]\n\nrenderer/rendering_method.mobile=\"gl_compatibility\"\n"
    );
    std::fs::write(&project_file, &stored).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let port = free_port();
    let manager = manager_with_starting_editor(
        project.path(),
        port,
        engine.path(),
        std::time::Duration::from_secs(6),
    );
    let launched = manager
        .clone()
        .call_tool(
            "godot_launch_editor",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(!launched.is_error, "{}", text(&launched));

    let dir = project.path().display().to_string();
    let bridge_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        common::MockBridge::start_on(port, move |command| {
            match command["type"].as_str().unwrap_or_default() {
                "get_project_info" => common::Reply::Ok(json!({"project_dir": dir})),
                "set_project_setting" => common::Reply::Ok(json!({
                    "key": command["params"]["key"], "removed": true, "previous": "gl_compatibility"
                })),
                _ => common::Reply::Ok(json!({})),
            }
        })
        .await
    });

    let removed = manager
        .clone()
        .call_tool(
            "godot_set_project_setting",
            json!({"key": "rendering/renderer/rendering_method.mobile", "remove": true}),
        )
        .await;
    let bridge = bridge_task.await.expect("bridge");
    assert!(!removed.is_error, "{}", text(&removed));
    assert!(
        text(&removed).contains("\"removed\": true"),
        "{}",
        text(&removed)
    );
    let sent: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "set_project_setting")
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["params"]["remove"], true, "{sent:?}");
    // The editor removes it; the server did not write the file behind its back.
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        stored
    );
}

/// A launched editor that does not connect in time: nothing is written, since the editor would
/// save its own settings over the file.
#[tokio::test]
async fn project_setting_refuses_to_write_under_a_launched_editor_that_does_not_connect() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let stored = format!(
        "{FROG_PROJECT}\n[rendering]\n\nrenderer/rendering_method.mobile=\"gl_compatibility\"\n"
    );
    std::fs::write(&project_file, &stored).expect("project.godot");
    let engine = tempfile::tempdir().expect("engine dir");
    let manager = manager_with_starting_editor(
        project.path(),
        free_port(),
        engine.path(),
        std::time::Duration::from_millis(800),
    );
    let launched = manager
        .clone()
        .call_tool(
            "godot_launch_editor",
            json!({"project_path": project.path()}),
        )
        .await;
    assert!(!launched.is_error, "{}", text(&launched));

    for args in [
        json!({"key": "rendering/renderer/rendering_method.mobile", "remove": true}),
        json!({"key": "application/config/name", "value": "Toad"}),
    ] {
        let result = manager
            .clone()
            .call_tool("godot_set_project_setting", args.clone())
            .await;
        assert!(result.is_error, "{args}: {}", text(&result));
        assert!(
            text(&result).contains("not connected"),
            "{args}: {}",
            text(&result)
        );
        assert!(
            text(&result).contains("repeat the call"),
            "{args}: {}",
            text(&result)
        );
    }
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        stored
    );
}

#[tokio::test]
async fn project_setting_takes_exactly_one_of_value_value_text_and_remove() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    for (args, needle) in [
        (json!({"value": 1, "value_text": "1"}), "only one"),
        (json!({"value": 1, "remove": true}), "only one"),
        (json!({}), "Missing value"),
        (json!({"value": null}), "remove: true"),
        (json!({"value_text": 5}), "string"),
        (json!({"remove": "yes"}), "boolean"),
    ] {
        let mut args = args;
        args["key"] = json!("custom/x/y");
        args["project_path"] = json!(project.path());
        let result = call("godot_set_project_setting", args.clone()).await;
        assert!(result.is_error, "{args}: {}", text(&result));
        assert!(text(&result).contains(needle), "{args}: {}", text(&result));
    }
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        FROG_PROJECT
    );
}

/// The frog-world case with the real engine and no editor: a String stored first (with a note
/// that points to value_text), a value text refused over it, replaced with replace_type, read
/// back by Godot as a Dictionary holding a Vector4, then removed. A text with an Object or one
/// that does not parse is refused, and an engine setting keeps its type with replace_type.
#[tokio::test]
#[ignore = "needs GODOT_PATH pointing at a Godot 4.5+ executable"]
async fn project_setting_without_an_editor_reads_value_text_with_the_real_engine() {
    let godot = PathBuf::from(std::env::var("GODOT_PATH").expect("set GODOT_PATH"));
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    std::fs::write(&project_file, FROG_PROJECT).expect("project.godot");
    let key = "shader_globals/frog_push";
    let frog = r#"{"type": "vec4", "value": Vector4(0, -1000, 0, 0)}"#;
    let set = |args: Value| {
        let mut args = args;
        args["project_path"] = json!(project.path());
        set_with_engine(godot.clone(), args)
    };

    let string = set(json!({"key": key, "value": frog})).await;
    assert!(!string.is_error, "{}", text(&string));
    assert!(text(&string).contains("value_text"), "{}", text(&string));
    let refused = set(json!({"key": key, "value_text": frog})).await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("replace_type"),
        "{}",
        text(&refused)
    );
    let replaced = set(json!({"key": key, "value_text": frog, "replace_type": true})).await;
    assert!(!replaced.is_error, "{}", text(&replaced));
    let written = std::fs::read_to_string(&project_file).expect("project.godot");
    assert!(
        written.ends_with(&format!("\n[shader_globals]\n\nfrog_push={frog}\n")),
        "{written}"
    );

    // Godot reads it back as a Dictionary holding a Vector4.
    let check = project.path().join("check.gd");
    std::fs::write(
        &check,
        "extends SceneTree\nfunc _init() -> void:\n\tvar v: Variant = ProjectSettings.get_setting(\"shader_globals/frog_push\")\n\tprint(\"FROG=\", type_string(typeof(v)), \" \", type_string(typeof(v[\"value\"])), \" \", v[\"value\"])\n\tquit()\n",
    )
    .expect("check script");
    let output = std::process::Command::new(&godot)
        .args(["--headless", "--path"])
        .arg(project.path())
        .arg("--script")
        .arg(&check)
        .output()
        .expect("run godot");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("FROG=Dictionary Vector4 (0.0, -1000.0, 0.0, 0.0)"),
        "{stdout}"
    );
    std::fs::remove_file(&check).expect("remove check");

    for (args, needle) in [
        (
            json!({"key": key, "value_text": "{\"a\": Object(Node)}"}),
            "built-in",
        ),
        // Godot reads ; outside a string as a comment: the quote after it opens no string.
        (
            json!({"key": key, "value_text": "{;\"\n\"a\": Object(RefCounted,\"a\":1)\n;\"\n}"}),
            "not a built-in type",
        ),
        (
            json!({"key": key, "value_text": "Resource(\"res://x.tres\")"}),
            "built-in",
        ),
        (
            json!({"key": key, "value_text": "Vector4(0, "}),
            "not a value",
        ),
        (
            json!({"key": "physics/2d/default_gravity_vector", "value_text": "Vector3(0, 1, 0)", "replace_type": true}),
            "setting of the engine",
        ),
    ] {
        let result = set(args.clone()).await;
        assert!(result.is_error, "{args}: {}", text(&result));
        assert!(text(&result).contains(needle), "{args}: {}", text(&result));
    }
    let vector =
        set(json!({"key": "physics/2d/default_gravity_vector", "value_text": "Vector2(0, 2)"}))
            .await;
    assert!(!vector.is_error, "{}", text(&vector));

    let removed = set(json!({"key": key, "remove": true})).await;
    assert!(!removed.is_error, "{}", text(&removed));
    let written = std::fs::read_to_string(&project_file).expect("project.godot");
    assert!(!written.contains("shader_globals"), "{written}");
    assert!(
        written.contains("\n2d/default_gravity_vector=Vector2(0, 2)\n"),
        "{written}"
    );
}

#[tokio::test]
async fn a_movie_run_puts_movie_maker_before_the_separator_and_user_args_after_it() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({
                "mode": "process",
                "user_args": ["--save-profile=trailer"],
                "movie": {"path": "res://movies/clip.avi", "fps": 30, "quit_after_frames": 90}
            }),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(
        text(&result).contains("Movie Maker records"),
        "{}",
        text(&result)
    );
    assert!(
        text(&result).contains("90 frames (3.00 s"),
        "{}",
        text(&result)
    );

    // Windows quotes each argument of a batch file; compare the paths without the quotes.
    let arguments = wait_for_file(&record).await.replace('"', "");
    let (engine, game) = arguments.split_once(" -- ").unwrap_or((&arguments, ""));
    assert_eq!(arguments.matches(" -- ").count(), 1, "{arguments}");
    let output = project.path().join("movies").join("clip.avi");
    assert!(
        engine.contains(&format!("--write-movie {}", output.display())),
        "{arguments}"
    );
    assert!(engine.contains("--fixed-fps 30"), "{arguments}");
    assert!(engine.contains("--quit-after 90"), "{arguments}");
    assert!(game.contains("--save-profile=trailer"), "{arguments}");
    assert!(!game.contains("--write-movie"), "{arguments}");
    // The folder is made, and hidden from the editor's import.
    assert!(project.path().join("movies/.gdignore").is_file());

    let status = Arc::clone(&tools)
        .call_tool("godot_get_run_status", json!({}))
        .await;
    let status: Value = serde_json::from_str(&text(&status)).expect("status json");
    let movie = &status["process_runs"][0]["movie"];
    assert_eq!(movie["format"], "avi", "{status}");
    assert_eq!(movie["fps"], 30, "{status}");
    assert_eq!(movie["quit_after_frames"], 90, "{status}");
}

#[tokio::test]
async fn a_movie_run_defaults_to_sixty_frames_a_second_without_a_frame_limit() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": "frames/shot.png"}}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("PNG sequence"), "{}", text(&result));
    // Windows quotes each argument of a batch file; compare the paths without the quotes.
    let arguments = wait_for_file(&record).await.replace('"', "");
    assert!(arguments.contains("--fixed-fps 60"), "{arguments}");
    assert!(!arguments.contains("--quit-after"), "{arguments}");
    assert!(!arguments.contains(" -- "), "{arguments}");
}

#[tokio::test]
async fn a_movie_request_that_cannot_be_recorded_is_refused_before_godot_starts() {
    let project = common::runnable_project_dir();
    let outside = tempfile::tempdir().expect("outside");
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    let outside_path = outside.path().join("clip.avi").display().to_string();
    let cases = [
        (json!({"movie": {"path": "res://clip.avi"}}), "process"),
        (
            json!({"mode": "auto", "movie": {"path": "res://clip.avi"}}),
            "process",
        ),
        (
            json!({"mode": "process", "held": true, "movie": {"path": "res://clip.avi"}}),
            "held",
        ),
        (
            json!({"mode": "process", "headless": true, "movie": {"path": "res://clip.avi"}}),
            "headless",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://clip.mp4"}}),
            ".avi or .png",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://movies/.avi"}}),
            ".avi or .png",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://../clip.avi"}}),
            "cannot be used",
        ),
        (
            json!({"mode": "process", "movie": {"path": outside_path}}),
            "GODOT_MCP_MOVIE_DIR",
        ),
        (
            json!({"mode": "process", "movie": {}}),
            "Missing required key 'path' in movie",
        ),
        (
            json!({"mode": "process", "movie": "res://clip.avi"}),
            "must be an object",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://clip.avi", "fps": 0}}),
            "movie.fps",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://clip.avi", "fps": 30.5}}),
            "movie.fps",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://clip.avi", "quit_after_frames": -1}}),
            "quit_after_frames",
        ),
        (
            json!({"mode": "process", "movie": {"path": "res://clip.avi", "quality": 1}}),
            "Unknown key 'quality' in movie",
        ),
    ];
    for (args, needle) in cases {
        let result = Arc::clone(&tools)
            .call_tool("godot_run_project", args.clone())
            .await;
        assert!(result.is_error, "{args}: {}", text(&result));
        assert!(text(&result).contains(needle), "{args}: {}", text(&result));
    }
    assert!(
        !record.exists(),
        "a refused movie request still launched Godot"
    );
    assert!(!outside.path().join("clip.avi").exists());
}

#[tokio::test]
async fn a_movie_outside_the_project_needs_the_folder_the_person_allowed() {
    let project = common::runnable_project_dir();
    let allowed = tempfile::tempdir().expect("allowed");
    let (godot, record) = recording_godot(project.path());
    let tools = Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(project.path().to_path_buf())
            .with_movie_dir(Some(allowed.path().to_path_buf())),
    );
    let output = allowed.path().join("trailer").join("take1.avi");
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": output.display().to_string()}}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    // Windows quotes each argument of a batch file; compare the paths without the quotes.
    let arguments = wait_for_file(&record).await.replace('"', "");
    assert!(
        arguments.contains(&format!("--write-movie {}", output.display())),
        "{arguments}"
    );
    assert!(allowed.path().join("trailer").is_dir());
    // A folder outside the project is not the editor's, so it gets no .gdignore.
    assert!(!allowed.path().join("trailer/.gdignore").exists());

    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let refused = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": elsewhere.path().join("x.avi").display().to_string()}}),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains(&allowed.path().display().to_string()),
        "{}",
        text(&refused)
    );
}

#[tokio::test]
async fn the_allowed_recordings_folder_is_created_when_it_does_not_exist_yet() {
    let project = common::runnable_project_dir();
    let parent = tempfile::tempdir().expect("parent");
    let allowed = parent.path().join("movies");
    let (godot, record) = recording_godot(project.path());
    let tools = Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(project.path().to_path_buf())
            .with_movie_dir(Some(allowed.clone())),
    );

    // A path elsewhere is still refused, and the refusal does not create the allowed folder.
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let refused = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": elsewhere.path().join("x.avi").display().to_string()}}),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(!allowed.exists(), "a refused path created the folder");

    let output = allowed.join("take1.avi");
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": output.display().to_string()}}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(allowed.is_dir());
    // Windows quotes each argument of a batch file; compare the paths without the quotes.
    let arguments = wait_for_file(&record).await.replace('"', "");
    assert!(
        arguments.contains(&format!("--write-movie {}", output.display())),
        "{arguments}"
    );
}

/// A path refused for any reason makes no folder, even one spelled inside the recordings folder
/// the person allowed: neither one that climbs out with `..` nor one with the wrong extension,
/// and not through a link beside the missing folder.
#[tokio::test]
async fn a_refused_movie_path_does_not_create_the_recordings_folder() {
    let project = common::runnable_project_dir();
    let parent = tempfile::tempdir().expect("parent");
    let allowed = parent.path().join("movies").join("shorts");
    let (godot, record) = recording_godot(project.path());
    let tools = Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(project.path().to_path_buf())
            .with_movie_dir(Some(allowed.clone())),
    );
    #[cfg(unix)]
    {
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        std::os::unix::fs::symlink(elsewhere.path(), parent.path().join("link")).expect("symlink");
    }
    let mut refused_paths = vec![
        format!("{}/../x.avi", allowed.display()),
        allowed.join("clip.mp4").display().to_string(),
        parent
            .path()
            .join("movies")
            .join("shorts-old")
            .join("x.avi")
            .display()
            .to_string(),
    ];
    if cfg!(unix) {
        refused_paths.push(
            parent
                .path()
                .join("link")
                .join("x.avi")
                .display()
                .to_string(),
        );
    }
    for requested in refused_paths {
        let refused = Arc::clone(&tools)
            .call_tool(
                "godot_run_project",
                json!({"mode": "process", "movie": {"path": requested}}),
            )
            .await;
        assert!(refused.is_error, "{requested}: {}", text(&refused));
        assert!(
            !parent.path().join("movies").exists(),
            "{requested} made a folder"
        );
    }
    assert!(
        !record.exists(),
        "a refused movie request still launched Godot"
    );

    let output = allowed.join("take1.avi");
    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": output.display().to_string()}}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    assert!(allowed.is_dir());
    wait_for_file(&record).await;
}

/// The recordings folder and the requested path may name the same missing folder in different
/// ways: through `..`, or through a link above it.
#[tokio::test]
async fn a_missing_recordings_folder_is_recognized_in_any_spelling() {
    let parent = tempfile::tempdir().expect("parent");
    let real = parent.path().join("real");
    std::fs::create_dir(&real).expect("real folder");
    #[allow(unused_mut)]
    let mut spellings = vec![(real.join("..").join("movies"), parent.path().join("movies"))];
    #[cfg(unix)]
    {
        let link = parent.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        spellings.push((link.join("one"), real.join("one")));
        spellings.push((real.join("two"), link.join("two")));
    }
    for (allowed, requested) in spellings {
        let project = common::runnable_project_dir();
        let (godot, record) = recording_godot(project.path());
        let tools = Arc::new(
            ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
                .with_working_dir(project.path().to_path_buf())
                .with_movie_dir(Some(allowed.clone())),
        );
        let result = Arc::clone(&tools)
            .call_tool(
                "godot_run_project",
                json!({"mode": "process", "movie": {"path": requested.join("take1.avi").display().to_string()}}),
            )
            .await;
        assert!(!result.is_error, "{}: {}", allowed.display(), text(&result));
        assert!(requested.is_dir());
        wait_for_file(&record).await;
    }
}

/// The folder a refusal names can be used as it is written, also when the setting climbs with
/// `..`, which a requested path may not contain.
#[tokio::test]
async fn the_recordings_folder_a_refusal_names_can_be_recorded_into() {
    let project = common::runnable_project_dir();
    let parent = tempfile::tempdir().expect("parent");
    let game = parent.path().join("game");
    std::fs::create_dir(&game).expect("game folder");
    let (godot, record) = recording_godot(project.path());
    let tools = Arc::new(
        ToolManager::new(BridgeClient::new(free_port()), CliRunner::new(godot))
            .with_working_dir(project.path().to_path_buf())
            .with_movie_dir(Some(game.join("..").join("movies"))),
    );
    let movie = |path: std::path::PathBuf| json!({"mode": "process", "movie": {"path": path}});
    let refused = Arc::clone(&tools)
        .call_tool("godot_run_project", movie(game.join("x.avi")))
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    let message = text(&refused);
    let named = message
        .split("this server allows, ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .expect("the refusal names the folder")
        .trim();

    let result = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            movie(Path::new(named).join("take1.avi")),
        )
        .await;
    assert!(!result.is_error, "{named}: {}", text(&result));
    assert!(parent.path().join("movies").is_dir());
    wait_for_file(&record).await;
}

#[tokio::test]
async fn an_earlier_recording_is_replaced_only_when_asked() {
    let project = common::runnable_project_dir();
    let (godot, record) = recording_godot(project.path());
    let tools = manager_in(project.path(), godot);
    std::fs::create_dir_all(project.path().join("movies")).unwrap();
    std::fs::write(project.path().join("movies/clip00000000.png"), b"old").unwrap();
    std::fs::write(project.path().join("movies/clip.wav"), b"old").unwrap();
    let movie = json!({"path": "res://movies/clip.png"});
    let refused = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": movie}),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(text(&refused).contains("overwrite"), "{}", text(&refused));
    assert!(!record.exists());

    let replaced = Arc::clone(&tools)
        .call_tool(
            "godot_run_project",
            json!({"mode": "process", "movie": {"path": "res://movies/clip.png", "overwrite": true}}),
        )
        .await;
    assert!(!replaced.is_error, "{}", text(&replaced));
    assert!(!project.path().join("movies/clip00000000.png").exists());
    assert!(!project.path().join("movies/clip.wav").exists());
    wait_for_file(&record).await;
}

/// godot_move_file refuses a destination name that cannot be written into Godot's text files as
/// it is (a quote, a backslash, a control character, or another character Godot refuses in file
/// names), before anything changes: a quote or a newline in the new path would end the quoted
/// path in a scene or project.godot and let the rest of the name be read as new lines of the
/// file. A name with spaces or other letters still moves.
#[tokio::test]
async fn a_destination_name_godot_cannot_store_is_refused() {
    let project = project_dir();
    let root = project.path();
    std::fs::write(
        root.join("project.godot"),
        "config_version=5\n\n[application]\n\nrun/main_scene=\"res://main.tscn\"\n\n[autoload]\n\nIcon=\"*res://a.gd\"\n",
    )
    .expect("project.godot");
    std::fs::write(root.join("a.gd"), "extends Node\n").expect("a.gd");
    std::fs::write(
        root.join("main.tscn"),
        "[gd_scene format=3]\n\n[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1\"]\n\n[node name=\"Main\" type=\"Node\"]\nscript = ExtResource(\"1\")\n",
    )
    .expect("main.tscn");
    let snapshot = || {
        walk(root)
            .into_iter()
            .map(|entry| (entry.clone(), std::fs::read(&entry).expect("readable")))
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    let mv = |to: &str| {
        let args = json!({"project_path": root, "moves": [{"from": "res://a.gd", "to": to}]});
        async move { call("godot_move_file", args).await }
    };
    for to in [
        "res://b\".gd",
        "res://b\"]\n[ext_resource type=\"Script\" path=\"res://evil.gd\" id=\"9\"]\n#.gd",
        "res://b\n[autoload]\nEvil=\"*res://evil.gd\".gd",
        "res://b\r.gd",
        "res://b\t.gd",
        "res://b\u{0}.gd",
        "res://dir\u{1}/b.gd",
        "res://b:c.gd",
        "res://b?.gd",
        "res://b*.gd",
        "res://b|.gd",
        "res://b<.gd",
        "res://b>.gd",
        "res://b%.gd",
        "res://b%20.gd",
        "res://nul.gd",
        "res://aux/b.gd",
    ] {
        let refused = mv(to).await;
        assert!(refused.is_error, "{to:?}: {}", text(&refused));
        assert!(
            text(&refused).contains("Nothing was moved"),
            "{to:?}: {}",
            text(&refused)
        );
        // Windows reads `b:c.gd` as a path on the drive B, which is outside the project.
        let reason = if cfg!(windows) && to == "res://b:c.gd" {
            "outside the project"
        } else {
            "cannot be used as a file name"
        };
        assert!(
            text(&refused).contains(reason),
            "{to:?}: {}",
            text(&refused)
        );
        assert!(snapshot() == before, "{to:?}: a refused move changed files");
    }

    let moved = mv("res://Σκηνές και κώδικας/my script.gd").await;
    assert!(!moved.is_error, "{}", text(&moved));
    let main = std::fs::read_to_string(root.join("main.tscn")).expect("main.tscn");
    assert!(
        main.contains("path=\"res://Σκηνές και κώδικας/my script.gd\""),
        "{main}"
    );
}

/// A runtime from before aimed sheets refuses aim with frames; the tool says to update the addon.
#[tokio::test]
async fn an_aimed_sheet_on_an_older_runtime_names_the_update() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(move |command| {
        match command["type"].as_str().unwrap_or_default() {
            "get_run_status" => Reply::Ok(json!({"running": true})),
            "game_status" => Reply::Ok(json!({"sessions": [{"session": 7, "hello": "{}"}]})),
            "game_send" => {
                let request: Value = serde_json::from_str(command["params"]["data"][0].as_str().expect("request")).expect("JSON");
                Reply::OkWithEvent(json!({"sent": true}), json!({
                    "type": "event", "event": "game.message", "data": {
                        "session": 7, "message": "mcp:reply",
                        "data": [json!({"id": request["id"], "error": {"code": "BAD_PARAMS", "message": "aim takes one picture: leave frames at 1."}}).to_string()]
                    }
                }))
            }
            _ => Reply::Err("unexpected command".into())
        }
    })
    .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    let refused = manager
        .call_tool(
            "godot_game_screenshot",
            json!({"run_id": "editor", "aim": {"at": [0, 0, 0]}, "frames": 4}),
        )
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("godot_update_addon"),
        "{}",
        text(&refused)
    );
}

/// An editor game whose runtime answers every `input.wait` with `answer`, and the tool manager
/// that reaches it.
async fn editor_game_answering_waits(answer: Value) -> (common::MockBridge, Arc<ToolManager>) {
    use common::{MockBridge, Reply};
    let bridge =
        MockBridge::start(
            move |command| match command["type"].as_str().unwrap_or_default() {
                "get_run_status" => Reply::Ok(json!({"running": true})),
                "game_status" => Reply::Ok(json!({"sessions": [{"session": 7, "hello": "{}"}]})),
                "game_send" => {
                    let request: Value = serde_json::from_str(
                        command["params"]["data"][0].as_str().expect("request"),
                    )
                    .expect("JSON");
                    Reply::OkWithEvent(
                        json!({"sent": true}),
                        json!({
                            "type": "event", "event": "game.message", "data": {
                                "session": 7, "message": "mcp:reply",
                                "data": [json!({"id": request["id"], "result": answer}).to_string()]
                            }
                        }),
                    )
                }
                _ => Reply::Err("unexpected command".into()),
            },
        )
        .await;
    let manager = Arc::new(ToolManager::new(
        BridgeClient::new(bridge.port),
        CliRunner::new(PathBuf::from("unused-godot")),
    ));
    (bridge, manager)
}

/// A runtime older than `seconds` ignores it and waits one frame. Its answer has no `seconds`,
/// and the tool says the wait did not happen instead of reporting it as done.
#[tokio::test]
async fn a_wait_in_seconds_on_a_runtime_without_seconds_is_an_error_that_names_the_update() {
    let (_old_bridge, old) = editor_game_answering_waits(json!({"frames": 1})).await;
    let refused = old
        .clone()
        .call_tool("godot_game_wait", json!({"run_id": "editor", "seconds": 2}))
        .await;
    assert!(refused.is_error, "{}", text(&refused));
    assert!(
        text(&refused).contains("godot_update_addon"),
        "{}",
        text(&refused)
    );
    // A frame wait on the same runtime is answered as before.
    let frames = old
        .clone()
        .call_tool("godot_game_wait", json!({"run_id": "editor", "frames": 1}))
        .await;
    assert!(!frames.is_error, "{}", text(&frames));

    let (_bridge, current) =
        editor_game_answering_waits(json!({"frames": 290, "seconds": 2.0034})).await;
    let waited = current
        .clone()
        .call_tool("godot_game_wait", json!({"run_id": "editor", "seconds": 2}))
        .await;
    assert!(!waited.is_error, "{}", text(&waited));
    assert!(text(&waited).contains("2.0034"), "{}", text(&waited));
}

#[test]
fn the_wait_tool_offers_game_seconds_next_to_frames() {
    let wait = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_game_wait")
        .expect("godot_game_wait");
    let wait = serde_json::to_value(&wait).expect("tool");
    let seconds = &wait["inputSchema"]["properties"]["seconds"];
    assert_eq!(seconds["type"], "number", "{seconds}");
    assert_eq!(seconds["maximum"], 60, "{seconds}");
}

/// The editor keeps what its last game sent to the debugger (Debugger > Errors) after that game
/// ended, and godot_run_output answers it then instead of saying nothing runs.
#[tokio::test]
async fn run_output_answers_the_editors_kept_debugger_errors_after_its_game_ended() {
    let bridge = common::MockBridge::start(|command: &Value| {
        match command["type"].as_str().unwrap_or_default() {
            "game_status" => common::Reply::Ok(json!({"sessions": []})),
            "get_run_status" => common::Reply::Ok(json!({"running": false})),
            "game_errors" => {
                assert_eq!(command["params"]["level"], "warning", "{command}");
                assert_eq!(command["params"]["groups"], true, "{command}");
                common::Reply::Ok(json!({
                    "session": 0,
                    "running": false,
                    "error_count": 0,
                    "warning_count": 468,
                    "group_count": 1,
                    "groups": [{"level": "warning", "text": "UNUSED_VARIABLE: x", "file": "res://a.gd", "line": 3, "count": 468}],
                }))
            }
            other => common::Reply::Err(format!("unexpected {other}")),
        }
    })
    .await;
    let cwd = tempfile::tempdir().expect("cwd");
    let manager = Arc::new(
        ToolManager::new(
            BridgeClient::new(bridge.port),
            CliRunner::new(PathBuf::from("unused-godot")),
        )
        .with_working_dir(cwd.path().to_path_buf()),
    );
    let output = manager
        .clone()
        .call_tool("godot_run_output", json!({"level": "warning"}))
        .await;
    assert!(!output.is_error, "{}", text(&output));
    let answer: Value = serde_json::from_str(&text(&output)).expect("json");
    assert_eq!(answer["running"], false, "{answer}");
    assert_eq!(answer["debugger_errors"]["warning_count"], 468, "{answer}");
    assert_eq!(
        answer["debugger_errors"]["groups"][0]["count"], 468,
        "{answer}"
    );
    assert!(
        answer["message"]
            .as_str()
            .is_some_and(|message| message.contains("Debugger > Errors")),
        "{answer}"
    );
}

/// The editor and the running game read every JSON number as a 64-bit float, so an integer they
/// would read as another number is refused before anything is sent. The answer names the integer,
/// its place and the limit.
#[tokio::test]
async fn an_integer_json_cannot_carry_is_refused_before_it_is_sent() {
    let bridge = common::MockBridge::start(|command| {
        common::Reply::Ok(json!({"from_editor": command["type"]}))
    })
    .await;
    let manager = manager_of(&bridge);
    for (tool, args, number, place) in [
        (
            "godot_set_node_properties",
            json!({"node_path": "Player", "properties": {"hp": 1, "steam_id": 9_007_199_254_740_993_i64}}),
            "9007199254740993",
            "properties.steam_id",
        ),
        (
            "godot_set_node_properties",
            json!({"node_path": "Player", "properties": {"ids": [1, {"own": -9_007_199_254_740_992_i64}]}}),
            "-9007199254740992",
            "properties.ids[1].own",
        ),
        (
            "godot_add_node",
            json!({"node_type": "Node2D", "node_name": "A", "properties": {"metadata/id": 76_561_198_000_000_001_i64}}),
            "76561198000000001",
            "properties.metadata/id",
        ),
        (
            "godot_set_resource_properties",
            json!({"resource_path": "res://a.tres", "properties": {"id": u64::MAX}}),
            "18446744073709551615",
            "properties.id",
        ),
        (
            "godot_set_import_params",
            json!({"path": "res://a.png", "params": {"process/size_limit": 9_007_199_254_740_992_i64}}),
            "9007199254740992",
            "params.process/size_limit",
        ),
        (
            "godot_set_export_preset",
            json!({"name": "Web", "options": {"version/code": 9_007_199_254_740_992_i64}}),
            "9007199254740992",
            "options.version/code",
        ),
        (
            "godot_game_set",
            json!({"path": ".", "properties": {"steam_id": 9_007_199_254_740_993_i64}}),
            "9007199254740993",
            "properties.steam_id",
        ),
        (
            "godot_game_call",
            json!({"path": ".", "method": "greet", "permit": ["greet"], "args": ["hi", 9_007_199_254_740_993_i64]}),
            "9007199254740993",
            "args[1]",
        ),
        (
            "godot_game_wait",
            json!({"node": ".", "property": "steam_id", "op": "eq", "value": 9_007_199_254_740_993_i64}),
            "9007199254740993",
            "value",
        ),
    ] {
        let result = Arc::clone(&manager).call_tool(tool, args).await;
        let message = text(&result);
        assert!(result.is_error, "{tool}: {message}");
        for part in [number, place, "9007199254740991"] {
            assert!(message.contains(part), "{tool}: {part} missing: {message}");
        }
    }
    let changing: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| {
            command["type"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("set_") || kind == "add_node")
        })
        .collect();
    assert!(changing.is_empty(), "{changing:?}");
}

#[tokio::test]
async fn numbers_json_carries_exactly_are_sent_as_they_are() {
    let bridge = common::MockBridge::start(|command| {
        common::Reply::Ok(json!({"from_editor": command["type"]}))
    })
    .await;
    let properties = json!({
        "most": 9_007_199_254_740_991_i64,
        "least": -9_007_199_254_740_991_i64,
        "far": 1e300,
        "digits": "9007199254740993",
        "list": [1, 2.5]
    });
    let result = manager_of(&bridge)
        .call_tool(
            "godot_set_node_properties",
            json!({"node_path": "Player", "properties": properties}),
        )
        .await;
    assert!(!result.is_error, "{}", text(&result));
    let sent = bridge
        .received()
        .into_iter()
        .find(|command| command["type"] == "set_node_properties")
        .expect("the command was sent");
    assert_eq!(sent["params"]["properties"], properties, "{sent}");
}

/// A whole number that JSON would change goes to the editor as text, which Godot reads digit by
/// digit, so the setting is the same as the one written without an editor.
#[tokio::test]
async fn a_setting_integer_beyond_json_reaches_the_editor_as_text() {
    let project = project_dir();
    let (bridge, manager) = manager_with_editor(
        project.path(),
        &["set_project_setting"],
        PathBuf::from("unused-godot"),
    )
    .await;
    let set = |value: Value| {
        Arc::clone(&manager).call_tool(
            "godot_set_project_setting",
            json!({"key": "custom/ids/steam", "value": value}),
        )
    };
    let large = set(json!(-9_007_199_254_740_993_i64)).await;
    assert!(!large.is_error, "{}", text(&large));
    let small = set(json!(1280)).await;
    assert!(!small.is_error, "{}", text(&small));
    let sent: Vec<Value> = bridge
        .received()
        .into_iter()
        .filter(|command| command["type"] == "set_project_setting")
        .map(|command| command["params"].clone())
        .collect();
    assert_eq!(
        sent,
        [
            json!({"key": "custom/ids/steam", "value_text": "-9007199254740993"}),
            json!({"key": "custom/ids/steam", "value": 1280}),
        ]
    );
}

#[tokio::test]
async fn a_setting_that_would_become_another_number_is_refused_with_and_without_an_editor() {
    let project = project_dir();
    let project_file = project.path().join("project.godot");
    let before = std::fs::read_to_string(&project_file).expect("project.godot");
    let (bridge, manager) = manager_with_editor(
        project.path(),
        &["set_project_setting"],
        PathBuf::from("unused-godot"),
    )
    .await;
    let engine = tempfile::tempdir().expect("engine dir");
    let (godot, _) = common::setting_godot(engine.path(), r#"{"defined":false}"#);
    for (value, needle) in [
        (json!(u64::MAX), "64-bit"),
        (json!({"id": 9_007_199_254_740_993_i64}), "value_text"),
        (json!([1, [9_007_199_254_740_993_i64]]), "value_text"),
    ] {
        let live = Arc::clone(&manager)
            .call_tool(
                "godot_set_project_setting",
                json!({"key": "custom/ids/steam", "value": value}),
            )
            .await;
        assert!(live.is_error, "{value}: {}", text(&live));
        assert!(text(&live).contains(needle), "{value}: {}", text(&live));
        let offline = set_with_engine(
            godot.clone(),
            json!({"key": "custom/ids/steam", "value": value, "project_path": project.path()}),
        )
        .await;
        assert!(offline.is_error, "{value}: {}", text(&offline));
        assert!(
            text(&offline).contains(needle),
            "{value}: {}",
            text(&offline)
        );
    }
    assert!(
        bridge
            .received()
            .iter()
            .all(|command| command["type"] != "set_project_setting"),
        "a refused value reached the editor"
    );
    assert_eq!(
        std::fs::read_to_string(&project_file).expect("project.godot"),
        before
    );
    // One number keeps every digit without an editor.
    let exact = set_with_engine(
        godot,
        json!({"key": "custom/ids/steam", "value": 9_007_199_254_740_993_i64, "project_path": project.path()}),
    )
    .await;
    assert!(!exact.is_error, "{}", text(&exact));
    let written = std::fs::read_to_string(&project_file).expect("project.godot");
    assert!(
        written.contains("ids/steam=9007199254740993\n"),
        "{written}"
    );
}
/// Every tool that writes a new file into the project refuses a name Godot cannot store or a file
/// system reads as another file, Godot's own cache folder and a `user://` path, before it writes
/// anything. `a.txt:b.tscn` used to be "created" as a hidden stream of `a.txt` on Windows.
#[tokio::test]
async fn a_new_file_gets_a_name_every_system_reads_as_written() {
    let project = common::runnable_project_dir();
    let root = project.path();
    std::fs::write(root.join("a.txt"), "keep").expect("a.txt");
    std::fs::create_dir(root.join("zones")).expect("zones");
    std::fs::write(root.join("zones/z.tscn"), "[gd_scene format=3]\n").expect("zone");
    let engine = tempfile::tempdir().expect("engine dir");
    let cwd = tempfile::tempdir().expect("working dir");
    let manager = checked_manager(cwd.path(), common::classifying_godot(engine.path()));
    let snapshot = || {
        walk(root)
            .into_iter()
            .map(|entry| (entry.clone(), std::fs::read(&entry).expect("readable")))
            .collect::<Vec<_>>()
    };
    let before = snapshot();

    type Args = fn(&str) -> Value;
    let creating: [(&str, &str, Args); 5] = [
        (
            "godot_create_scene",
            "tscn",
            |path| json!({"scene_path": path, "root_type": "Node"}),
        ),
        (
            "godot_create_resource",
            "tres",
            |path| json!({"resource_path": path, "class_name": "Curve"}),
        ),
        (
            "godot_create_script",
            "gd",
            |path| json!({"script_path": path}),
        ),
        (
            "godot_create_shader",
            "gdshader",
            |path| json!({"shader_path": path, "code": "shader_type canvas_item;\n"}),
        ),
        (
            "godot_world_map",
            "png",
            |path| json!({"dir": "res://zones", "output_path": path}),
        ),
    ];
    let writing: [(&str, &str, Args); 1] = [(
        "godot_run_project",
        "avi",
        |path| json!({"mode": "process", "movie": {"path": path}}),
    )];
    // Names no tool may write, then names only Godot's own files must not have.
    let everywhere = [
        ("res://a.txt:b", "a.txt:b"),
        ("res://folder./b", "folder."),
        ("res://LEVELS~1/b", "LEVELS~1"),
        ("res://con", "device"),
        ("res://sub/NUL.old", "device"),
        ("res://com7/b", "device"),
        ("res://.godot/b", ".godot folder"),
        ("res://.GODOT/b", ".godot folder"),
        ("user://b", "user://"),
    ];
    let godot_files = [
        ("res://a?b", "'?'"),
        ("res://odd%name", "'%'"),
        ("res://line\nbreak", "'\\n'"),
        ("res://new/ b", "space"),
    ];
    for (tool, extension, args) in creating.iter().chain(&writing) {
        let mut cases = everywhere.to_vec();
        if *tool != "godot_run_project" {
            cases.extend(godot_files);
        }
        for (path, needle) in cases {
            let mut args = args(&format!("{path}.{extension}"));
            args["project_path"] = json!(root);
            let refused = Arc::clone(&manager).call_tool(tool, args.clone()).await;
            assert!(refused.is_error, "{tool} {args}: {}", text(&refused));
            assert!(
                text(&refused).contains(needle),
                "{tool} {args}: {}",
                text(&refused)
            );
            assert!(snapshot() == before, "{tool} {args} wrote a file");
        }
    }

    // A folder that has such a name already is used as it is.
    std::fs::create_dir(root.join("odd%dir")).expect("odd folder");
    let made = manager
        .call_tool(
            "godot_create_scene",
            json!({"scene_path": "res://odd%dir/b.tscn", "root_type": "Node", "project_path": root}),
        )
        .await;
    assert!(!made.is_error, "{}", text(&made));
    assert!(root.join("odd%dir/b.tscn").is_file());
}

/// A new project's folder gets a name every system reads as written too.
#[tokio::test]
async fn a_new_project_is_not_made_in_a_folder_named_like_a_device() {
    let parent = tempfile::tempdir().expect("parent");
    for (folder, needle) in [
        ("aux", "device"),
        ("games./one", "games."),
        ("a.txt:b", "a.txt:b"),
    ] {
        let refused = call(
            "godot_create_project",
            json!({"project_path": parent.path().join(folder), "name": "Game"}),
        )
        .await;
        assert!(refused.is_error, "{folder}: {}", text(&refused));
        assert!(
            text(&refused).contains(needle),
            "{folder}: {}",
            text(&refused)
        );
        assert_eq!(walk(parent.path()), Vec::<PathBuf>::new(), "{folder}");
    }
}

/// The names of a project's files with what they hold.
type Files<'a> = &'a [(&'a str, &'a str)];

/// A project that holds `files`, with `settings` in its `[application]` section.
fn project_with(settings: &str, files: Files) -> tempfile::TempDir {
    let project = tempfile::tempdir().expect("temp project");
    let all = [(
        "project.godot",
        format!("config_version=5\n\n[application]\n\nconfig/name=\"Test\"\n{settings}\n"),
    )]
    .into_iter()
    .chain(files.iter().map(|(name, body)| (*name, body.to_string())));
    for (name, body) in all {
        let file = project.path().join(name);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("mkdir");
        std::fs::write(file, body).expect("write a project file");
    }
    project
}

#[tokio::test]
async fn a_run_without_a_scene_to_start_is_refused_before_godot_starts() {
    const SCENE: &str = "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Node\"]\n";
    const TEXTURE: &str = "[remap]\n\nimporter=\"texture\"\ntype=\"CompressedTexture2D\"\n";
    let main_scene = "run/main_scene=\"res://main.tscn\"";
    let with_main: &[(&str, &str)] = &[("main.tscn", SCENE)];
    let cases: &[(&str, Files, Value, &str)] = &[
        ("", &[], json!({}), "no main scene"),
        ("run/main_scene=\"\"", &[], json!({}), "no main scene"),
        (main_scene, &[], json!({}), "res://main.tscn"),
        (
            main_scene,
            with_main,
            json!({"scene": "res://levels/two.tscn"}),
            "does not exist",
        ),
        (
            main_scene,
            &[("main.tscn", SCENE), ("player.gd", "extends Node\n")],
            json!({"scene": "res://player.gd"}),
            "not a scene",
        ),
        (
            main_scene,
            &[("a.png", "x"), ("a.png.import", TEXTURE)],
            json!({"scene": "res://a.png"}),
            "not a scene",
        ),
    ];
    for (settings, files, arguments, expected) in cases {
        for mode in ["process", "auto"] {
            let project = project_with(settings, files);
            let engine = tempfile::tempdir().expect("engine dir");
            let (godot, record) = common::recording_godot(engine.path());
            let mut arguments = arguments.clone();
            arguments["mode"] = json!(mode);
            let result = manager_in(project.path(), godot)
                .call_tool("godot_run_project", arguments.clone())
                .await;
            let message = text(&result);
            assert!(result.is_error, "{settings} {arguments}: {message}");
            assert!(message.contains(expected), "{arguments}: {message}");
            assert!(result.error_code().is_some(), "{message}");
            assert!(!record.exists(), "Godot was started for {arguments}");
        }
    }
}

#[tokio::test]
async fn a_run_starts_with_every_kind_of_scene_godot_can_start() {
    const SCENE: &str = "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Node\"]\n";
    const MODEL: &str = "[remap]\n\nimporter=\"scene\"\ntype=\"PackedScene\"\n";
    let cases: &[(&str, Files, Value)] = &[
        (
            "run/main_scene=\"res://main.tscn\"",
            &[("main.tscn", SCENE)],
            json!({}),
        ),
        // Only Godot knows which file a uid names.
        ("run/main_scene=\"uid://cpond\"", &[], json!({})),
        (
            "run/main_scene.editor=\"res://main.tscn\"",
            &[("main.tscn", SCENE)],
            json!({}),
        ),
        (
            "",
            &[
                (
                    "override.cfg",
                    "[application]\n\nrun/main_scene=\"res://main.tscn\"\n",
                ),
                ("main.tscn", SCENE),
            ],
            json!({}),
        ),
        (
            "",
            &[("main.tscn", SCENE)],
            json!({"scene": "res://main.tscn"}),
        ),
        (
            "",
            &[("ship.glb", "x"), ("ship.glb.import", MODEL)],
            json!({"scene": "res://ship.glb"}),
        ),
    ];
    for (settings, files, arguments) in cases {
        let project = project_with(settings, files);
        let mut arguments = arguments.clone();
        arguments["mode"] = json!("process");
        let result = manager_in(project.path(), fake_godot(project.path()))
            .call_tool("godot_run_project", arguments)
            .await;
        assert!(!result.is_error, "{settings} {files:?}: {}", text(&result));
    }
}

#[tokio::test]
async fn run_script_follows_a_base_that_is_an_inner_class() {
    const LIBRARY: &str = "class_name Library extends RefCounted\n\nconst Alias = preload(\"res://loop.gd\")\n\nclass Plain:\n\tvar a = 1\n\nclass Widget extends Node:\n\tclass Deep extends Widget:\n\t\tpass\n\nclass Loop extends SceneTree:\n\tpass\n\nclass Late:\n\t# The base may stand in the body.\n\textends MainLoop\n\nclass ByAlias extends Alias:\n\tpass\n";
    let refused = [
        (
            "extends \"res://library.gd\".Widget",
            "Widget in res://library.gd extends Node",
        ),
        (
            "extends \"library.gd\".Widget.Deep",
            "Widget in res://library.gd extends Node",
        ),
        ("extends \"res://library.gd\".Plain", "extends RefCounted"),
        (
            "extends Library.Widget",
            "Widget in res://library.gd extends Node",
        ),
    ];
    let started = [
        "extends \"res://library.gd\".Loop",
        "extends \"res://library.gd\".Late",
        "extends Library.Loop",
        // What the check cannot follow is left to Godot.
        "extends \"res://library.gd\".ByAlias",
        "extends \"res://library.gd\".Missing",
    ];
    let run = |header: &'static str| async move {
        let project = project_with(
            "",
            &[
                ("library.gd", LIBRARY),
                ("loop.gd", "extends SceneTree\n"),
                (
                    ".godot/global_script_class_cache.cfg",
                    "list=[{\n\"base\": &\"RefCounted\",\n\"class\": &\"Library\",\n\"path\": \"res://library.gd\"\n}]\n",
                ),
                ("tool.gd", &format!("{header}\n")),
            ],
        );
        let engine = tempfile::tempdir().expect("engine dir");
        let (godot, record) = common::recording_godot(engine.path());
        let result = manager_in(project.path(), godot)
            .call_tool(
                "godot_run_script",
                json!({"script": "res://tool.gd", "timeout_seconds": 20}),
            )
            .await;
        (text(&result), record.exists())
    };
    for (header, reason) in refused {
        let (message, ran) = run(header).await;
        assert!(!ran, "{header}: Godot was started: {message}");
        assert!(message.contains(reason), "{header}: {message}");
        assert!(message.contains("not SceneTree or MainLoop"), "{message}");
    }
    for header in started {
        let (message, ran) = run(header).await;
        assert!(ran, "{header}: {message}");
    }
}

/// Importing and exporting start an editor. Its bridge would answer calls meant for the person's
/// editor while it runs, and what they change would be gone when it exits.
#[tokio::test]
async fn the_editors_that_import_and_export_open_no_bridge() {
    let project = project_dir();
    let engine = tempfile::tempdir().expect("engine dir");
    let godot = common::env_printing_godot(engine.path(), "GODOT_MCP_NO_BRIDGE");
    let runner = CliRunner::new(godot);
    let limit = std::time::Duration::from_secs(20);
    let root = project.path();
    let output = root.join("build/game.pck");
    let printed = [
        runner.import_project(root).await.expect("import").stdout,
        runner
            .import_project_within(root, limit)
            .await
            .expect("import within")
            .stdout,
        runner
            .export_project(root, ExportMode::Pack, "Linux", &output, limit)
            .await
            .expect("export")
            .stdout,
    ];
    for stdout in printed {
        assert!(stdout.contains("GODOT_MCP_NO_BRIDGE=[1]"), "{stdout}");
    }
}

/// A limit is refused by name: a value outside it is never replaced by another one without a word.
#[tokio::test]
async fn a_value_outside_a_limit_is_refused_and_not_replaced() {
    let step = |step: Value| json!({"steps": [step]});
    for (tool, arguments, needle) in [
        (
            "godot_game_wait",
            json!({"frames": -5}),
            "'frames' must be at least 0",
        ),
        (
            "godot_game_wait",
            json!({"frames": 100000}),
            "'frames' must be at most 600",
        ),
        (
            "godot_game_wait",
            json!({"node": "Player", "timeout": 0}),
            "'timeout' must be at least 1",
        ),
        (
            "godot_game_wait",
            json!({"node": "Player", "timeout": 601}),
            "'timeout' must be at most 600",
        ),
        (
            "godot_game_observe",
            json!({"signals": ["hit"], "frames": 0}),
            "'frames' must be at least 1",
        ),
        (
            "godot_game_observe",
            json!({"signals": ["hit"], "frames": 601}),
            "'frames' must be at most 600",
        ),
        (
            "godot_game_tree",
            json!({"depth": -1}),
            "'depth' must be at least 0",
        ),
        (
            "godot_game_tree",
            json!({"max_nodes": 0}),
            "'max_nodes' must be at least 1",
        ),
        (
            "godot_game_tree",
            json!({"max_nodes": 401}),
            "'max_nodes' must be at most 400",
        ),
        (
            "godot_game_screenshot",
            json!({"max_dimension": 1}),
            "'max_dimension' must be at least 16",
        ),
        (
            "godot_game_screenshot",
            json!({"max_dimension": 4097}),
            "'max_dimension' must be at most 4096",
        ),
        (
            "godot_capture_viewport",
            json!({"max_dimension": -1}),
            "'max_dimension' must be at least 16",
        ),
        (
            "godot_run_output",
            json!({"level": "loud"}),
            "must be one of",
        ),
        (
            "godot_run_output",
            json!({"since": -1}),
            "'since' must be at least 0",
        ),
        (
            "godot_debug_control",
            json!({"action": "pause", "wait_seconds": -1}),
            "'wait_seconds' must be at least 0",
        ),
        (
            "godot_debug_control",
            json!({"action": "pause", "wait_seconds": 301}),
            "'wait_seconds' must be at most 300",
        ),
        (
            "godot_debug_state",
            json!({"frame": -1}),
            "'frame' must be at least 0",
        ),
        (
            "godot_game_input",
            step(json!({"type": "wait", "frames": 601})),
            "frames' must be at most 600",
        ),
        (
            "godot_game_input",
            step(json!({"type": "wait", "node": "Player", "timeout": 0})),
            "timeout' must be at least 1",
        ),
        (
            "godot_game_input",
            step(json!({"type": "joy_axis", "axis": "left_x", "value": 1.5})),
            "value' must be at most 1",
        ),
        (
            "godot_game_input",
            step(json!({"type": "action", "action": "jump", "strength": 2})),
            "strength' must be at most 1",
        ),
    ] {
        let answer = call(tool, arguments.clone()).await;
        assert!(answer.is_error, "{tool} {arguments}: {}", text(&answer));
        assert!(
            text(&answer).contains(needle),
            "{tool} {arguments}: {}",
            text(&answer)
        );
    }
}

/// The run would never stop there, and the caller would not know why.
#[tokio::test]
async fn a_run_started_with_a_breakpoint_that_cannot_stop_it_says_so() {
    let project = common::runnable_project_dir();
    std::fs::write(
        project.path().join("walker.gd"),
        "extends Node\n\nfunc _ready() -> void:\n\t# go\n\tprint(1)\n",
    )
    .expect("walker.gd");
    let tools = tempfile::tempdir().expect("tools dir");
    let manager = manager_in(project.path(), common::sleeping_godot(tools.path()));
    let start = |breakpoints: Value| {
        let manager = manager.clone();
        let path = project.path().to_path_buf();
        async move {
            let started = manager
                .clone()
                .call_tool(
                    "godot_run_project",
                    json!({"mode": "process", "headless": true, "project_path": path,
                           "breakpoints": breakpoints}),
                )
                .await;
            let _ = manager.call_tool("godot_stop_project", json!({})).await;
            assert!(!started.is_error, "{}", text(&started));
            text(&started)
        }
    };
    let warned = start(json!([
        "res://gone.gd:3",
        "res://walker.gd:99",
        "res://walker.gd:2",
        "res://walker.gd:4",
        "res://walker.gd:5"
    ]))
    .await;
    for said in [
        "res://gone.gd:3 cannot stop the game: the project has no such file",
        "res://walker.gd:99 cannot stop the game: the file has 5 lines",
        "res://walker.gd:2 cannot stop the game: the line is empty",
        "res://walker.gd:4 cannot stop the game: the line is a comment",
    ] {
        assert!(warned.contains(said), "{said}: {warned}");
    }
    assert!(!warned.contains("walker.gd:5"), "{warned}");
    let quiet = start(json!(["res://walker.gd:5"])).await;
    assert!(!quiet.contains("cannot stop"), "{quiet}");
}

/// The editor's Play mode takes no breakpoints from this server.
#[tokio::test]
async fn breakpoints_that_the_play_mode_ignores_are_named() {
    let bridge = common::MockBridge::start(|command| match command["type"].as_str() {
        Some("run_project") => common::Reply::Ok(json!({"running": true})),
        _ => common::Reply::Ok(json!({})),
    })
    .await;
    let manager = editor_manager(&bridge);
    let played = manager
        .call_tool(
            "godot_run_project",
            json!({"breakpoints": ["res://walker.gd:5"]}),
        )
        .await;
    assert!(!played.is_error, "{}", text(&played));
    assert!(
        text(&played).contains("breakpoints were not set"),
        "{}",
        text(&played)
    );
}

/// Scripts name a class_name without its path; deleting the script that declares it breaks them.
#[tokio::test]
async fn a_script_whose_class_other_scripts_name_is_not_deleted_without_force() {
    let project = project_dir();
    let root = project.path();
    for (name, script) in [
        ("stats.gd", "class_name Stats\nextends Resource\n"),
        ("hero.gd", "extends Node\n\n@export var stats: Stats\n"),
        (
            "talk.gd",
            "extends Node\n\nenum Page { STATS }\n# Stats\nvar title := \"Stats\"\nvar my_Stats := Menu.Stats\n",
        ),
        ("lonely.gd", "class_name Lonely extends Node\n"),
    ] {
        std::fs::write(root.join(name), script).expect("script");
    }
    let delete = |paths: Value| async move {
        call(
            "godot_delete_file",
            json!({"paths": paths, "project_path": root}),
        )
        .await
    };
    let refused = delete(json!(["res://stats.gd"])).await;
    assert!(refused.is_error, "{}", text(&refused));
    let body = text(&refused);
    let start = body.find('{').expect("a report");
    let report: Value = serde_json::Deserializer::from_str(&body[start..])
        .into_iter()
        .next()
        .expect("a report")
        .expect("JSON report");
    assert_eq!(
        report["references"][0]["referenced_by"],
        json!([{"file": "res://hero.gd", "by": ["class_name"], "kind": "used"}]),
        "{report}"
    );
    assert!(root.join("stats.gd").exists());

    let lonely = delete(json!(["res://lonely.gd"])).await;
    assert!(!lonely.is_error, "{}", text(&lonely));
    let both = delete(json!(["res://stats.gd", "res://hero.gd"])).await;
    assert!(!both.is_error, "{}", text(&both));
}

/// An editor on the server's port may hold another project than the one the server works in; a
/// scene tool then edits that one, and the caller should see it.
#[tokio::test]
async fn a_scene_tool_says_when_the_editor_holds_another_project() {
    let (mine, other) = (project_dir(), project_dir());
    let shown = |dir: &tempfile::TempDir| dir.path().to_string_lossy().replace('\\', "/");
    for (open, differs) in [(&other, true), (&mine, false)] {
        let dir = shown(open);
        let bridge = common::MockBridge::start(move |command| match command["type"].as_str() {
            Some("get_project_info") => common::Reply::Ok(json!({"project_dir": dir})),
            Some("remove_node") => common::Reply::ErrCode("NOT_FOUND", "Node not found".into()),
            _ => common::Reply::Ok(json!({"path": "Intruder"})),
        })
        .await;
        let tools = Arc::new(
            ToolManager::new(
                BridgeClient::new(bridge.port),
                CliRunner::new(PathBuf::from("unused-godot")),
            )
            .with_working_dir(mine.path().to_path_buf()),
        );
        let ask = |tool: &'static str, args: Value| Arc::clone(&tools).call_tool(tool, args);
        let added = ask(
            "godot_add_node",
            json!({"node_type": "Node", "node_name": "Intruder"}),
        )
        .await;
        assert!(!added.is_error, "{}", text(&added));
        let note = script_answer(&added)["other_project"].to_string();
        assert_eq!(note.contains(&shown(&other)), differs, "{}", text(&added));
        assert_eq!(note.contains(&shown(&mine)), differs, "{}", text(&added));
        let failed = ask("godot_remove_node", json!({"node_path": "Gone"})).await;
        assert!(failed.is_error, "{}", text(&failed));
        assert_eq!(
            text(&failed).contains(&shown(&other)),
            differs,
            "{}",
            text(&failed)
        );
        // A tool of the running game has nothing to do with it.
        let status = ask("godot_get_run_status", json!({})).await;
        assert!(
            !text(&status).contains("other_project"),
            "{}",
            text(&status)
        );
        let infos = bridge
            .received()
            .iter()
            .filter(|command| command["type"] == "get_project_info")
            .count();
        assert_eq!(infos, 1, "the project is asked for once per connection");
    }
}

/// A move the editor refuses reports what it moved: nothing.
#[tokio::test]
async fn a_move_the_editor_refuses_counts_no_moved_files() {
    use common::{MockBridge, Reply};
    let project = project_dir();
    std::fs::write(project.path().join("b.gd"), "extends Node\n").expect("script");
    let dir = project.path().display().to_string();
    let bridge = MockBridge::start(move |command| match command["type"].as_str() {
        Some("move_files_check") => Reply::Ok(json!({
            "refused": [{"path": "res://b.gd", "reason": "unsaved changes"}], "warnings": []
        })),
        _ => Reply::Ok(json!({"project_dir": dir, "project_path": dir})),
    })
    .await;
    let result = editor_manager(&bridge)
        .call_tool(
            "godot_move_file",
            json!({"moves": [{"from": "res://b.gd", "to": "res://c.gd"}]}),
        )
        .await;
    let shown = text(&result);
    assert!(
        result.is_error && shown.contains("unsaved changes"),
        "{shown}"
    );
    assert!(shown.contains("\"files_moved\": 0"), "{shown}");
}

/// A script in another encoding is named, and the advice is to convert it.
#[tokio::test]
async fn a_script_that_is_not_utf8_is_named_by_the_code_tools() {
    let project = project_dir();
    std::fs::write(
        project.path().join("latin1.gd"),
        b"extends Node\n# caf\xe9\n",
    )
    .expect("script");
    for (tool, more) in [
        ("godot_code_diagnostics", json!({})),
        ("godot_code_symbols", json!({})),
        ("godot_code_definition", json!({"line": 1, "character": 1})),
    ] {
        let mut args = json!({"script_path": "res://latin1.gd", "project_path": project.path()});
        if let (Some(args), Some(more)) = (args.as_object_mut(), more.as_object()) {
            args.extend(more.clone());
        }
        let result = call(tool, args).await;
        let shown = text(&result);
        assert!(result.is_error, "{tool}: {shown}");
        assert!(
            shown.contains("res://latin1.gd is not valid UTF-8") && shown.contains("Convert"),
            "{tool}: {shown}"
        );
    }
}

/// An unknown parameter is named by its start: a key can be as long as the message that holds it.
#[tokio::test]
async fn a_very_long_unknown_parameter_is_shortened_in_the_refusal() {
    let mut args = serde_json::Map::new();
    args.insert("b".repeat(200_000), json!(1));
    let result = call("godot_get_version", Value::Object(args)).await;
    let shown = text(&result);
    assert!(
        result.is_error && shown.contains("Unknown parameter 'bbbb"),
        "{shown:.200}"
    );
    assert!(shown.len() < 1_000, "{} bytes", shown.len());
}

/// Without a working engine the advice names the places GODOT_PATH may be set in; a project's
/// own .env is none of them.
#[tokio::test]
async fn the_version_failure_says_where_godot_path_is_set() {
    let result = call("godot_get_version", json!({})).await;
    let shown = text(&result);
    assert!(result.is_error, "{shown}");
    assert!(shown.contains("\"env\" block"), "{shown}");
}

/// Advice that names a tool which does not exist sends an agent looking for it.
#[test]
fn every_tool_named_in_the_sources_exists() {
    fn collect(dir: &std::path::Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("source folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .is_some_and(|end| end == "rs" || end == "gd")
            {
                files.push(path);
            }
        }
    }
    // Names that start like a tool's and are none.
    let other = [
        "godot_mcp",
        "godot_path",
        "godot_paths",
        "godot_bin",
        "godot_console_path",
        "godot_version",
        "godot_x",
        "godot_failed",
        "godot_get_debug_log",
    ];
    let names: Vec<String> = ToolManager::list_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect(&root.join("src"), &mut files);
    collect(&root.join("addons"), &mut files);
    let mut wrong = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).expect("source");
        // Only what stands in quotes on its line: identifiers of the code may look alike.
        let quoted = source
            .lines()
            .flat_map(|line| line.split('"').skip(1).step_by(2));
        for word in
            quoted.flat_map(|text| text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_'))
        {
            // `godot_game_*` stands for a group of tools, `godot_mcp_...` is the addon's own.
            if word.starts_with("godot_")
                && !word.ends_with('_')
                && !word.starts_with("godot_mcp_")
                && !other.contains(&word)
                && !names.iter().any(|name| name == word)
            {
                wrong.push(format!("{}: {word}", file.display()));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The success answer of `tool` as the JSON object it has to be.
async fn object_of(manager: &Arc<ToolManager>, tool: &str, args: Value) -> Value {
    let result = Arc::clone(manager).call_tool(tool, args).await;
    let shown = text(&result);
    assert!(!result.is_error, "{tool}: {shown}");
    let answer: Value =
        serde_json::from_str(&shown).unwrap_or_else(|error| panic!("{tool}: {error}: {shown}"));
    assert!(answer.is_object(), "{tool}: {shown}");
    answer
}

/// What a tool did is read from fields, without an editor as with one: the fields the editor's
/// answer has are there, and a sentence for a person is in message.
#[tokio::test]
async fn answers_without_an_editor_are_objects_with_the_editors_fields() {
    let project = project_dir();
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let engine = tempfile::tempdir().expect("engine dir");
    let manager = manager_in(project.path(), common::classifying_godot(engine.path()));

    let absolute = project.path().join("levels/a.tscn");
    let scene = object_of(
        &manager,
        "godot_create_scene",
        json!({"scene_path": absolute, "root_type": "Node3D", "root_name": "Level"}),
    )
    .await;
    assert_eq!(scene["created"], true, "{scene}");
    assert_eq!(scene["scene_path"], "res://levels/a.tscn", "{scene}");
    assert_eq!(scene["root_type"], "Node3D", "{scene}");
    assert_eq!(scene["root_name"], "Level", "{scene}");
    assert_eq!(scene["project_dir"], dir, "{scene}");
    assert!(scene["message"].is_string(), "{scene}");

    let resource = object_of(
        &manager,
        "godot_create_resource",
        json!({"resource_path": "res://c.tres", "class_name": "Curve"}),
    )
    .await;
    assert_eq!(resource["resource_path"], "res://c.tres", "{resource}");
    assert_eq!(resource["class_name"], "Curve", "{resource}");
    assert_eq!(resource["verified"], true, "{resource}");
    assert!(
        resource["uid"]
            .as_str()
            .is_some_and(|uid| uid.starts_with("uid://")),
        "{resource}"
    );

    let key = "custom/title";
    let first = object_of(
        &manager,
        "godot_set_project_setting",
        json!({"key": key, "value": "Frog"}),
    )
    .await;
    assert_eq!(first["key"], key, "{first}");
    assert_eq!(first["saved"], true, "{first}");
    assert_eq!(first["type"], "String", "{first}");
    assert_eq!(first["previous"], Value::Null, "{first}");
    let second = object_of(
        &manager,
        "godot_set_project_setting",
        json!({"key": key, "value": "Toad"}),
    )
    .await;
    assert_eq!(second["previous"], "Frog", "{second}");
    let removed = object_of(
        &manager,
        "godot_set_project_setting",
        json!({"key": key, "remove": true}),
    )
    .await;
    assert_eq!(removed["removed"], true, "{removed}");
    assert_eq!(removed["previous"], "Toad", "{removed}");
    let again = object_of(
        &manager,
        "godot_set_project_setting",
        json!({"key": key, "remove": true}),
    )
    .await;
    assert_eq!(again["removed"], false, "{again}");
    assert_eq!(again["previous"], Value::Null, "{again}");

    let version = object_of(&manager, "godot_get_version", json!({})).await;
    assert_eq!(version["source"], "godot", "{version}");
    assert!(version["version_string"].is_string(), "{version}");
}

/// Scripts, runs and editors answer with fields too, so no client has to read a sentence.
#[tokio::test]
async fn scripts_runs_and_editors_answer_with_fields() {
    let project = common::runnable_project_dir();
    let dir = project.path().to_string_lossy().replace('\\', "/");
    let manager = manager_in(project.path(), common::sleeping_godot(project.path()));

    let run = object_of(
        &manager,
        "godot_run_project",
        json!({"mode": "process", "headless": true}),
    )
    .await;
    assert_eq!(run["mode"], "process", "{run}");
    assert_eq!(run["project_dir"], dir, "{run}");
    assert_eq!(run["held"], false, "{run}");
    assert!(run["pid"].as_u64().is_some_and(|pid| pid > 0), "{run}");
    let id = run["run_id"].as_str().expect("run id").to_string();
    let stopped = Arc::clone(&manager)
        .call_tool("godot_stop_project", json!({"run_id": id}))
        .await;
    assert!(!stopped.is_error, "{}", text(&stopped));

    let editor = object_of(&manager, "godot_launch_editor", json!({})).await;
    assert_eq!(editor["already_open"], false, "{editor}");
    assert_eq!(editor["project_dir"], dir, "{editor}");
    let pid = editor["pid"].as_u64().expect("pid");
    let twice = object_of(&manager, "godot_launch_editor", json!({})).await;
    assert_eq!(twice["already_open"], true, "{twice}");
    assert_eq!(twice["pid"], pid, "{twice}");
    let closed = object_of(&manager, "godot_close_editor", json!({"discard": true})).await;
    assert_eq!(closed["closed"], true, "{closed}");
    assert_eq!(closed["pid"], pid, "{closed}");

    let checked = checked_manager(project.path(), quiet_godot(project.path()));
    let script = object_of(
        &checked,
        "godot_create_script",
        json!({"script_path": "res://a.gd", "extends_class": "Node"}),
    )
    .await;
    assert_eq!(script["created"], true, "{script}");
    assert_eq!(script["script_path"], "res://a.gd", "{script}");
    assert_eq!(script["valid"], true, "{script}");
    let valid = object_of(
        &checked,
        "godot_validate_script",
        json!({"script_path": "res://a.gd"}),
    )
    .await;
    assert_eq!(valid["valid"], true, "{valid}");
    assert_eq!(valid["script_path"], "res://a.gd", "{valid}");
    assert!(valid["message"].is_string(), "{valid}");
}

/// The answers of a connected editor are objects as well.
#[tokio::test]
async fn editor_play_and_the_editors_version_answer_with_fields() {
    use common::{MockBridge, Reply};
    let bridge = MockBridge::start(|command| match command["type"].as_str() {
        Some("get_version") => Reply::Ok(json!({"version_string": "4.8-stable (official)"})),
        Some("run_project") => Reply::Ok(json!({"running": true, "scene": "res://main.tscn"})),
        _ => Reply::Err("unknown".into()),
    })
    .await;
    let manager = editor_manager(&bridge);
    let version = object_of(&manager, "godot_get_version", json!({})).await;
    assert_eq!(version["source"], "editor", "{version}");
    assert_eq!(version["version_string"], "4.8-stable (official)");
    let play = object_of(
        &manager,
        "godot_run_project",
        json!({"breakpoints": ["res://a.gd:3"]}),
    )
    .await;
    assert_eq!(play["mode"], "editor", "{play}");
    assert_eq!(play["run_id"], "editor", "{play}");
    assert_eq!(play["scene"], "res://main.tscn", "{play}");
    assert!(
        play["notes"][0]
            .as_str()
            .is_some_and(|note| note.contains("breakpoints were not set")),
        "{play}"
    );
}

/// `running` answers "does anything run", also for a game this server started itself, and the
/// answer says nothing about what does not apply.
#[tokio::test]
async fn run_status_counts_managed_runs_and_leaves_empty_fields_out() {
    let project = common::runnable_project_dir();
    let tools = tempfile::tempdir().expect("tools dir");
    let alone = manager_in(project.path(), common::sleeping_godot(tools.path()));
    let idle = status_of(&alone).await;
    assert_eq!(idle["running"], false, "{idle}");
    assert_eq!(idle["editor_play"], false, "{idle}");
    assert_eq!(idle["editor"], "not connected", "{idle}");

    let id = start_fake_run(&alone, project.path()).await;
    let status = status_of(&alone).await;
    assert_eq!(status["running"], true, "{status}");
    assert_eq!(status["editor_play"], false, "{status}");
    let run = run_in(&status, &id);
    let fields = run.as_object().expect("a run is an object");
    let empty: Vec<&String> = fields
        .iter()
        .filter(|(_, value)| value.is_null())
        .map(|(name, _)| name)
        .collect();
    assert!(empty.is_empty(), "{empty:?}: {run}");

    for playing in [false, true] {
        let bridge = common::MockBridge::start(run_state_bridge(playing)).await;
        let status = status_of(&editor_manager(&bridge)).await;
        assert_eq!(status["running"], playing, "{status}");
        assert_eq!(status["editor_play"], playing, "{status}");
    }
    let bridge = common::MockBridge::start(run_state_bridge(false)).await;
    let both = Arc::new(
        ToolManager::new(
            BridgeClient::new(bridge.port),
            CliRunner::new(common::sleeping_godot(tools.path())),
        )
        .with_working_dir(project.path().to_path_buf()),
    );
    start_fake_run(&both, project.path()).await;
    let status = status_of(&both).await;
    assert_eq!(status["running"], true, "{status}");
    assert_eq!(status["editor_play"], false, "{status}");
}

/// A script run without trouble is not answered with a list of what did not happen.
#[tokio::test]
async fn run_script_leaves_empty_fields_out() {
    let project = project_dir();
    write_script(project.path(), "boom.gd", b"extends SceneTree\n");
    let tools = manager_in(project.path(), scripted_godot(project.path()));
    let answer = text(
        &call_with(
            &tools,
            json!({"script": "boom.gd", "project_path": project.path()}),
        )
        .await,
    );
    let body = run_script_body(&answer);
    let empty: Vec<&String> = body
        .as_object()
        .expect("an object")
        .iter()
        .filter(|(_, value)| value.is_null())
        .map(|(name, _)| name)
        .collect();
    assert!(empty.is_empty(), "{empty:?}: {body}");
    assert!(body["exit_code"].is_number(), "{body}");
}

/// A window without a size cannot be opened, so such a value is refused before anything is asked
/// or written, with an editor as without one.
#[tokio::test]
async fn a_window_size_below_the_engines_minimum_is_refused() {
    let project = project_dir();
    let file = project.path().join("project.godot");
    let before = std::fs::read_to_string(&file).expect("project.godot");
    let opened = project.path().to_string_lossy().into_owned();
    let bridge = common::MockBridge::start(move |command| {
        common::Reply::Ok(match command["type"].as_str() {
            Some("get_project_info") => json!({"project_dir": opened}),
            _ => json!({"value": 0}),
        })
    })
    .await;
    let alone = manager_in(project.path(), "unused".into());
    for manager in [&alone, &editor_manager(&bridge)] {
        for change in [
            json!({"key": "display/window/size/viewport_width", "value": -5}),
            json!({"key": "display/window/size/viewport_height", "value": 0}),
            json!({"key": "display/window/size/viewport_width.mobile", "value": "-5"}),
            json!({"key": "display/window/size/window_width_override", "value": -1.0}),
            json!({"key": "display/window/size/window_height_override", "value_text": " -1 "}),
        ] {
            let answer = Arc::clone(manager)
                .call_tool("godot_set_project_setting", change.clone())
                .await;
            assert!(answer.is_error, "{change}: {}", text(&answer));
            assert!(text(&answer).contains("at least"), "{}", text(&answer));
        }
    }
    assert!(
        bridge
            .received()
            .iter()
            .all(|command| command["type"] != "set_project_setting"),
        "{:?}",
        bridge.received()
    );
    assert_eq!(std::fs::read_to_string(&file).expect("unchanged"), before);
    // 0 turns an override off.
    let off = Arc::clone(&editor_manager(&bridge))
        .call_tool(
            "godot_set_project_setting",
            json!({"key": "display/window/size/window_width_override", "value": 0}),
        )
        .await;
    assert!(!off.is_error, "{}", text(&off));
}

/// Godot skips a folder that has its own project.godot, so a project made inside another one
/// disappears from it.
#[tokio::test]
async fn a_project_made_inside_another_one_is_reported() {
    let outer = project_dir();
    let inner = outer.path().join("tools/inner");
    let answer = script_answer(
        &call(
            "godot_create_project",
            json!({"project_path": inner, "name": "Inner"}),
        )
        .await,
    );
    let warning = answer["warning"].as_str().unwrap_or_default();
    let shown = godot_mcp::paths::shown_path(&outer.path().canonicalize().expect("outer"));
    assert!(warning.contains(&shown), "{answer}");

    let apart = tempfile::tempdir().expect("dir");
    let answer = script_answer(
        &call(
            "godot_create_project",
            json!({"project_path": apart.path().join("own"), "name": "Own"}),
        )
        .await,
    );
    assert!(answer.get("warning").is_none(), "{answer}");
}
