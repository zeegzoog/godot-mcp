use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches, Parser};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// The port of a server started outside any project, and the extra port an addon without a
/// configured port also listens on while it is free, for setups made before ports were derived.
pub const LEGACY_DEBUG_PORT: u16 = 9333;

#[derive(Parser, Debug, Clone)]
#[command(
    name = "godot-mcp",
    about = "High-performance Model Context Protocol (MCP) server for the Godot Game Engine",
    version
)]
pub struct Config {
    /// Path to the primary Godot executable
    #[arg(long, env = "GODOT_PATH", value_parser = parse_path)]
    pub godot_path: Option<PathBuf>,

    /// Path to the Godot console wrapper executable. The server does not use it yet; the
    /// editor end-to-end tests read it to show editor logs on Windows.
    #[arg(long, env = "GODOT_CONSOLE_PATH", value_parser = parse_path)]
    pub godot_console_path: Option<PathBuf>,

    /// WebSocket port for Godot Editor bridge communication. When unset, derived from the path
    /// of the project the server was started in, as the editor addon does; 9333 outside a project
    #[arg(id = "debug_port", long = "debug-port", env = "GODOT_DEBUG_PORT", value_parser = parse_port)]
    port_setting: Option<PortSetting>,

    /// The port the server dials. Set by `load` (or `resolve_bridge_port`).
    #[arg(skip = LEGACY_DEBUG_PORT)]
    pub debug_port: u16,

    /// Agent feedback channel: `off`, `draft` (notes and drafts only) or `full` (adds
    /// submission after the human's approval)
    #[arg(long = "feedback", env = "GODOT_MCP_FEEDBACK", default_value = "full", value_parser = parse_feedback_mode)]
    pub feedback: FeedbackMode,

    /// Path of the GitHub command-line client used to submit feedback reports; `gh` on `PATH`
    /// when unset
    #[arg(long = "gh-path", env = "GODOT_MCP_GH_PATH", value_parser = parse_path)]
    pub gh_path: Option<PathBuf>,

    /// A folder outside the project that Movie Maker recordings (`godot_run_project` `movie`) may
    /// be written to. A relative path starts at the folder the server was started in.
    /// Without it, recordings stay inside the project
    #[arg(long = "movie-dir", env = "GODOT_MCP_MOVIE_DIR", value_parser = parse_path)]
    pub movie_dir: Option<PathBuf>,

    /// More Godot editor executables a call may choose with `godot_export_project` `godot_path`,
    /// separated as `PATH` is (`:` on macOS and Linux, `;` on Windows). A call may choose only
    /// these and `GODOT_PATH`
    #[arg(long = "godot-paths", env = "GODOT_MCP_GODOT_PATHS", value_parser = parse_path)]
    pub godot_paths: Option<PathBuf>,

    /// Where `debug_port` came from. Empty until `load`; tests that parse arguments directly
    /// leave it empty.
    #[arg(skip)]
    bridge_port_origin: String,
}

/// How much of the agent feedback channel the human allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeedbackMode {
    /// No feedback tools and no guidance.
    Off,
    /// Notes and drafts; the agent can never publish.
    Draft,
    /// Adds submission, which the human still has to approve.
    #[default]
    Full,
}

impl FeedbackMode {
    /// Reads a mode name in any case; `None` for anything else.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "draft" => Some(Self::Draft),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Draft => "draft",
            Self::Full => "full",
        }
    }

    /// Whether the note and draft tools exist.
    pub fn enabled(self) -> bool {
        self != Self::Off
    }

    /// Whether the submit tool exists.
    pub fn submits(self) -> bool {
        self == Self::Full
    }
}

/// An empty value means "not set" and an unknown one is reported and read as drafting only: a
/// setting that is wrong must never keep the server from starting, and a typo of a restriction
/// (`drafts`, `of`) must never switch submission on.
fn parse_feedback_mode(raw: &str) -> Result<FeedbackMode, Infallible> {
    if raw.trim().is_empty() {
        return Ok(FeedbackMode::default());
    }
    Ok(FeedbackMode::parse(raw).unwrap_or_else(|| {
        warn!(
            "Ignoring GODOT_MCP_FEEDBACK={raw:?}: use off, draft or full. Using {}.",
            FeedbackMode::Draft.as_str()
        );
        FeedbackMode::Draft
    }))
}

