# Workspace Specifications Registry

**Version:** 1.9.5
**Status:** Active

## Overview

Local registry of specifications for this workspace.

## Domain Specifications

| File | Description | Status | Layer | Version |
| --- | --- | --- | --- | --- |
| [l1-mcp-server.md](specifications/l1-mcp-server.md) | What the server guarantees to an MCP client: framing, concurrency, cancellation, error contract and configuration. Open it before changing how requests are read, answered or configured. | Stable | concept | 1.9.0 |
| [l1-editor-bridge.md](specifications/l1-editor-bridge.md) | Guarantees of the server-to-editor channel: loopback, shared secret, one reply per command, undoable and scene-confined mutations. Open it before changing either side of the bridge. | Stable | concept | 1.6.0 |
| [l1-tool-catalog.md](specifications/l1-tool-catalog.md) | The tool set and the rules every tool follows: schema validation, live-first fallback, project resolution, write and launch safety. Open it before adding or changing a tool. | Stable | concept | 1.28.0 |
| [l1-distribution.md](specifications/l1-distribution.md) | What a release contains and the conditions for publishing one. Open it before changing versions, release notes, packaging or ignore rules. | Stable | concept | 1.4.0 |
| [l1-quality-assurance.md](specifications/l1-quality-assurance.md) | The checks every change must pass and which engine versions the editor code is proven against. Open it before changing the test strategy or CI gates. | Stable | concept | 1.2.0 |
| [l1-agent-feedback.md](specifications/l1-agent-feedback.md) | How an agent records what is missing, broken or misleading and gets it to the maintainers as copyable text or an approved issue submission. Open it before changing the feedback tools, their guidance or what a report may contain. | Stable | concept | 1.2.0 |
| [l1-release-lines.md](specifications/l1-release-lines.md) | Which Godot versions one build supports, how every change is proven on all of them and how a release is made from the default branch; the historical file name stands for the retired release lines. Open it before changing the supported range, the release model or what a change must do to work on every version. | Stable | concept | 2.0.1 |
| [l1-community-health.md](specifications/l1-community-health.md) | What the security policy and the contributor guide must say, for people and AI agents, and which changes must update them. Open it before editing either document or changing anything they describe. | Stable | concept | 1.2.0 |
| [l1-repository-stewardship.md](specifications/l1-repository-stewardship.md) | What an AI steward does with a repository's issues and pull requests on the maintainers' behalf, and where it stops. Open it before changing how issues or pull requests are handled, in this or any repository. | Stable | concept | 1.4.0 |
| [l1-runtime-observability.md](specifications/l1-runtime-observability.md) | How an agent observes and drives a running game and debugs a managed one: logs, live tree, input, pictures, breakpoints, and the rules that keep that safe. Open it before changing a running-game or debugger tool. | Stable | concept | 1.8.0 |
| [l1-controlled-time.md](specifications/l1-controlled-time.md) | How an agent holds a running game still and advances it by exact or conditional ticks, and what a held game serves or refuses. Open it before changing how game time is stepped or held. | Stable | concept | 1.1.3 |
| [l1-code-intelligence.md](specifications/l1-code-intelligence.md) | GDScript diagnostics and navigation answered by Godot's own language server. Open it before changing the code tools. | Stable | concept | 1.2.0 |
| [l1-content-authoring.md](specifications/l1-content-authoring.md) | Tools that change project content without overwriting or corrupting files: projects, scenes, resources, scripts, shaders, signals, settings, import parameters, InputMap actions, and file deletion and moves. Open it before changing an authoring tool. | Stable | concept | 1.15.0 |
| [l1-project-adapter.md](specifications/l1-project-adapter.md) | How a project registers its own state and commands for the running-game tools through one development-only adapter, and what the tools promise about them. Open it before changing the adapter contract or the tools that read and run it. | Stable | concept | 1.1.3 |
| [l1-project-export.md](specifications/l1-project-export.md) | How export presets are changed and a project is exported headless, where an export may write, and how a pack is checked. Open it before changing the export tools. | Stable | concept | 1.3.1 |
| [l2-rust-stdio-server.md](specifications/l2-rust-stdio-server.md) | How the Rust crate realizes the server core: session loop, configuration, error taxonomy. Open it when editing the entry point, session, protocol types or configuration code. | Stable | implementation | 1.9.0 |
| [l2-bridge-client-rust.md](specifications/l2-bridge-client-rust.md) | How the server keeps, multiplexes and recovers its editor connection. Open it when editing the bridge client or its timing. | Stable | implementation | 1.2.1 |
| [l2-godot-editor-addon.md](specifications/l2-godot-editor-addon.md) | How the GDScript addon implements the bridge, its handlers and export exclusion. Open it when editing anything in the addon. | Stable | implementation | 1.20.0 |
| [l2-tool-handlers.md](specifications/l2-tool-handlers.md) | How the Rust tool layer enforces the catalog rules, and the steps for adding a tool. Open it when editing tools, path checks or engine invocations. | Stable | implementation | 1.28.0 |
| [l2-ci-release-pipeline.md](specifications/l2-ci-release-pipeline.md) | Which workflow, script or manifest enforces each release rule. Open it when editing CI, release files or repository hygiene. | Stable | implementation | 1.6.1 |
| [l2-test-suite.md](specifications/l2-test-suite.md) | Map of the test files, shared helpers and opt-in editor tests. Open it to decide where a new test goes or how to run the editor tests. | Stable | implementation | 1.10.0 |
| [l2-agent-feedback-rust.md](specifications/l2-agent-feedback-rust.md) | How the Rust crate realizes the feedback channel: journal, scrubber, report and link, submission through the GitHub client, guidance and settings. Open it when editing the feedback tools or the code they call. | Stable | implementation | 1.2.0 |
| [l2-release-branches.md](specifications/l2-release-branches.md) | How the supported range, the version string, CI on every Godot build, the release workflow and the release skill realize one build for every Godot version; the file name is historical. Open it when changing the range, CI versions or the release procedure. | Stable | implementation | 2.0.1 |
| [l2-community-health-files.md](specifications/l2-community-health-files.md) | How SECURITY.md, CONTRIBUTING.md, their links and the reporting setting realize the community health concept on GitHub. Open it when editing either file or the links to them. | Stable | implementation | 1.2.0 |
| [l2-repo-steward-skill.md](specifications/l2-repo-steward-skill.md) | How the portable repo-steward skill is laid out: files, profile, labels, run procedure, messages and markers, run report and setup. Open it when editing the skill's structure or installing it in another repository. | Stable | implementation | 1.6.0 |
| [l2-repo-steward-procedures.md](specifications/l2-repo-steward-procedures.md) | How the steward handles pull requests, planning ecosystems, the board, release readiness and the unattended workflows. Open it when editing those scripts, references or workflow templates. | Stable | implementation | 1.1.2 |
| [l2-repo-steward-godot-mcp.md](specifications/l2-repo-steward-godot-mcp.md) | How the steward is installed and configured in this repository, including routing and the readiness notice for one build. Open it when changing the steward's settings or files here. | Stable | implementation | 1.1.4 |
| [l2-game-runtime.md](specifications/l2-game-runtime.md) | How managed runs, the debugger session, the in-game component and the editor Play relay realize runtime observability. Open it when editing `src/godot/`, `src/tools/game.rs` or the addon's runtime files. | Stable | implementation | 1.19.0 |
| [l2-held-stepping.md](specifications/l2-held-stepping.md) | How the runtime holds a game at the start of a physics tick, serves the debugger channel from the hold, and runs exact held steps. Open it when editing the hold loop, the held mode of the physics, input or capture operations, or a held launch. | Stable | implementation | 1.3.1 |
| [l2-lsp-client.md](specifications/l2-lsp-client.md) | How the Rust client finds or starts Godot's language server, frames messages and matches document URIs. Open it when editing `src/lsp/` or `src/tools/code.rs`. | Stable | implementation | 1.5.0 |
| [l2-project-adapter.md](specifications/l2-project-adapter.md) | How the in-game component loads the adapter and answers its state and commands, and how the server offers them as tools. Open it when editing the registry, the adapter loader or `godot_game_state` and `godot_game_command`. | Stable | implementation | 1.1.3 |
| [l2-content-authoring-tools.md](specifications/l2-content-authoring-tools.md) | Where each invariant of content authoring (CA-1 to CA-21) is kept in the Rust crate and the editor addon, and which test proves it. Open it when changing an authoring tool, to see what it must keep. | Stable | implementation | 1.9.0 |
| [l2-project-export-tools.md](specifications/l2-project-export-tools.md) | Where each invariant of project export (EX-1 to EX-9) is kept and which test proves it. Open it when changing the export tools. | Stable | implementation | 1.4.0 |
<!-- Add your specifications here -->
<!-- Description: what the specification is for and when to open it, in two sentences at most; no change history (that goes in the specification's Document History). -->

## Meta Information

- **Maintainer**: Core Team
- **Last Updated**: 2026-12-23
