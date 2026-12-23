use godot_mcp::protocol::{JsonRpcResponse, ToolResult};
use godot_mcp::tools::ToolManager;
use godot_mcp::validation::{validate_arguments, whole_floats_to_integers};
use serde_json::{Value, json};

#[test]
fn test_jsonrpc_success_response() {
    let resp = JsonRpcResponse::success(json!(1), json!({"status": "ok"}));
    let serialized = serde_json::to_string(&resp).expect("Serialization failed");

    assert!(serialized.contains("\"jsonrpc\":\"2.0\""));
    assert!(serialized.contains("\"id\":1"));
    assert!(serialized.contains("\"status\":\"ok\""));
}

#[test]
fn test_jsonrpc_error_response() {
    let resp = JsonRpcResponse::error(json!("req-123"), -32601, "Method not found");
    let serialized = serde_json::to_string(&resp).expect("Serialization failed");

    assert!(serialized.contains("\"code\":-32601"));
    assert!(serialized.contains("Method not found"));
}

#[test]
fn test_tool_definitions() {
    let tools = ToolManager::list_tools();
    assert!(!tools.is_empty());

    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(tool_names.contains(&"godot_get_version"));
    assert!(tool_names.contains(&"godot_get_scene_tree"));
    assert!(tool_names.contains(&"godot_add_node"));
    assert!(tool_names.contains(&"godot_remove_node"));
    assert!(tool_names.contains(&"godot_capture_viewport"));
    assert!(tool_names.contains(&"godot_create_script"));
    assert!(tool_names.contains(&"godot_validate_script"));
    assert!(tool_names.contains(&"godot_run_script"));
    assert!(tool_names.contains(&"godot_stop_project"));
    assert!(tool_names.contains(&"godot_get_run_status"));
    assert!(tool_names.contains(&"godot_get_open_scenes"));
    assert!(tool_names.contains(&"godot_resave_resources"));
    assert!(tool_names.contains(&"godot_read_script"));
    assert!(tool_names.contains(&"godot_edit_script"));
    for shader_tool in [
        "godot_create_shader",
        "godot_read_shader",
        "godot_edit_shader",
        "godot_validate_shader",
    ] {
        assert!(tool_names.contains(&shader_tool), "{shader_tool} is listed");
    }

    // Verify all input schemas are valid JSON objects
    for tool in tools {
        assert!(tool.input_schema.is_object());
        assert_eq!(tool.input_schema["type"], "object");
    }
}

#[test]
fn test_tool_result_helpers() {
    let text_res = ToolResult::text("Sample output");
    assert!(!text_res.is_error);
    assert_eq!(text_res.content.len(), 1);

    let err_res = ToolResult::error("Sample error", &["Recovery suggestion 1"]);
    assert!(err_res.is_error);
    assert_eq!(err_res.content.len(), 1);
}

#[test]
fn an_error_with_a_code_gives_it_in_structured_content_and_keeps_its_text() {
    let plain = ToolResult::error("Node not found", &["Look it up"]);
    let plain_json = serde_json::to_value(&plain).expect("serialize");
    assert!(
        plain_json.get("structuredContent").is_none(),
        "{plain_json}"
    );

    let coded = ToolResult::error("Node not found", &["Look it up"]).with_error_code(
        "NOT_FOUND",
        "Node not found",
        Some(serde_json::json!({"data": {"path": "X"}})),
    );
    assert_eq!(coded.error_code(), Some("NOT_FOUND"));
    let coded_json = serde_json::to_value(&coded).expect("serialize");
    assert_eq!(coded_json["content"], plain_json["content"]);
    assert_eq!(coded_json["isError"], true);
    assert_eq!(
        coded_json["structuredContent"],
        serde_json::json!({"error": {"code": "NOT_FOUND", "message": "Node not found", "data": {"path": "X"}}})
    );
}

fn schema_of(name: &str) -> serde_json::Value {
    ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == name)
        .unwrap_or_else(|| panic!("tool {name} not in the catalog"))
        .input_schema
}

/// Every tool refuses a key its schema does not declare, and says so in the schema.
#[test]
fn every_schema_is_closed_to_undeclared_keys() {
    for tool in ToolManager::list_tools() {
        assert_eq!(
            tool.input_schema.get("additionalProperties"),
            Some(&serde_json::json!(false)),
            "{} accepts undeclared keys",
            tool.name
        );
    }
}

/// The names MCP recommends since revision 2025-11-25: 1 to 128 of `A-Z a-z 0-9 _ - .`, unique.
#[test]
fn tool_names_are_short_plain_and_unique() {
    let mut seen = std::collections::HashSet::new();
    for tool in ToolManager::list_tools() {
        assert!(
            (1..=128).contains(&tool.name.len())
                && tool
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')),
            "{}",
            tool.name
        );
        assert!(
            seen.insert(tool.name.clone()),
            "{} is listed twice",
            tool.name
        );
    }
}

