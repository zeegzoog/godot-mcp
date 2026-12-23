# Content Authoring Tools (Realization)

**Version:** 1.9.0
**Status:** Stable
**Layer:** implementation
**Implements:** l1-content-authoring.md

## Overview

Where each invariant of the content authoring concept is kept: which file in the Rust crate and which command in the editor addon, and which test fails when the guard is removed. The mechanisms themselves are described once, in the sections of the two realization specifications this one points to.

## Related Specifications

- [l1-content-authoring.md](l1-content-authoring.md) - Parent concept: CA-1 to CA-21.
- [l2-tool-handlers.md](l2-tool-handlers.md) - The host side: script tools (§5.4), authoring fallbacks (§5.5), project creation (§5.6), shaders (§5.8), import parameters (§5.9), InputMap and deletion (§5.10).
- [l2-godot-editor-addon.md](l2-godot-editor-addon.md) - The editor side: handler notes (§5.2), script commands (§5.3), shader, import and file commands (§5.4).
- [l1-tool-catalog.md](l1-tool-catalog.md) - TL-4 (confined, non-destructive writes) and TL-5 (no injection), which several rows rely on.

## 1. Motivation

The authoring tools are realized by two specifications written for other concepts (the Rust tool layer and the editor addon), and the concept's invariants are spread over both. A change to an authoring tool needs the list of what it must keep and where each guard lives; this table is that list, so no invariant depends on someone remembering which section holds it.

## 2. Constraints & Assumptions

- This specification adds no behaviour and repeats none: a row names a place and a test, never the rule's text.
- A test name is a function in `tests/tools_test.rs` (host side, no engine) or `tests/editor_e2e_test.rs` (a real editor, ignored by default) unless the row says otherwise.

## 4. Invariant Compliance