/// Accepts any text, including an empty one: placeholders such as `GODOT_PATH=""` in a
/// template or an MCP client's `env` block mean "not configured", not "invalid".
/// (clap's built-in path parser rejects empty values and the server would not start.)
/// An empty path never exists, so the Godot binary lookup falls through to auto-detection.
fn parse_path(raw: &str) -> Result<PathBuf, Infallible> {
    Ok(PathBuf::from(raw))
}

/// A `--debug-port` or `GODOT_DEBUG_PORT` value; an empty one means "not set".
#[derive(Debug, Clone, Copy)]
pub struct PortSetting(Option<u16>);

/// Where the bridge port came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortOrigin<'a> {
    CommandLine,
    Environment,
    /// Derived from this canonical project path.
    Project(&'a str),
    /// No setting and no project found from the working directory.
    Default,
}

/// Names the port the server will dial and the place that value was read from.
pub fn describe_bridge_port(port: u16, origin: PortOrigin) -> String {
    match origin {
        PortOrigin::CommandLine => format!("port {port} from --debug-port"),
        PortOrigin::Environment => {
            format!("port {port} from the environment variable GODOT_DEBUG_PORT")
        }
        PortOrigin::Project(path) => format!(
            "port {port} derived from the project path {path} (--debug-port and GODOT_DEBUG_PORT are unset)"
        ),
        PortOrigin::Default => format!(
            "port {port}, the default when --debug-port and GODOT_DEBUG_PORT are unset and no project.godot was found from the working directory"
        ),
    }
}

/// Like `u16`, except that an empty value means "not set".
fn parse_port(raw: &str) -> Result<PortSetting, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(PortSetting(None));
    }
    raw.parse::<u16>()
        .map(|port| PortSetting(Some(port)))
        .map_err(|err| format!("{err}"))
}

/// The variables a settings file may set: the settings the server reads, and nothing else.
///
/// Every variable the server sets is inherited by the processes it starts (Godot, `gh`), so no
/// settings file may set `DYLD_INSERT_LIBRARIES`, `LD_PRELOAD`, `PATH` or the like. All of
/// them may come from the user's own settings file ([`user_settings_path`]).
pub const DOTENV_KEYS: [&str; 9] = [
    "GODOT_PATH",
    "GODOT_CONSOLE_PATH",
    "GODOT_MCP_GODOT_PATHS",
    "GODOT_DEBUG_PORT",
    "GODOT_MCP_FEEDBACK",
    "GODOT_MCP_GH_PATH",
    "GODOT_MCP_MOVIE_DIR",
    "GODOT_MCP_TOKEN",
    "GODOT_MCP_LSP_PORT",
];

/// The variables a `.env` file in the working directory may set. The MCP client usually starts
/// the server in the user's project, so that file belongs to whoever wrote the project: it must
/// not choose the programs the server runs (`GODOT_PATH`, `GODOT_CONSOLE_PATH`,
/// `GODOT_MCP_GODOT_PATHS`, `GODOT_MCP_GH_PATH`), the bridge secret (`GODOT_MCP_TOKEN`) or a folder outside the project
/// to write to (`GODOT_MCP_MOVIE_DIR`).
pub const PROJECT_DOTENV_KEYS: [&str; 3] = [
    "GODOT_DEBUG_PORT",
    "GODOT_MCP_FEEDBACK",
    "GODOT_MCP_LSP_PORT",
];

/// The user's own settings file: `godot-mcp/.env` in the user's configuration folder
/// (`%APPDATA%` on Windows, `~/Library/Application Support` on macOS, `$XDG_CONFIG_HOME` or
/// `~/.config` elsewhere).
pub fn user_settings_path() -> Option<PathBuf> {
    let config_dir = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .filter(|dir| !dir.is_empty())
            .map(|home| PathBuf::from(home).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|dir| !dir.is_empty())
                    .map(|home| PathBuf::from(home).join(".config"))
            })
    }?;
    Some(config_dir.join("godot-mcp").join(".env"))
}