/// A value `schema` accepts, with the required keys only.
fn sample(schema: &Value) -> Value {
    if let Some(first) = schema["enum"].get(0) {
        return first.clone();
    }
    match schema["type"].as_str() {
        Some("object") => schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| (name.to_string(), sample(&schema["properties"][name])))
            .collect(),
        Some("array") => {
            let count = schema["minItems"].as_u64().unwrap_or(1);
            (0..count).map(|_| sample(&schema["items"])).collect()
        }
        Some("integer" | "number") => schema.get("minimum").cloned().unwrap_or(json!(1)),
        Some("boolean") => json!(true),
        _ => json!("x"),
    }
}

/// Every object with declared keys inside `schema`: its place, and a value of `schema` that is
/// fine but for one key nobody declares in that object.
fn misspelled(schema: &Value) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        let inner = match property.get("items") {
            Some(items) => objects_in(items)
                .into_iter()
                .map(|(place, value)| (format!("{name}[0]{place}"), json!([value])))
                .collect(),
            None => objects_in(property)
                .into_iter()
                .map(|(place, value)| (format!("{name}{place}"), value))
                .collect::<Vec<_>>(),
        };
        for (place, value) in inner {
            let mut whole = sample(schema);
            whole[name] = value;
            found.push((place, whole));
        }
    }
    found
}

fn objects_in(schema: &Value) -> Vec<(String, Value)> {
    if schema["properties"].as_object().is_none() {
        return Vec::new();
    }
    let mut own = sample(schema);
    own["no_such_key"] = json!(1);
    let mut found = vec![(String::new(), own)];
    found.extend(
        misspelled(schema)
            .into_iter()
            .map(|(place, value)| (format!(".{place}"), value)),
    );
    found
}

/// A misspelled key inside an object, such as an input event or a scenario step, is refused as
/// one at the top is: dropped without a word, it would leave an agent believing in an input or a
/// check that never ran.
#[test]
fn every_nested_object_refuses_an_undeclared_key() {
    let mut places = Vec::new();
    for tool in ToolManager::list_tools() {
        for (place, arguments) in misspelled(&tool.input_schema) {
            let refused = validate_arguments(&tool.input_schema, &arguments)
                .expect_err(&format!("{} {place}: {arguments}", tool.name));
            assert!(
                refused.contains(&format!("Unknown key 'no_such_key' in {place};")),
                "{} {place}: {refused}",
                tool.name
            );
            places.push(format!("{} {place}", tool.name));
        }
    }
    for known in [
        "godot_run_project movie",
        "godot_edit_input_action add_events[0]",
        "godot_edit_input_action remove_events[0]",
        "godot_move_file moves[0]",
        "godot_game_input steps[0]",
        "godot_game_physics until",
        "godot_game_scenario nodes[0]",
        "godot_game_scenario steps[0]",
        "godot_game_scenario steps[0].actions[0]",
        "godot_game_scenario steps[0].pointers[0]",
        "godot_game_probe grid",
        "godot_game_probe rays[0]",
        "godot_game_screenshot roi",
        "godot_review_assets environment.light",
    ] {
        assert!(places.iter().any(|place| place == known), "{known}");
    }
}

/// The places of all integers in `schema`, each with a value that holds only that integer,
/// written as the float 3.0.
fn integers_as_floats(schema: &Value) -> Vec<(String, Value)> {
    if schema["type"] == "integer" {
        return vec![(String::new(), json!(3.0))];
    }
    let mut found: Vec<(String, Value)> = Vec::new();
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        found.extend(
            integers_as_floats(property)
                .into_iter()
                .map(|(place, value)| (format!("/{name}{place}"), json!({ name: value }))),
        );
    }
    if let Some(items) = schema.get("items") {
        found.extend(
            integers_as_floats(items)
                .into_iter()
                .map(|(place, value)| (format!("/0{place}"), json!([value]))),
        );
    }
    found
}

/// Some clients write every number as a float. Each integer parameter of each tool reaches the
/// tool as an integer all the same, so none reads it as missing.
#[test]
fn every_integer_parameter_takes_a_whole_float() {
    let mut checked = 0;
    for tool in ToolManager::list_tools() {
        for (place, mut arguments) in integers_as_floats(&tool.input_schema) {
            whole_floats_to_integers(&tool.input_schema, &mut arguments);
            assert_eq!(
                arguments.pointer(&place),
                Some(&json!(3)),
                "{} {place}",
                tool.name
            );
            checked += 1;
        }
    }
    assert!(checked >= 50, "only {checked} integers were found");
}