| L1 Invariant | Where it is kept | Test |
| --- | --- | --- |
| CA-1 No unrequested replacement | `create_new_file` (`create_new(true)`) in `src/tools/authoring.rs` for scenes, resources and `project.godot`; the editor's `create_scene` and `create_resource` refuse an existing file; shaders replace only with `overwrite` (§5.8 of the tool handlers) | `create_resource_without_an_editor_never_replaces_a_file`; `authoring_tools_create_what_they_should_and_refuse_the_rest` |
| CA-2 One undoable action | `attach_script` and `connect_signal` in `bridge_server.gd` and `disconnect_signal` in `editor/node_ops.gd` record one `EditorUndoRedoManager` action each | `scene_and_property_tools_behave`; `undo_and_resource_refresh_behave`; `disconnecting_a_signal_is_undone_with_its_bound_values` |
| CA-3 Caller text is data | `is_setting_key` and the escaped single-line value in `src/tools/authoring.rs`; fixed script templates; the fragments of an edit are matched and inserted as text (§5.4, §5.5); `text_builds_no_object` in `core/property_values.gd`, with equal copies in the running game and the headless settings script | `project_setting_without_an_editor_cannot_add_lines_to_project_godot`; `a_setting_key_with_a_dot_segment_is_refused_and_the_settings_answer_matches_the_editors`; `game_set_and_call_build_no_object_from_text` |
| CA-4 A setting keeps its type | `CliRunner::setting_type` and the conversion in `src/tools/authoring.rs` (§5.5), objects, arrays, `value_text`, `remove` and `replace_type` included; `_coerce_setting` and the same inputs in `bridge_server.gd`; the wait for a launched editor and the older-addon answer in `src/tools/authoring.rs` and `src/tools/editor.rs` | `project_setting_without_an_editor_stores_the_engine_type`; `project_setting_without_an_editor_refuses_a_value_of_another_type`; `project_settings_convert_the_same_text_forms_as_the_file_fallback`; `project_setting_without_an_editor_stores_arrays_and_objects_with_the_real_engine`; `project_setting_without_an_editor_reads_value_text_with_the_real_engine`; `project_settings_take_a_value_text_and_remove_like_the_file_fallback`; `project_setting_waits_for_a_launched_editor_that_is_still_connecting`; `project_setting_refuses_to_write_under_a_launched_editor_that_does_not_connect`; `removing_a_setting_through_an_addon_without_remove_asks_to_update_it`; `project_setting_without_an_editor_removes_a_feature_override`; `a_setting_that_would_become_another_number_is_refused_with_and_without_an_editor`; `a_window_size_below_the_engines_minimum_is_refused` |
| CA-5 A link is checked first | The checks of `connect_signal` in `bridge_server.gd`, before the connection is made; `disconnect_signal` in `editor/node_ops.gd`, which looks for the scene that brings a connection | `authoring_tools_create_what_they_should_and_refuse_the_rest`; `a_signal_is_not_connected_to_a_method_that_cannot_take_its_arguments`; `a_script_that_does_not_fit_the_node_is_refused`; `attach_script_without_an_editor_refuses_a_script_that_does_not_fit_the_node` |
| CA-6 Paths stay inside the project | `resolve_in_project` and the extension checks of each tool; `create_dir_all` for the folders of a new file (§5.5); `to_res_path` in the editor | `authoring_tools_create_what_they_should_and_refuse_the_rest` |
| CA-7 Reading returns the editor's text | §5.4 of the tool handlers; `read_script` in `editor/script_ops.gd` (§5.3 of the addon); the shared version label | `read_script_without_an_editor_reads_the_file_and_labels_it`; `read_script_answers_from_the_file_or_from_unsaved_editor_text`; `the_script_label_matches_its_published_vectors` |
| CA-8 One match, the right version | The shared matching rules of §5.4; `edit_script` in `editor/script_ops.gd` | `edit_script_refuses_what_it_should_and_leaves_the_file_alone`; `edit_script_accepts_the_current_label_and_treats_text_as_data` |
| CA-9 Unsaved typing is never overwritten | The pairing rule of `edit_script` (§5.3 of the addon); the answer's `editor_consulted` in the file fallback | `edit_script_replaces_one_fragment_and_never_overwrites_typing`; `edit_script_asks_the_editor_first_and_does_not_hide_its_refusals` |
| CA-10 One undo step, never half a file | One action in the editor; in the file fallback a temporary file created exclusively and renamed over the script (§5.4) | `edit_script_leaves_the_script_unchanged_when_it_cannot_be_replaced`; `edit_script_never_follows_a_planted_link` |
| CA-11 Same input, same answer | `CliRunner::class_kind` and the settings conversion in the fallbacks (§5.5), equal to the editor's checks; `src/tools/scene_text.rs` and the class-cache lookup of `godot_create_scene` and `godot_create_resource` (§5.5); `editor/resource_ops.gd` | `a_setting_key_with_a_dot_segment_is_refused_and_the_settings_answer_matches_the_editors`; `project_settings_convert_the_same_text_forms_as_the_file_fallback`; `create_scene_without_an_editor_makes_a_root_of_a_global_class`; `create_scene_without_an_editor_refuses_a_global_class_that_is_no_node`; `attach_script_without_an_editor_changes_the_scene_text`; `attach_script_with_a_scene_path_opens_that_scene_in_the_editor`; `scene_scripts_written_without_an_editor_load_in_godot`; `replacing_an_attached_script_without_an_editor_keeps_the_scene_whole` |
| CA-12 Project creation | `create_project` in `src/tools/authoring.rs` (§5.6) | `creates_project_without_engine_and_preserves_existing_work`; `project_creation_validates_before_creating_directories`; `a_project_made_inside_another_one_is_reported` |
| CA-14 Shaders | `src/tools/shaders.rs` (§5.8); `editor/shader_ops.gd` (§5.4 of the addon) | `shader_tools_refuse_what_they_should_with_a_fix`; `edit_shader_without_an_editor_replaces_one_fragment`; `shader_commands_keep_the_shader_editor_in_step` |
| CA-15 Import parameters | `src/tools/import_params.rs` (§5.9); `editor/import_ops.gd`, shared with the headless path; `src/tools/import_params/batch.rs` (many files, one reimport) | `import_params_go_through_the_editor_that_has_the_project_and_name_dropped_options`; `import_params_are_read_set_copied_and_reimported_headless` (`tests/export_e2e_test.rs`); `a_pattern_changes_every_matched_texture_in_one_run_and_one_import`; `a_batch_that_changes_nothing_is_not_imported`; `a_batch_is_refused_whole_before_anything_is_written`; `a_batch_through_the_editor_changes_each_file_then_reimports_them_together`; `a_pattern_changes_the_import_parameters_of_many_files_with_one_import` (`tests/export_e2e_test.rs`); `a_pattern_changes_import_params_of_many_files_through_the_editor` (`tests/editor_e2e_test.rs`); `patterns_match_names_and_any_number_of_folders`, `many_double_stars_do_not_backtrack_without_end` (`src/tools/import_params/batch.rs`); `an_importer_the_editor_does_not_have_leaves_the_file_as_it_was`; `an_importer_a_headless_godot_does_not_have_leaves_the_files_as_they_were` |
| CA-16 InputMap actions | `src/tools/input_map.rs` (§5.10); `get_input_map` and `edit_input_action` in `bridge_server.gd` | `input_action_edits_are_checked_first_and_never_write_project_godot`; `input_actions_are_edited_saved_and_undone_through_the_editor` |
| CA-17 Deleting | `src/tools/files.rs`, `src/tools/reference_kind.rs` (§5.10); `editor/file_ops.gd` and its classifier; `editor/shader_ops.gd` (unsaved shader typing) | `files_are_deleted_on_disk_with_their_companions_unless_still_referenced`; `a_file_only_written_by_a_generator_script_is_deleted_without_force`; `files_are_deleted_through_the_editor_with_companions_and_tabs`; `the_addon_classifies_script_references_like_the_server`; `moves_and_deletes_respect_the_shader_editor_and_stay_in_the_project`; `deleting_an_open_shader_closes_its_tab`; `a_script_whose_class_other_scripts_name_is_not_deleted_without_force` |
| CA-18 Created classes are known to runs | `src/godot/class_cache.rs` (`register`, `unregistered`), called from `godot_create_script` in `src/tools.rs`, from the edit fallback in `src/tools/scripts.rs` and from the syntax check in `src/tools/headless.rs` (§5.4) | `create_and_edit_without_an_editor_keep_the_class_cache_up_to_date`; `validate_script_fails_a_script_that_uses_an_unregistered_class`; `a_class_created_without_the_editor_is_known_to_the_next_run`; the unit tests of `class_cache.rs`; `a_script_is_not_written_with_the_class_name_of_another_script`; `a_script_is_not_written_for_a_base_class_nobody_has` |
| CA-19 Saved resources | `src/tools/resource_props.rs`; `set_resource_properties` in `bridge_server.gd` (one `EditorUndoRedoManager` action over the loaded copy, saved again on undo and redo); the conversion in `core/property_values.gd`, shared with the headless run of `CliRunner::set_resource_properties` in `src/cli_runner.rs`, which reads the request from a JSON file named after `--` and writes the uids back as after `godot_run_script` | `set_resource_properties_refuses_before_starting_godot`; `resource_file_properties_are_set_saved_and_undone_through_the_editor` (`tests/editor_e2e_test.rs`); `set_resource_properties_without_an_editor_keeps_uids_and_unset_uniforms_out` (`tests/runtime_e2e_test.rs`) |
| CA-20 Moving keeps references | `src/tools/file_move.rs` (§5.16); `move_files_check` and `move_files_apply` in `bridge_server.gd` and `editor/file_ops.gd`; `editor/shader_ops.gd` (the shader tab check and follow); `file_name_problem` and `move_name_problem` in `src/paths.rs`, and the same rule in `move_files_check` | `files_and_folders_are_moved_on_disk_with_their_references_rewritten`; `files_and_folders_are_moved_through_the_editor_with_references_and_tabs`; `moves_and_deletes_respect_the_shader_editor_and_stay_in_the_project`; `file_names_follow_godots_rule_and_refuse_control_characters`; `a_move_checks_only_the_names_it_changes`; `a_destination_name_godot_cannot_store_is_refused`; `the_editor_refuses_the_destination_names_the_server_refuses` |
| CA-21 Honest creation | The headless path of `godot_create_resource` in `src/tools/authoring.rs`, the load check and the virtual classes in `src/cli_runner.rs` (§5.5); `editor/resource_ops.gd` | `create_resource_without_an_editor_never_replaces_a_file`; `create_resource_without_an_editor_removes_a_file_godot_cannot_load`; `created_resource_without_an_editor_loads_and_takes_properties`, `a_script_class_resource_without_an_editor_is_not_run_but_loads` (`tests/runtime_e2e_test.rs`); `create_resource_without_an_editor_writes_a_script_class_from_the_cache`; `a_resource_of_a_script_class_is_created_without_running_the_script` (`tests/editor_e2e_test.rs`) |