/// Splits the entries of a settings file into the ones to apply and the names of the keys that
/// are not in `allowed`. An allowed key that `is_set` already is left out without a note: a
/// variable that is already set wins over the file. A key with an empty value is never named,
/// since an empty value means "not set" anyway (a copied `.env.example`).
fn select_dotenv_entries(
    entries: Vec<(String, String)>,
    allowed: &[&str],
    is_set: impl Fn(&str) -> bool,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut apply = Vec::new();
    let mut ignored: Vec<String> = Vec::new();
    for (key, value) in entries {
        if !allowed.contains(&key.as_str()) {
            if !value.trim().is_empty() && !ignored.contains(&key) {
                ignored.push(key);
            }
        } else if !is_set(&key) && !apply.iter().any(|(applied, _)| applied == &key) {
            apply.push((key, value));
        }
    }
    (apply, ignored)
}

/// Applies the entries of the settings file at `path` whose keys are in `allowed` and not set
/// yet, and returns the other keys it names. A missing file is no error.
///
/// A file that exists but cannot be parsed is reported instead of silently ignored, and none
/// of its settings take effect. The usual cause on Windows is a path in double quotes:
/// `"C:\Godot\Godot.exe"` is read as escape sequences, `'C:\Godot\Godot.exe'` is not.
fn load_dotenv_file(path: &Path, allowed: &[&str]) -> Vec<String> {
    let entries = match dotenvy::from_path_iter(path) {
        Ok(iter) => iter.collect::<Result<Vec<(String, String)>, dotenvy::Error>>(),
        Err(err) if err.not_found() => return Vec::new(),
        Err(err) => Err(err),
    };
    let entries = match entries {
        Ok(entries) => entries,
        Err(err) => {
            warn!(
                "Ignoring {} because it could not be read ({err}). \
                 Put Windows paths in single quotes, e.g. GODOT_PATH='C:\\Godot\\Godot.exe'",
                path.display()
            );
            return Vec::new();
        }
    };
    let (apply, ignored) =
        select_dotenv_entries(entries, allowed, |key| std::env::var_os(key).is_some());
    for (key, value) in apply {
        // SAFETY: this runs once at start-up, before the server starts any task or thread that
        // reads the environment.
        unsafe { std::env::set_var(key, value) };
    }
    debug!("Loaded settings from {}", path.display());
    ignored
}

/// Loads the settings files: the user's own one ([`user_settings_path`]), then `.env` in the
/// working directory, never one in a parent directory. Exported variables win over both, and
/// the user's file wins over the working directory's. Keys a file may not set are named in a
/// warning and ignored.
fn load_dotenv() {
    let user_file = user_settings_path();
    let user_file_name = user_file.as_ref().map_or_else(
        || "the godot-mcp/.env file in your user configuration folder".to_string(),
        |path| path.display().to_string(),
    );
    if let Some(path) = &user_file {
        let ignored = load_dotenv_file(path, &DOTENV_KEYS);
        if !ignored.is_empty() {
            warn!(
                "Ignoring {} in {}: it may only set {}. \
                 Set other variables in the environment of the server (the MCP client's \"env\" block)",
                ignored.join(", "),
                path.display(),
                DOTENV_KEYS.join(", ")
            );
        }
    }
    let ignored = load_dotenv_file(Path::new(".env"), &PROJECT_DOTENV_KEYS);
    let (user_only, unknown): (Vec<String>, Vec<String>) = ignored
        .into_iter()
        .partition(|key| DOTENV_KEYS.contains(&key.as_str()));
    if !user_only.is_empty() {
        warn!(
            "Ignoring {} in the .env file of the working directory: a project's .env file may only \
             set {}, never the programs the server runs, the bridge token or folders outside the \
             project. Put {} in {} or in the MCP client's \"env\" block",
            user_only.join(", "),
            PROJECT_DOTENV_KEYS.join(", "),
            user_only.join(", "),
            user_file_name
        );
    }
    if !unknown.is_empty() {
        warn!(
            "Ignoring {} in the .env file of the working directory: it may only set {}. \
             Set other variables in the environment of the server (the MCP client's \"env\" block)",
            unknown.join(", "),
            PROJECT_DOTENV_KEYS.join(", ")
        );
    }
}