/// TL-1: ranges the tool documents are in its schema, and object parameters describe their fields.
#[test]
fn schemas_carry_the_documented_ranges_and_describe_object_fields() {
    let complete = schema_of("godot_code_complete");
    assert_eq!(complete["properties"]["line"]["minimum"], 1);
    assert_eq!(complete["properties"]["character"]["minimum"], 1);
    assert_eq!(
        schema_of("godot_code_definition")["properties"]["line"]["minimum"],
        1
    );
    assert_eq!(
        schema_of("godot_code_references")["properties"]["character"]["minimum"],
        1
    );

    let shot = schema_of("godot_game_screenshot");
    assert_eq!(shot["properties"]["tolerance"]["minimum"], 0);
    assert_eq!(shot["properties"]["tolerance"]["maximum"], 255);
    assert_eq!(shot["properties"]["frames"]["maximum"], 8);
    for field in ["x", "y", "w", "h"] {
        assert_eq!(
            shot["properties"]["roi"]["properties"][field]["type"], "integer",
            "roi.{field}"
        );
    }
    let roi = shot["properties"]["roi"]["description"]
        .as_str()
        .unwrap_or("");
    assert!(
        roi.contains("baseline") && roi.contains("does not crop"),
        "roi is the comparison region and requires a baseline: {roi}"
    );
    let resave = schema_of("godot_resave_resources");
    assert!(
        resave["properties"]["wait"]["description"]
            .as_str()
            .unwrap_or("")
            .contains("imported")
    );
    let resave_text = ToolManager::list_tools()
        .into_iter()
        .find(|tool| tool.name == "godot_resave_resources")
        .expect("resave")
        .description;
    assert!(resave_text.contains("not_scanned"), "{resave_text}");
    assert!(resave_text.contains("--import"), "{resave_text}");

    let physics = schema_of("godot_game_physics");
    assert_eq!(physics["properties"]["ticks"]["minimum"], 1);
    assert_eq!(physics["properties"]["max"]["maximum"], 3600);
    let until = &physics["properties"]["until"]["properties"];
    for field in ["node", "property", "op", "value"] {
        assert!(until.get(field).is_some(), "until.{field}");
    }
    assert!(
        until["op"]["enum"]
            .as_array()
            .is_some_and(|ops| ops.len() >= 6)
    );

    let input = schema_of("godot_game_input");
    assert_eq!(input["properties"]["hold_ticks"]["maximum"], 600);
    let step = &input["properties"]["steps"]["items"];
    let kinds: Vec<&str> = step["properties"]["type"]["enum"]
        .as_array()
        .expect("step types are listed")
        .iter()
        .filter_map(|kind| kind.as_str())
        .collect();
    for kind in [
        "key",
        "click_node",
        "swipe",
        "wait",
        "time_scale",
        "joy_axis",
    ] {
        assert!(kinds.contains(&kind), "step type {kind} in {kinds:?}");
    }
    assert_eq!(step["required"], serde_json::json!(["type"]));
}

#[test]
fn create_script_takes_script_path_like_the_other_script_tools() {
    let schema = schema_of("godot_create_script");
    assert!(schema["properties"].get("script_path").is_some());
    assert!(schema["properties"].get("file_path").is_some());
    assert!(
        schema
            .get("required")
            .is_none_or(|required| required.as_array().is_some_and(|r| r.is_empty())),
        "neither name may be required alone: {schema}"
    );
}

/// Every client receives the whole tool list at the start of each session, so its size is a
/// cost paid in every conversation. Long explanations belong in docs/; raise this budget only
/// for a new tool or parameter, not for longer prose.
const TOOL_LIST_BUDGET_BYTES: usize = 97_000;

#[test]
fn the_tool_list_stays_within_its_size_budget() {
    let tools = ToolManager::list_tools();
    let bytes = serde_json::to_string(&json!({ "tools": tools }))
        .expect("tool list serializes")
        .len();
    assert!(
        bytes <= TOOL_LIST_BUDGET_BYTES,
        "tools/list is {bytes} bytes, over the {TOOL_LIST_BUDGET_BYTES} byte budget: \
         shorten descriptions and move detail to docs/"
    );
}

/// A parameter without a description is a guess for the caller. `run_id` and `project_path` mean
/// the same in every tool and are explained where they matter.
#[test]
fn every_parameter_says_what_it_takes() {
    let mut silent = Vec::new();
    for tool in ToolManager::list_tools() {
        let schema = serde_json::to_value(&tool).expect("tool");
        for (name, property) in schema["inputSchema"]["properties"]
            .as_object()
            .expect("properties")
        {
            let described = property["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty());
            if !described && name != "run_id" && name != "project_path" {
                silent.push(format!("{} {name}", tool.name));
            }
        }
    }
    assert!(silent.is_empty(), "{silent:#?}");
}