## 7. Drawbacks & Alternatives

- **Moving the authoring sections out of the tool handlers into this specification**: it would put each rule beside its row, but the section numbers (§5.4 to §5.10) are cited by other specifications, and the tool handlers also hold the rules every tool shares. Rejected; the rows point into the sections instead.

## Canonical References

| Alias | Path | Purpose |
| --- | --- | --- |
| `[AUTHORING]` | `src/tools/authoring.rs` | Scene, resource, setting and project tools and their fallbacks |
| `[SCRIPTS]` | `src/tools/scripts.rs` | Script read and edit tools |
| `[SHADERS]` | `src/tools/shaders.rs` | Shader tools |
| `[IMPORT]` | `src/tools/import_params.rs` | Import parameter tools |
| `[INPUT]` | `src/tools/input_map.rs` | InputMap tools |
| `[FILES]` | `src/tools/files.rs` | File deletion |
| `[FILE-MOVE]` | `src/tools/file_move.rs` | Moving and renaming files |
| `[HOST-TESTS]` | `tests/tools_test.rs` | Host-side tests of the rows above |
| `[E2E]` | `tests/editor_e2e_test.rs` | Real-editor tests of the rows above |

## Document History

| Version | Date | Author | Description |
| --- | --- | --- | --- |
| 1.0.0 | 2026-11-05 | Agent (magic.spec) | Created: `l1-content-authoring.md` had no implementation specification of its own, so a change to it reached nothing downstream. The table names, for each of CA-1 to CA-17, the file and the test that keep it; the mechanisms stay in the tool handlers and the addon. |
| 1.1.0 | 2026-11-09 | Agent (magic.spec) | [ADDED] The row of CA-18. Source: pull requests 130 and 131. Stable → RFC → Stable after Post-Update Review. |
| 1.2.0 | 2026-11-19 | Agent (magic.spec) | [ADDED] The row of CA-19. Source: pull request 158. Stable → RFC → Stable after Post-Update Review. |
| 1.3.0 | 2026-11-27 | Agent (magic.spec) | [ADDED] The rows of CA-20 and CA-21. [MODIFIED] The row of CA-4 (the new setting inputs). Source: pull requests 149, 152, 157 and 178. Stable → RFC → Stable after Post-Update Review. |
| 1.4.0 | 2026-11-27 | Agent (magic.spec) | [MODIFIED] The CA-17 and CA-20 rows: the shader tab guard and its test. Source: pull request 203. Stable → RFC → Stable after Post-Update Review. |
| 1.5.0 | 2026-11-27 | Agent (magic.spec) | [MODIFIED] The CA-17 row names the test of a deleted shader's tab. Source: pull request 206. Stable → RFC → Stable after Post-Update Review. |
| 1.6.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] The rows of CA-3, CA-4, CA-11, CA-15 and CA-20: where the new checks live and which tests prove them. Source: pull requests 208, 212, 214 and 228. Stable → RFC → Stable after Post-Update Review. |
| 1.7.0 | 2026-12-11 | Agent (magic.spec) | [MODIFIED] The CA-15 row: the tests that prove the bounded pattern matcher. Source: pull request 219. Stable → RFC → Stable after Post-Update Review. |
| 1.8.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] The tests of CA-4, CA-5, CA-11, CA-12, CA-15, CA-17 and CA-18. Source: the simulation QA of 2026-12-22. Stable → RFC → Stable after Post-Update Review. |
| 1.9.0 | 2026-12-23 | Agent (magic.spec) | [MODIFIED] The rows of CA-2, CA-5, CA-11 and CA-21. Source: the maintainer's decisions of 2026-12-23. Stable → RFC → Stable after Post-Update Review. |