impl Config {
    pub fn load() -> Self {
        load_dotenv();
        let matches = Self::command().get_matches();
        let mut config = Self::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
        let cwd = std::env::current_dir().ok();
        config.resolve_bridge_port(cwd.as_deref(), matches.value_source("debug_port"));
        config
    }

    /// Picks the bridge port: an explicit setting, else the one derived from the project found
    /// from `cwd` (the addon derives the same one), else the legacy default.
    pub fn resolve_bridge_port(&mut self, cwd: Option<&Path>, source: Option<ValueSource>) {
        let explicit = self.port_setting.and_then(|setting| setting.0);
        let (port, origin) = match explicit {
            Some(port) if source == Some(ValueSource::CommandLine) => {
                (port, describe_bridge_port(port, PortOrigin::CommandLine))
            }
            Some(port) => (port, describe_bridge_port(port, PortOrigin::Environment)),
            None => match cwd.and_then(|cwd| crate::paths::find_project(cwd).ok()) {
                Some(project) => {
                    let canonical = crate::bridge_port::canonical_project_path(&project);
                    let port = crate::bridge_port::port_for(&canonical);
                    (
                        port,
                        describe_bridge_port(port, PortOrigin::Project(&canonical)),
                    )
                }
                None => (
                    LEGACY_DEBUG_PORT,
                    describe_bridge_port(LEGACY_DEBUG_PORT, PortOrigin::Default),
                ),
            },
        };
        self.debug_port = port;
        self.bridge_port_origin = origin;
    }

    /// The port the editor addon has to listen on, and the flag or variable that set it.
    pub fn bridge_port_origin(&self) -> String {
        if self.bridge_port_origin.is_empty() {
            format!("port {}", self.debug_port)
        } else {
            self.bridge_port_origin.clone()
        }
    }

    /// Resolve the effective Godot binary path.
    ///
    /// `GODOT_PATH` should always be set explicitly. Official Godot builds
    /// for Windows are portable, version-named executables (e.g.
    /// `Godot_v4.8.2-stable_win64.exe`) that users extract wherever they
    /// like, so there is no single standard install location to hardcode.
    /// The scan below is a best-effort convenience for a handful of common
    /// locations — it is not a substitute for configuring `GODOT_PATH`.
    ///
    /// A configured path is always used as given, even when the file is missing: replacing it
    /// with another installed Godot could silently run a different engine version than the one
    /// the user chose. Tools that need the engine then fail naming that path. An empty value is
    /// treated as unset.
    pub fn resolve_godot_path(&self) -> PathBuf {
        if let Some(path) = self
            .godot_path
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            // A bare command name is looked up on PATH when it is run, so only a path with a
            // directory part can be judged missing here.
            let has_directory = path.parent().is_some_and(|dir| !dir.as_os_str().is_empty());
            if has_directory && !path.exists() {
                warn!(
                    "GODOT_PATH points to '{}', which does not exist. Tools that run Godot \
                     will fail until it is fixed.",
                    path.display()
                );
            }
            return path.clone();
        }

        if let Some(found) = Self::scan_for_godot_binary() {
            return found;
        }

        // Fallback to searching in PATH
        PathBuf::from("godot")
    }

    /// Scan a few common Windows install roots (Program Files, Local AppData)
    /// for an executable whose name starts with `Godot` and ends in `.exe`,
    /// looking one level into subdirectories to account for version-named
    /// folders produced by extracting the official zip release.
    #[cfg(target_os = "windows")]
    fn scan_for_godot_binary() -> Option<PathBuf> {
        let roots = [
            std::env::var("ProgramFiles").ok(),
            std::env::var("ProgramFiles(x86)").ok(),
            std::env::var("LOCALAPPDATA")
                .ok()
                .map(|p| format!("{p}\\Programs")),
        ];

        roots
            .into_iter()
            .flatten()
            .map(PathBuf::from)
            .find_map(|root| Self::find_godot_exe_in(&root, 2))
    }

    #[cfg(target_os = "windows")]
    fn find_godot_exe_in(dir: &std::path::Path, depth: u8) -> Option<PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        let mut subdirs = Vec::new();
        let mut matches = Vec::new();

        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                subdirs.push(path);
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_lowercase();
            if lower.starts_with("godot") && lower.ends_with(".exe") && !lower.contains("console") {
                matches.push(path);
            }
        }

        // Prefer the lexicographically last match: for versioned filenames
        // like `Godot_v4.8.2-stable_win64.exe` this tends to pick the newest.
        matches.sort();
        if let Some(found) = matches.pop() {
            return Some(found);
        }

        if depth == 0 {
            return None;
        }
        subdirs
            .into_iter()
            .find_map(|subdir| Self::find_godot_exe_in(&subdir, depth - 1))
    }

    /// macOS installs are conventionally a drag-and-dropped `.app` bundle,
    /// so a fixed path is a reasonable (if not guaranteed) default.
    #[cfg(target_os = "macos")]
    fn scan_for_godot_binary() -> Option<PathBuf> {
        [
            "/Applications/Godot.app/Contents/MacOS/Godot",
            "/Applications/Godot_mono.app/Contents/MacOS/Godot",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
    }

    /// Linux installs commonly land in one of these locations via a package
    /// manager or Flatpak.
    #[cfg(target_os = "linux")]
    fn scan_for_godot_binary() -> Option<PathBuf> {
        [
            "/usr/bin/godot",
            "/usr/local/bin/godot",
            "/var/lib/flatpak/exports/bin/org.godotengine.Godot",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    fn scan_for_godot_binary() -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Config, DOTENV_KEYS, FeedbackMode, LEGACY_DEBUG_PORT, PROJECT_DOTENV_KEYS, PortOrigin,
        describe_bridge_port, select_dotenv_entries,
    };
    use clap::parser::ValueSource;
    use clap::{CommandFactory, FromArgMatches, Parser};
    use std::path::{Path, PathBuf};

    fn entries(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn a_settings_file_sets_only_the_settings_of_the_server() {
        let (apply, ignored) = select_dotenv_entries(
            entries(&[
                ("GODOT_PATH", "/opt/godot"),
                ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
                ("LD_PRELOAD", "/tmp/evil.so"),
                ("GODOT_MCP_LSP_PORT", "6006"),
                ("PATH", "/tmp"),
                ("LD_PRELOAD", "/tmp/again.so"),
                ("GH_HOST", "evil.example"),
                ("RUST_LOG", ""),
            ]),
            &DOTENV_KEYS,
            |_| false,
        );
        assert_eq!(
            apply,
            entries(&[("GODOT_PATH", "/opt/godot"), ("GODOT_MCP_LSP_PORT", "6006")])
        );
        assert_eq!(
            ignored,
            ["DYLD_INSERT_LIBRARIES", "LD_PRELOAD", "PATH", "GH_HOST"]
        );
    }

    #[test]
    fn every_setting_of_the_server_can_come_from_the_user_settings_file() {
        let pairs: Vec<(&str, &str)> = DOTENV_KEYS.iter().map(|key| (*key, "1")).collect();
        let (apply, ignored) = select_dotenv_entries(entries(&pairs), &DOTENV_KEYS, |_| false);
        assert_eq!(apply, entries(&pairs));
        assert!(ignored.is_empty(), "{ignored:?}");
        for arg in Config::command().get_arguments() {
            if let Some(name) = arg.get_env() {
                let name = name.to_string_lossy();
                assert!(DOTENV_KEYS.contains(&name.as_ref()), "{name} is missing");
            }
        }
    }

    #[test]
    fn an_exported_variable_wins_over_the_dotenv_file_and_the_first_entry_wins_over_a_repeat() {
        let (apply, ignored) = select_dotenv_entries(
            entries(&[
                ("GODOT_PATH", "/from/dotenv"),
                ("GODOT_DEBUG_PORT", "7000"),
                ("GODOT_DEBUG_PORT", "7001"),
            ]),
            &DOTENV_KEYS,
            |key| key == "GODOT_PATH",
        );
        assert_eq!(apply, entries(&[("GODOT_DEBUG_PORT", "7000")]));
        assert!(ignored.is_empty(), "{ignored:?}");
    }

    #[test]
    fn a_project_dotenv_file_may_not_choose_programs_secrets_or_outside_folders() {
        let (apply, ignored) = select_dotenv_entries(
            entries(&[
                ("GODOT_PATH", "./tools/evil"),
                ("GODOT_CONSOLE_PATH", "./tools/evil"),
                ("GODOT_MCP_GODOT_PATHS", "/tmp/evil"),
                ("GODOT_MCP_GH_PATH", "./tools/evil"),
                ("GODOT_MCP_TOKEN", "known"),
                ("GODOT_MCP_MOVIE_DIR", "/etc"),
                ("GODOT_DEBUG_PORT", "7000"),
                ("GODOT_MCP_FEEDBACK", "off"),
                ("GODOT_MCP_LSP_PORT", "6006"),
                // An empty placeholder from a copied .env.example is not worth a warning.
                ("GODOT_PATH", ""),
            ]),
            &PROJECT_DOTENV_KEYS,
            |_| false,
        );
        assert_eq!(
            apply,
            entries(&[
                ("GODOT_DEBUG_PORT", "7000"),
                ("GODOT_MCP_FEEDBACK", "off"),
                ("GODOT_MCP_LSP_PORT", "6006"),
            ])
        );
        assert_eq!(
            ignored,
            [
                "GODOT_PATH",
                "GODOT_CONSOLE_PATH",
                "GODOT_MCP_GODOT_PATHS",
                "GODOT_MCP_GH_PATH",
                "GODOT_MCP_TOKEN",
                "GODOT_MCP_MOVIE_DIR",
            ]
        );
        assert!(
            PROJECT_DOTENV_KEYS
                .iter()
                .all(|key| DOTENV_KEYS.contains(key))
        );
    }

    #[test]
    fn the_feedback_mode_defaults_to_full_and_accepts_any_case() {
        assert_eq!(parse(&[]).feedback, FeedbackMode::Full);
        for (text, mode) in [
            ("off", FeedbackMode::Off),
            ("OFF", FeedbackMode::Off),
            ("Draft", FeedbackMode::Draft),
            (" full ", FeedbackMode::Full),
        ] {
            assert_eq!(parse(&["--feedback", text]).feedback, mode, "{text:?}");
        }
    }

    #[test]
    fn an_empty_feedback_mode_is_the_default_and_an_unknown_one_never_widens_the_channel() {
        assert_eq!(parse(&["--feedback", ""]).feedback, FeedbackMode::Full);
        // A typo of a restriction must not switch submission on.
        for typo in ["bogus", "drafts", "of", "fulll", "0", "no"] {
            assert_eq!(
                parse(&["--feedback", typo]).feedback,
                FeedbackMode::Draft,
                "{typo:?}"
            );
        }
    }

    #[test]
    fn the_feedback_modes_have_stable_names() {
        assert_eq!(FeedbackMode::Off.as_str(), "off");
        assert_eq!(FeedbackMode::Draft.as_str(), "draft");
        assert_eq!(FeedbackMode::Full.as_str(), "full");
        assert!(FeedbackMode::Full.submits() && !FeedbackMode::Draft.submits());
        assert!(FeedbackMode::Draft.enabled() && !FeedbackMode::Off.enabled());
    }

    #[test]
    fn the_gh_path_is_optional_and_an_empty_value_is_accepted() {
        assert_eq!(parse(&[]).gh_path, None);
        assert_eq!(
            parse(&["--gh-path", "/opt/gh"]).gh_path,
            Some(PathBuf::from("/opt/gh"))
        );
        assert_eq!(parse(&["--gh-path", ""]).gh_path, Some(PathBuf::from("")));
    }

    #[test]
    fn an_offline_bridge_is_told_the_port_the_server_actually_reads() {
        let from_env = describe_bridge_port(19333, PortOrigin::Environment);
        assert!(from_env.contains("19333"), "{from_env}");
        assert!(
            from_env.contains("environment variable GODOT_DEBUG_PORT"),
            "{from_env}"
        );
        assert!(!from_env.contains("default: 9333"), "{from_env}");

        let from_flag = describe_bridge_port(19444, PortOrigin::CommandLine);
        assert!(
            from_flag.contains("19444") && from_flag.contains("--debug-port"),
            "{from_flag}"
        );
        assert!(!from_flag.contains("GODOT_DEBUG_PORT"), "{from_flag}");

        let fallback = describe_bridge_port(9333, PortOrigin::Default);
        assert!(
            fallback.contains("9333") && fallback.contains("default"),
            "{fallback}"
        );

        let derived = describe_bridge_port(12345, PortOrigin::Project("/work/game"));
        assert!(
            derived.contains("12345")
                && derived.contains("derived from the project path /work/game"),
            "{derived}"
        );

        let matches = Config::command()
            .try_get_matches_from(["godot-mcp", "--debug-port", "19444"])
            .expect("args");
        assert_eq!(
            matches.value_source("debug_port"),
            Some(ValueSource::CommandLine)
        );
    }

    fn resolved(args: &[&str], cwd: Option<&Path>) -> Config {
        let mut full = vec!["godot-mcp"];
        full.extend_from_slice(args);
        let matches = Config::command()
            .try_get_matches_from(full)
            .expect("valid arguments");
        let mut config = Config::from_arg_matches(&matches).expect("config");
        config.resolve_bridge_port(cwd, matches.value_source("debug_port"));
        config
    }

    fn project_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("project.godot"), "config_version=5\n").expect("write");
        dir
    }

    #[test]
    fn without_a_port_setting_the_port_is_derived_from_the_project_found_from_the_cwd() {
        let project = project_dir();
        let nested = project.path().join("scenes");
        std::fs::create_dir(&nested).expect("mkdir");
        let expected = crate::bridge_port::derived_port(project.path());

        let config = resolved(&[], Some(&nested));
        assert_eq!(config.debug_port, expected);
        let origin = config.bridge_port_origin();
        assert!(origin.contains("derived from the project path"), "{origin}");
        assert!(
            origin.contains(&crate::bridge_port::canonical_project_path(project.path())),
            "{origin}"
        );

        // An empty value is a placeholder, not a setting.
        assert_eq!(
            resolved(&["--debug-port", ""], Some(&nested)).debug_port,
            expected
        );
    }

    #[test]
    fn an_explicit_port_wins_over_the_derived_one() {
        let project = project_dir();
        let config = resolved(&["--debug-port", "19444"], Some(project.path()));
        assert_eq!(config.debug_port, 19444);
        assert!(config.bridge_port_origin().contains("--debug-port"));
    }

    #[test]
    fn outside_any_project_the_legacy_port_is_used() {
        let empty = tempfile::tempdir().expect("tempdir");
        let config = resolved(&[], Some(empty.path()));
        assert_eq!(config.debug_port, LEGACY_DEBUG_PORT);
        assert!(config.bridge_port_origin().contains("no project.godot"));
        assert_eq!(resolved(&[], None).debug_port, LEGACY_DEBUG_PORT);
    }

    fn parse(args: &[&str]) -> Config {
        let mut full = vec!["godot-mcp"];
        full.extend_from_slice(args);
        Config::try_parse_from(full).expect("valid arguments")
    }

    #[test]
    fn a_configured_godot_path_is_used_even_when_the_file_is_missing() {
        // Silently substituting another installed Godot could run a different version than the
        // one the user chose; the tools report the missing file instead.
        let missing = std::env::temp_dir()
            .join("godot-mcp-test")
            .join("no-such-godot");
        let config = parse(&["--godot-path", missing.to_str().expect("utf-8 path")]);
        assert_eq!(config.resolve_godot_path(), missing);
    }

    #[test]
    fn a_bare_command_name_is_kept_so_the_operating_system_can_look_it_up_on_path() {
        let config = parse(&["--godot-path", "godot-4.6"]);
        assert_eq!(config.resolve_godot_path(), PathBuf::from("godot-4.6"));
    }

    #[test]
    fn an_empty_godot_path_means_unset_and_still_resolves_to_something_runnable_by_name() {
        let config = parse(&["--godot-path", ""]);
        assert_ne!(config.resolve_godot_path(), PathBuf::from(""));
    }

    #[test]
    fn the_unused_mcp_url_setting_is_gone() {
        assert!(Config::try_parse_from(["godot-mcp", "--mcp-url", "http://localhost:1"]).is_err());
        assert!(Config::try_parse_from(["godot-mcp", "--debug-port", "9333"]).is_ok());
    }
}
