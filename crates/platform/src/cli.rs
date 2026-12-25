use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};

use crate::capture::{OFFLINE_VARIABLE, ReleaseAccess};
use crate::dispatch::{DispatchError, DispatchRequest, HANDOFF, Role, Selection, SelectionSource};
use crate::install::{
    InstallError, InstallFailure, InstallOutcome, InstallReport, InstallTarget, InvalidReleaseRepo,
    ReleaseFork, SourceError, repo_variable,
};
use crate::legacy::{LegacyError, LegacyRequest};
#[cfg(feature = "dev-sample")]
use crate::sample::{LaunchError, SAMPLE_PATH_ENV, SampleRequest};
use crate::selection::Version;
use usage::{clap_failure, close, usage_error};

mod usage;

use crate::versions::{
    AvailableError, AvailableRow, CacheError, ChangeError, Choice, CommitError, Current,
    DefaultError, DefaultWrite, DiscoveryError, FetchWarning, Installation, LaunchFailure,
    Management, Publication, ReadyError, Removed, RoleCurrent, RoleInventory, RunRequest,
    SavedDefault, UninstallError, UninstallReport, UpdateOutcome, UpdateReport, UseReport, Wanted,
};

/// Identity of the executable hosting the platform.
#[derive(Clone, Copy, Debug)]
pub struct CliIdentity {
    pub version: &'static str,
}

/// Control requests answered without side effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Help,
    Version,
    /// The help of the `install` subcommand.
    InstallHelp,
    /// The help of the `which` subcommand.
    WhichHelp,
    /// The help of the `list` subcommand.
    ListHelp,
    /// The help of the `run` subcommand.
    RunHelp,
    /// The help of the `use` subcommand.
    UseHelp,
    /// The help of the `current` subcommand.
    CurrentHelp,
    /// The help of the `update` subcommand.
    UpdateHelp,
    /// The help of the `uninstall` subcommand.
    UninstallHelp,
    /// The help of the `help` command.
    HelpHelp,
    /// The help of the `context` command.
    ContextHelp,
    /// A built-in guide, or the overview naming them.
    Context(Guide),
    /// The listing of every guide.
    ContextTopics,
}

/// A built-in guide `winter context` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guide {
    /// The overview naming every topic.
    Overview,
    /// Running on installed versions only.
    Offline,
    /// The Python commands the launcher still forwards.
    Legacy,
    /// Every environment variable the launcher reads.
    Variables,
    /// What each exit code of the launcher means.
    ExitCodes,
}

/// The argument of `winter context` that lists the guides rather than printing one.
const TOPICS_LISTING: &str = "topics";

impl Guide {
    /// The topics, in the order the overview names them, with when to read each.
    const TOPICS: [(Guide, &'static str, &'static str); 4] = [
        (
            Guide::Offline,
            "offline",
            "Working without a network, on installed versions only",
        ),
        (
            Guide::Legacy,
            "legacy",
            "Running the Python commands of a legacy workspace",
        ),
        (
            Guide::Variables,
            "variables",
            "Setting an environment variable the launcher reads",
        ),
        (
            Guide::ExitCodes,
            "exit-codes",
            "Telling what an exit code of the launcher means",
        ),
    ];

    fn named(name: &OsStr) -> Option<Guide> {
        Self::TOPICS
            .into_iter()
            .find(|(_, topic, _)| name == *topic)
            .map(|(guide, _, _)| guide)
    }
}

/// A parsed command-line request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Control(Control),
    /// Install component releases into the version cache.
    Install(InstallTarget),
    /// Inspect or change the selected and cached component releases.
    Manage(Management),
    /// Run an exact release, whatever is selected.
    Run(RunRequest),
    /// Development only: hand the raw tail to the sample executable.
    #[cfg(feature = "dev-sample")]
    Sample(SampleRequest),
}

/// The command names forwarded to the legacy CLI.
const LEGACY_COMMANDS: [&str; 14] = [
    "agents",
    "capabilities",
    "clean",
    "dashboard",
    "doctor",
    "env",
    "ext",
    "graph",
    "lint",
    "provision",
    "repo",
    "service",
    "space",
    "ws",
];

/// Where an invocation goes. A component, legacy or sample route carries its arguments unread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// The platform answers it itself, or hands it to the development sample.
    Foundation(Request),
    /// A component named by its group.
    Modern(DispatchRequest),
    /// The legacy CLI.
    Legacy(LegacyRequest),
}

/// A routed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Classification {
    /// An exact `--verbose` or `-v` led the command line, asking for launcher diagnostics.
    pub verbose: bool,
    /// An exact `--offline` led the command line, forbidding release access. It is consumed:
    /// no route's arguments carry it.
    pub offline: bool,
    pub route: Route,
}

/// Bytes to write to the standard streams and the exit code to return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: u8,
}

/// A command-line usage error, rendered in the form of `usage.rs`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UsageError(String);

/// The tools, listed as text only: a registered clap subcommand would be parsed by clap instead
/// of passing its arguments on unread.
const TOOLS: [(&str, &str); 3] = [
    (
        "workspace",
        "Manage a Winter workspace: repositories, environments, services",
    ),
    ("hub", "Steer a fleet of coding agents through its hub"),
    ("runner", "Operate the machine that runs a fleet's agents"),
];

/// Formats one group of the root help: a heading and its aligned commands.
fn help_group(heading: &str, rows: &[(&str, String)]) -> String {
    let mut text = format!("{heading}:\n");
    for (name, summary) in rows {
        text.push_str(&format!("  {name:<9}  {summary}\n"));
    }
    text
}

/// The rows of a group of registered commands, each with the summary its own help opens with.
fn summaries(commands: &[Command]) -> Vec<(&str, String)> {
    commands
        .iter()
        .map(|command| {
            let summary = command
                .get_about()
                .expect("each command is registered with a summary");
            (command.get_name(), summary.to_string())
        })
        .collect()
}

/// The command groups of the root help. A registered command's summary is read from it.
fn command_groups(version_commands: &[Command], help_commands: &[Command]) -> String {
    let tools: Vec<(&str, String)> = TOOLS
        .iter()
        .map(|(name, summary)| (*name, (*summary).to_owned()))
        .collect();
    let mut groups = vec![
        help_group("Tools", &tools),
        help_group("Versions", &summaries(version_commands)),
    ];
    #[cfg(feature = "dev-sample")]
    groups.push(help_group(
        "Development",
        &[(
            "sample",
            "Replace this process with the development sample".to_owned(),
        )],
    ));
    groups.push(help_group("Help", &summaries(help_commands)));
    groups.join("\n")
}

/// Lays a subcommand's help out as summary, description, usage, arguments, options, then
/// examples, each part only when it has one.
fn laid_out(command: Command, description: &str, examples: &[&str]) -> Command {
    let mut template = String::from("{about}\n\n");
    if !description.is_empty() {
        template.push_str(description);
        template.push_str("\n\n");
    }
    template.push_str("{usage-heading} {usage}\n\n{all-args}");
    if !examples.is_empty() {
        template.push_str("\n\nExamples:\n");
        for example in examples {
            template.push_str(&format!("  {example}\n"));
        }
    }
    command.help_template(template)
}

/// The argument naming a tool, `required` or optional.
fn role_arg(required: bool, help: &'static str) -> Arg {
    Arg::new("role")
        .value_name("ROLE")
        .value_parser(role_parser())
        .required(required)
        .help(help)
}

/// The `help` command: answered by `help_route`, registered for its own help.
fn help_command() -> Command {
    let command = Command::new("help")
        .about("Show the help of a command")
        .override_usage("winter help [COMMAND [ARG]...]")
        .arg(
            Arg::new("command")
                .value_name("COMMAND")
                .help("The command whose help to print, a tool or a launcher command"),
        )
        .arg(
            Arg::new("args")
                .value_name("ARG")
                .num_args(0..)
                .help("A tool's command and arguments, handed to it with --help appended"),
        );
    laid_out(
        command,
        "A tool is handed the rest with --help appended: 'winter help workspace env' runs\n\
         'winter workspace env --help'. Without a command, prints the launcher's help.",
        &["winter help install", "winter help workspace env"],
    )
}

/// The `context` command: answered by `context_route`, registered for its own help.
fn context_command() -> Command {
    let command = Command::new("context")
        .about("Read built-in guides by topic")
        .override_usage("winter context [TOPIC]")
        .arg(
            Arg::new("topic")
                .value_name("TOPIC")
                .help("The guide to print, or topics to list every guide"),
        );
    laid_out(
        command,
        "Without a topic, prints an overview that names the guides.",
        &[],
    )
}

fn command(identity: &CliIdentity) -> Command {
    // In the order the root help lists them.
    let version_commands = [
        install_command(),
        use_command(),
        update_command(),
        current_command(),
        list_command(),
        which_command(),
        run_command(),
        uninstall_command(),
    ];
    let help_commands = [help_command(), context_command()];
    let verbose = Arg::new("verbose")
        .short('v')
        .long("verbose")
        .action(ArgAction::Count)
        .help("Report what the launcher does on stderr; give it before the command");
    let offline = Arg::new("offline")
        .long("offline")
        .action(ArgAction::SetTrue)
        .help("Use installed versions only; give it before the command [env: WINTER_OFFLINE]");
    // Written out rather than rendered: clap marks a counted flag `--verbose...`.
    // Its own option first, then the common one.
    let options = [("    --offline", &offline), ("-v, --verbose", &verbose)]
        .map(|(flags, arg)| {
            let help = arg.get_help().expect("each option is documented");
            format!("  {flags}  {help}\n")
        })
        .concat();
    let template = format!(
        "{{about}}\n\n{{usage-heading}} {{usage}}\n\n{}\nOptions:\n{options}  \
         -h, --help     Print help\n  -V, --version  Print version\n\n\
         Run 'winter <COMMAND> --help' for a command's details.",
        command_groups(&version_commands, &help_commands)
    );
    Command::new("winter")
        .bin_name("winter")
        .about("Run the Winter tools and manage their versions")
        .version(identity.version)
        .override_usage("winter [OPTIONS] <COMMAND> [ARG]...")
        .disable_help_subcommand(true)
        .no_binary_name(true)
        .help_template(template)
        .arg(verbose)
        .arg(offline)
        .subcommands(version_commands)
        .subcommands(help_commands)
}

/// Parses an exact role name.
fn role_parser() -> impl TypedValueParser<Value = Role> {
    PossibleValuesParser::new(Role::ALL.map(Role::name)).map(|name| {
        Role::ALL
            .into_iter()
            .find(|role| role.name() == name)
            .expect("the parser accepts role names only")
    })
}

fn uninstall_command() -> Command {
    let command = Command::new("uninstall")
        .about("Remove an installed version that is not selected")
        .arg(role_arg(true, "The tool"))
        .arg(
            Arg::new("version")
                .value_name("VERSION")
                .value_parser(Version::parse)
                .required(true)
                .help("The installed version to remove; nothing here may select it"),
        );
    laid_out(
        command,
        "Refuses a version that a workspace pin, a .winterrc or your default selects.",
        &["winter uninstall hub 0.2.0"],
    )
}

/// The `which` subcommand: exactly one role.
fn which_command() -> Command {
    Command::new("which")
        .about("Print the path of the executable a tool runs here")
        .arg(role_arg(true, "The tool"))
}

/// The `list` subcommand: an optional role, and `--available` only with one.
fn list_command() -> Command {
    Command::new("list")
        .about("List installed versions, or the releases available for a tool")
        .arg(role_arg(false, "The tool; omit it to list every tool"))
        .arg(
            Arg::new("available")
                .long("available")
                .action(ArgAction::SetTrue)
                .requires("role")
                .help("List the releases published for ROLE and this machine instead"),
        )
}

/// The `run` subcommand: a role and an exact version, then `--` and the component's arguments.
/// The parser reads only the tokens before the delimiter.
fn run_command() -> Command {
    let command = Command::new("run")
        .about("Run one exact version of a tool, whatever is selected")
        .override_usage("winter run <ROLE> <VERSION> -- [ARG]...")
        .arg(role_arg(true, "The tool"))
        .arg(
            Arg::new("version")
                .value_name("VERSION")
                .value_parser(Version::parse)
                .required(true)
                .help("The exact release version, MAJOR.MINOR.PATCH[-PRERELEASE]"),
        )
        .arg(
            Arg::new("args")
                .value_name("ARG")
                .num_args(0..)
                .last(true)
                .help("Handed to the tool unchanged; the -- before them is required"),
        );
    laid_out(
        command,
        "A version that is not installed is installed first. No selection or default is read or\n\
         saved. Offline, only a cached release runs.",
        &["winter run hub 0.3.0 -- --version"],
    )
}

/// The `use` subcommand: a role and exactly one of a version, `latest` or `--clear`.
fn use_command() -> Command {
    let command = Command::new("use")
        .about("Set or clear your default version of a tool")
        .override_usage("winter use <ROLE> <VERSION | latest | --clear>")
        .arg(role_arg(true, "The tool"))
        .arg(
            Arg::new("version")
                .value_name("VERSION")
                .value_parser(wanted)
                .help("The exact release version, or latest for the latest stable release"),
        )
        .arg(
            Arg::new("clear")
                .long("clear")
                .action(ArgAction::SetTrue)
                .help("Remove your default of ROLE"),
        )
        .group(
            ArgGroup::new("choice")
                .args(["version", "clear"])
                .required(true)
                .multiple(false),
        );
    laid_out(
        command,
        "Installs the release first if it is not cached, then saves its exact version in your user\n\
         configuration only. A workspace pin or .winterrc selecting ROLE still wins.",
        &[
            "winter use hub 0.3.0",
            "winter use hub latest",
            "winter use hub --clear",
        ],
    )
}

/// The `current` subcommand: no operand.
fn current_command() -> Command {
    laid_out(
        Command::new("current").about("Show the version of each tool that runs here, and why"),
        "Reads only the selections that win here and inspects only their cached entries;\n\
         it works offline and installs, runs and saves nothing.",
        &[],
    )
}

/// The `update` subcommand: an optional role and `--check`.
fn update_command() -> Command {
    let command = Command::new("update")
        .about("Move your default versions to the latest stable releases")
        .override_usage("winter update [ROLE] [--check]")
        .arg(role_arg(false, "The tool; omit it for every default"))
        .arg(
            Arg::new("check")
                .long("check")
                .action(ArgAction::SetTrue)
                .help("Only report newer releases, installing and saving nothing"),
        );
    laid_out(
        command,
        "Installs each newer stable release, then saves its exact version in your user\n\
         configuration only. A tool without a default is skipped. A workspace pin or .winterrc\n\
         still wins.",
        &[],
    )
}

/// Reads `latest` or an exact version.
fn wanted(text: &str) -> Result<Wanted, crate::selection::VersionError> {
    if text == "latest" {
        return Ok(Wanted::Latest);
    }
    Version::parse(text).map(Wanted::Exact)
}

/// The `install` subcommand. A version needs the role before it.
fn install_command() -> Command {
    let command = Command::new("install")
        .about("Install a version of a tool, or every version selected here")
        .arg(role_arg(
            false,
            "The tool; omit it for every selected version",
        ))
        .arg(
            Arg::new("version")
                .value_name("VERSION")
                .value_parser(wanted)
                .help("MAJOR.MINOR.PATCH[-PRERELEASE] or latest; omit it for ROLE's selection"),
        );
    laid_out(
        command,
        "Without a version, installs the version selected here, or the latest stable release when\n\
         nothing selects one. Selects nothing itself.",
        &[
            "winter install hub 0.3.0",
            "winter install workspace latest",
            "winter install",
        ],
    )
}

/// Reads the control a root parser result asks for.
fn control(
    command: &mut Command,
    parsed: Result<ArgMatches, clap::Error>,
) -> Result<Control, UsageError> {
    match parsed {
        Ok(_) => Ok(Control::Help),
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp => Ok(Control::Help),
            ErrorKind::DisplayVersion => Ok(Control::Version),
            _ => Err(clap_failure(command, None, &err)),
        },
    }
}

/// Routes `argv` (including `argv[0]`, which is discarded undecoded) by its native tokens.
///
/// The route is chosen from an initial `--winter=PATH`, leading `--verbose`/`-v`/`--offline`,
/// in any order and repeated, and the token after them. Every leading `--offline` is removed
/// from the arguments a route carries; verbosity stays where it was. When that token is an
/// unrecognized option or `--`, the rest is searched only for a legacy command name; without one, the root parser reads the whole vector that follows the
/// source control. The root parser also reads a registered platform command's arguments. No
/// path is resolved and nothing is looked up.
pub fn classify(
    argv: impl IntoIterator<Item = OsString>,
    identity: &CliIdentity,
) -> Result<Classification, UsageError> {
    classify_with(command(identity), argv.into_iter().skip(1).collect())
}

/// Classifies the arguments after `argv[0]` against the platform's registered commands.
fn classify_with(
    mut command: Command,
    mut args: Vec<OsString>,
) -> Result<Classification, UsageError> {
    let source_override = take_source_override(&mut command, &mut args)?;
    let leading = args
        .iter()
        .take_while(|token| *token == "--verbose" || *token == "-v" || *token == "--offline")
        .count();
    let mut tail = args.split_off(leading);
    let before = args.len();
    args.retain(|token| token != "--offline");
    let offline = args.len() < before;
    let position = args.len();
    args.append(&mut tail);
    let route = select_route(&mut command, args, position, source_override)?;
    Ok(Classification {
        verbose: position > 0,
        offline,
        route,
    })
}

/// Removes a first-argument `--winter=PATH` and returns its path bytes unchanged.
fn take_source_override(
    command: &mut Command,
    args: &mut Vec<OsString>,
) -> Result<Option<PathBuf>, UsageError> {
    let Some(first) = args.first() else {
        return Ok(None);
    };
    let path = match first.as_bytes().strip_prefix(b"--winter") {
        Some([b'=', path @ ..]) if !path.is_empty() => PathBuf::from(OsStr::from_bytes(path)),
        Some([] | [b'=']) => {
            return Err(usage_error(
                command,
                None,
                "'--winter' needs a source path, written '--winter=PATH'",
                &[],
            ));
        }
        _ => return Ok(None),
    };
    args.remove(0);
    Ok(Some(path))
}

/// Selects the route from the token at `position`, the first one after leading verbosity, any
/// leading `--offline` already removed.
fn select_route(
    command: &mut Command,
    mut args: Vec<OsString>,
    position: usize,
    source_override: Option<PathBuf>,
) -> Result<Route, UsageError> {
    let answer = |control| Ok(Route::Foundation(Request::Control(control)));
    let Some(token) = args.get(position).cloned() else {
        return match source_override {
            None => answer(Control::Help),
            Some(_) => Err(override_without_command(command)),
        };
    };
    if token == "--help" || token == "-h" {
        return answer(Control::Help);
    }
    if token == "--version" || token == "-V" {
        return answer(Control::Version);
    }
    if let Some(role) = Role::ALL.into_iter().find(|role| token == role.name()) {
        reject_override(command, source_override.is_some(), &token)?;
        return Ok(Route::Modern(DispatchRequest {
            role,
            args: args.split_off(position + 1),
        }));
    }
    if token == "help" {
        reject_override(command, source_override.is_some(), &token)?;
        return help_route(command, args.split_off(position + 1));
    }
    if token == "context" {
        reject_override(command, source_override.is_some(), &token)?;
        return context_route(command, &args[position + 1..]);
    }
    if token == "init" {
        return Ok(Route::Legacy(LegacyRequest {
            args,
            source_override,
            init_index: Some(position),
        }));
    }
    #[cfg(feature = "dev-sample")]
    if token == "sample" {
        reject_override(command, source_override.is_some(), &token)?;
        return Ok(Route::Foundation(Request::Sample(SampleRequest {
            args: args.split_off(position + 1),
        })));
    }
    if token == "install" {
        reject_override(command, source_override.is_some(), &token)?;
        return install(command, &args[position..]);
    }
    if token == "which" {
        reject_override(command, source_override.is_some(), &token)?;
        return which_route(command, &args[position..]);
    }
    if token == "list" {
        reject_override(command, source_override.is_some(), &token)?;
        return list_route(command, &args[position..]);
    }
    if token == "run" {
        reject_override(command, source_override.is_some(), &token)?;
        return run_route(command, args.split_off(position));
    }
    if token == "use" {
        reject_override(command, source_override.is_some(), &token)?;
        return use_route(command, &args[position..]);
    }
    if token == "current" {
        reject_override(command, source_override.is_some(), &token)?;
        return current_route(command, &args[position..]);
    }
    if token == "update" {
        reject_override(command, source_override.is_some(), &token)?;
        return update_route(command, &args[position..]);
    }
    if token == "uninstall" {
        reject_override(command, source_override.is_some(), &token)?;
        return uninstall_route(command, &args[position..]);
    }
    if command.find_subcommand(&token).is_some() {
        reject_override(command, source_override.is_some(), &token)?;
        let parsed = command.try_get_matches_from_mut(&args[position..]);
        return answer(control(command, parsed)?);
    }
    if !is_legacy_command(&token) {
        if !is_option(&token) {
            let lossy = token.to_string_lossy();
            let tips = close(&lossy, command_names(command).iter().map(String::as_str));
            let message = format!("unknown command '{lossy}'");
            return Err(usage_error(command, None, &message, &tips));
        }
        // An opaque legacy option prefix: its arity is unknown, so only a legacy name counts.
        if !args[position + 1..].iter().any(|t| is_legacy_command(t)) {
            return inspect(command, &args, source_override.is_some());
        }
    }
    Ok(Route::Legacy(LegacyRequest {
        args,
        source_override,
        init_index: None,
    }))
}

/// Routes `winter help [COMMAND [ARG]...]`. A tool is handed the rest with `--help` appended; a
/// launcher command answers its own help. A launcher command followed by `-h` or `--help` asks
/// for the help of `help` itself.
fn help_route(command: &mut Command, mut rest: Vec<OsString>) -> Result<Route, UsageError> {
    let answer = |control| Ok(Route::Foundation(Request::Control(control)));
    let Some(name) = rest.first().cloned() else {
        return answer(Control::Help);
    };
    if let Some(role) = Role::ALL.into_iter().find(|role| name == role.name()) {
        rest.remove(0);
        rest.push(OsString::from("--help"));
        return Ok(Route::Modern(DispatchRequest { role, args: rest }));
    }
    let asks_for_help = |token: &OsString| token == "--help" || token == "-h";
    #[cfg(feature = "dev-sample")]
    let sample = name == "sample";
    #[cfg(not(feature = "dev-sample"))]
    let sample = false;
    let registered = asks_for_help(&name) || sample || command.find_subcommand(&name).is_some();
    if !registered {
        return Err(unknown_help_subject(command, &name));
    }
    if rest.iter().any(asks_for_help) {
        return answer(Control::HelpHelp);
    }
    if let Some(extra) = rest.get(1) {
        let message = format!(
            "unexpected argument '{}': only a tool's help takes more than a command",
            extra.to_string_lossy()
        );
        return Err(usage_error(command, Some("help"), &message, &[]));
    }
    if name == "help" {
        return answer(Control::HelpHelp);
    }
    if name == "context" {
        return answer(Control::ContextHelp);
    }
    #[cfg(feature = "dev-sample")]
    if sample {
        return Ok(Route::Foundation(Request::Sample(SampleRequest {
            args: vec![OsString::from("--help")],
        })));
    }
    select_route(command, vec![name, OsString::from("--help")], 0, None)
}

/// The error for `winter help NAME` when NAME is no tool or launcher command.
fn unknown_help_subject(command: &mut Command, name: &OsStr) -> UsageError {
    let lossy = name.to_string_lossy();
    if is_option(name) {
        return unknown_option(command, "help", &lossy);
    }
    if Guide::named(name).is_some() {
        let message = format!("'{lossy}' is a guide; run 'winter context {lossy}'");
        return usage_error(command, Some("help"), &message, &[]);
    }
    let tips = close(&lossy, command_names(command).iter().map(String::as_str));
    usage_error(
        command,
        Some("help"),
        &format!("unknown command '{lossy}'"),
        &tips,
    )
}

/// An option that a command answered by its own route does not take: only `-h, --help`.
fn unknown_option(command: &mut Command, sub: &str, option: &str) -> UsageError {
    let tips = close(option, ["--help", "-h"]);
    usage_error(
        command,
        Some(sub),
        &format!("unknown option '{option}'"),
        &tips,
    )
}

/// The names root help lists: the tools, then the registered commands.
fn command_names(command: &Command) -> Vec<String> {
    TOOLS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .chain(
            command
                .get_subcommands()
                .map(|sub| sub.get_name().to_owned()),
        )
        .collect()
}

/// Routes `winter context [TOPIC]`.
fn context_route(command: &mut Command, rest: &[OsString]) -> Result<Route, UsageError> {
    let asks_for_help = |token: &OsString| token == "--help" || token == "-h";
    if let Some(option) = rest
        .iter()
        .find(|token| is_option(token) && !asks_for_help(token))
    {
        return Err(unknown_option(
            command,
            "context",
            &option.to_string_lossy(),
        ));
    }
    if rest.iter().any(asks_for_help) {
        return Ok(Route::Foundation(Request::Control(Control::ContextHelp)));
    }
    let guide = match rest {
        [] => Guide::Overview,
        [flag] if flag == "--help" || flag == "-h" => {
            return Ok(Route::Foundation(Request::Control(Control::ContextHelp)));
        }
        [topics] if topics == TOPICS_LISTING => {
            return Ok(Route::Foundation(Request::Control(Control::ContextTopics)));
        }
        [topic] => match Guide::named(topic) {
            Some(guide) => guide,
            None if is_option(topic) => {
                return Err(unknown_option(command, "context", &topic.to_string_lossy()));
            }
            None => {
                let lossy = topic.to_string_lossy();
                let names = Guide::TOPICS
                    .iter()
                    .map(|(_, name, _)| *name)
                    .chain([TOPICS_LISTING]);
                let tips = close(&lossy, names);
                let message = format!("unknown topic '{lossy}'");
                return Err(usage_error(command, Some("context"), &message, &tips));
            }
        },
        [_, extra, ..] => {
            let message = format!(
                "unexpected argument '{}': 'winter context' takes one topic",
                extra.to_string_lossy()
            );
            return Err(usage_error(command, Some("context"), &message, &[]));
        }
    };
    Ok(Route::Foundation(Request::Control(Control::Context(guide))))
}

/// The listing of every guide, one per line: the command that prints it and when to read it.
fn topics_text() -> String {
    let commands: Vec<String> = Guide::TOPICS
        .iter()
        .map(|(_, topic, _)| format!("winter context {topic}"))
        .collect();
    let width = commands.iter().map(String::len).max().unwrap_or(0);
    commands
        .iter()
        .zip(Guide::TOPICS)
        .map(|(command, (_, _, when))| format!("{command:<width$}  {when}\n"))
        .collect()
}

/// The text of a built-in guide, Markdown opening with its title.
fn guide_text(guide: Guide) -> String {
    match guide {
        Guide::Overview => {
            let mut text = String::from(
                "# Winter launcher guides\n\nRun `winter context <TOPIC>` to read one, and \
                 `winter context topics` to list them.\n\n",
            );
            for (_, topic, when) in Guide::TOPICS {
                text.push_str(&format!("- `{topic}`: {when}\n"));
            }
            text
        }
        Guide::Variables => format!(
            "# Environment variables\n\n\
             The launcher reads these. A tool it runs reads its own; see that tool's guides.\n\n\
             | Variable | Effect | When unset |\n\
             | --- | --- | --- |\n\
             | `{OFFLINE_VARIABLE}` | `1` keeps every command that inherits it from contacting a \
             release source, as `--offline` does; `0` or empty allows it, and any other value is \
             refused with exit 2 | Release sources are contacted |\n\
             | `XDG_CONFIG_HOME` | Holds your default versions in `winter/config.toml` | \
             `~/.config` |\n\
             | `XDG_CACHE_HOME` | Holds installed releases in `winter/versions`, and their locks | \
             `~/.cache` |\n\
             | `HOME` | Locates the two directories above when they are unset | Required then |\n\
             | `GITHUB_TOKEN` | Authenticates release lookups, raising GitHub's rate limit | \
             Lookups are anonymous |\n\
             | `HTTPS_PROXY`, `https_proxy` | The proxy for release lookups and downloads | No \
             proxy |\n\
             | `NO_PROXY`, `no_proxy` | The hosts reached without the proxy | Every host uses it |\n\
             | `SSL_CERT_FILE`, `SSL_CERT_DIR` | The certificates trusted for release sources | \
             The host's store |\n\
             | `WINTER_RELEASE_DOWNLOAD_URL` | Replaces the base of release downloads: an \
             `https://` URL, or `http://` on a loopback host | GitHub |\n\
             | `WINTER_RELEASE_API_URL` | Replaces the base of release lookups, as above | \
             GitHub's API |\n\
             | `WINTER_WORKSPACE_RELEASE_REPO`, `WINTER_HUB_RELEASE_REPO`, \
             `WINTER_RUNNER_RELEASE_REPO` | An `owner/repo` fork that an exact `winter install \
             <ROLE> <VERSION>` of that tool installs from, into its own cache home | The official \
             repository |\n\
             | `PATH` | Finds `uv`, which prepares a legacy workspace's Python environment | \
             Required for legacy commands |\n\
             | `UV_PROJECT_ENVIRONMENT` | Where a legacy workspace's Python environment and its \
             lock go, relative to the selected Python CLI's directory | `.venv` there |\n\n\
             The launcher sets `WINTER_INVOKED_AS` for the tool it runs. For a legacy command it \
             also sets `WINTER_INVOCATION_CWD`, `WINTER_LAUNCH_TIME`, `VIRTUAL_ENV` and `PATH`, \
             and removes `PYTHONHOME`. It reads none of these.\n"
        ),
        Guide::ExitCodes => String::from(
            "# Exit codes\n\n\
             Once the launcher has handed over to a tool, the tool's own exit code is the \
             launcher's: the tool replaces the launcher's process. The codes below are the ones \
             the launcher returns itself.\n\n\
             | Code | Means |\n\
             | --- | --- |\n\
             | `0` | The command did what was asked, including printing help or a guide |\n\
             | `1` | A version command failed or was refused: an install that could not finish, \
             a version that is still selected, a release it could not look up, or an invalid \
             configuration or cached entry that `list`, `use`, `current` or another version \
             command read, or a tool `which` cannot find; or a legacy workspace that is missing, \
             invalid or busy; or, for any command, a reply that could not be written to its \
             stream |\n\
             | `2` | The command line is wrong: an unknown command, option or topic, a value \
             the command does not accept, a missing argument, an invalid `WINTER_OFFLINE`, or a \
             legacy command that the workspace has not turned on |\n\
             | `126` | What a version command, a tool or a legacy command needs from this host could \
             not be read (`help` and `context` need none of it): \
             the working directory, an absolute `HOME`, or a clock after 1970. Or a tool could not \
             be started: an invalid configuration or component manifest, a release handoff this \
             launcher does not support, a cached release that is unusable, busy or changed, a \
             failed release lookup or download while starting it or for `run`, or a default that \
             `run` or first use could not save. Or a legacy environment could not be set up, its \
             configuration is invalid, or the process could not be replaced |\n\
             | `127` | Starting a tool, no version of it is selected, or the selected version is \
             not in the cache and was not installed, as offline; or the legacy Python executable \
             is not found. `which` and the version commands exit 1 for these instead |\n\
             | `128+N` | Preparing a legacy workspace was ended by signal `N` |\n\n\
             When preparing a legacy workspace fails with a code of its own, the launcher returns \
             that code.\n",
        ),
        Guide::Offline => format!(
            "# Offline\n\n\
             `winter --offline <COMMAND>` uses installed versions only: no release source is \
             contacted, and only cached releases are used.\n\n\
             `{OFFLINE_VARIABLE}=1` does the same for every command that inherits it; \
             `{OFFLINE_VARIABLE}` accepts `0` or `1`.\n\n\
             Give `--offline` before the command. The launcher removes it, so it never reaches \
             the tool.\n"
        ),
        Guide::Legacy => format!(
            "# Legacy commands\n\n\
             The launcher forwards these commands to the Python CLI of a legacy workspace, once \
             `.winter/config.toml` sets `enable-legacy-winter = true`:\n\n\
             {}\n\n\
             As the first argument, `--winter=PATH` runs the Python CLI from the source at `PATH`.\n\n\
             `winter init [ARG]...` bootstraps a legacy workspace here, without the opt-in.\n\n\
             `winter workspace` replaces these commands.\n",
            LEGACY_COMMANDS
                .iter()
                .map(|name| format!("- `{name}`"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

fn uninstall_route(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(matches) => {
            let matches = matches
                .subcommand_matches("uninstall")
                .expect("uninstall matched");
            Request::Manage(Management::Uninstall(
                *matches.get_one::<Role>("role").expect("role required"),
                matches
                    .get_one::<Version>("version")
                    .expect("version required")
                    .clone(),
            ))
        }
        Err(err) if err.kind() == ErrorKind::DisplayHelp => {
            Request::Control(Control::UninstallHelp)
        }
        Err(err) => return Err(clap_failure(command, Some("uninstall"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Reads the `install` subcommand and its arguments, `tokens` starting at its name.
fn install(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(matches) => {
            let named = matches.subcommand_matches("install").and_then(|matches| {
                let role = matches.get_one::<Role>("role").copied()?;
                Some(match matches.get_one::<Wanted>("version") {
                    Some(wanted) => InstallTarget::Named(role, wanted.clone()),
                    None => InstallTarget::Effective(role),
                })
            });
            Request::Install(named.unwrap_or(InstallTarget::SelectedRoles))
        }
        Err(err) if err.kind() == ErrorKind::DisplayHelp => Request::Control(Control::InstallHelp),
        Err(err) => return Err(clap_failure(command, Some("install"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Reads the `which` subcommand and its role, `tokens` starting at its name.
fn which_route(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(matches) => {
            let role = matches
                .subcommand_matches("which")
                .and_then(|matches| matches.get_one::<Role>("role").copied())
                .expect("which requires a role");
            Request::Manage(Management::Which(role))
        }
        Err(err) if err.kind() == ErrorKind::DisplayHelp => Request::Control(Control::WhichHelp),
        Err(err) => return Err(clap_failure(command, Some("which"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Reads the `list` subcommand, its optional role and `--available`, `tokens` starting at its
/// name.
fn list_route(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(matches) => {
            let matches = matches
                .subcommand_matches("list")
                .expect("the list subcommand matched");
            Request::Manage(Management::List {
                role: matches.get_one::<Role>("role").copied(),
                available: matches.get_flag("available"),
            })
        }
        Err(err) if err.kind() == ErrorKind::DisplayHelp => Request::Control(Control::ListHelp),
        Err(err) => return Err(clap_failure(command, Some("list"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Reads the `current` subcommand, `tokens` starting at its name.
fn current_route(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(_) => Request::Manage(Management::Current),
        Err(err) if err.kind() == ErrorKind::DisplayHelp => Request::Control(Control::CurrentHelp),
        Err(err) => return Err(clap_failure(command, Some("current"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Reads the `run` subcommand, `tokens` starting at its name. Only the tokens before the first
/// `--` are parsed; every token after it is the component's, unread. Without the delimiter only
/// the help is answered.
fn run_route(command: &mut Command, mut tokens: Vec<OsString>) -> Result<Route, UsageError> {
    let delimiter = tokens.iter().position(|token| token == "--");
    let tail = match delimiter {
        Some(index) => {
            let tail = tokens.split_off(index + 1);
            tokens.pop();
            Some(tail)
        }
        None => None,
    };
    let matches = match command.try_get_matches_from_mut(&tokens) {
        Ok(matches) => matches,
        Err(err) if err.kind() == ErrorKind::DisplayHelp => {
            return Ok(Route::Foundation(Request::Control(Control::RunHelp)));
        }
        Err(err) => return Err(clap_failure(command, Some("run"), &err)),
    };
    let Some(args) = tail else {
        let message = "the component arguments must follow '--', even when there are none";
        return Err(usage_error(command, Some("run"), message, &[]));
    };
    let matches = matches
        .subcommand_matches("run")
        .expect("the route is the run subcommand");
    let role = *matches
        .get_one::<Role>("role")
        .expect("run requires a role");
    let version = matches
        .get_one::<Version>("version")
        .expect("run requires a version")
        .clone();
    Ok(Route::Foundation(Request::Run(RunRequest {
        role,
        version,
        args,
    })))
}
/// Reads the `use` subcommand, its role and its choice, `tokens` starting at its name.
fn use_route(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(matches) => {
            let matches = matches
                .subcommand_matches("use")
                .expect("the use subcommand matched");
            let role = *matches
                .get_one::<Role>("role")
                .expect("use requires a role");
            let choice = match matches.get_one::<Wanted>("version") {
                Some(wanted) => Choice::Set(wanted.clone()),
                None => Choice::Clear,
            };
            Request::Manage(Management::Use { role, choice })
        }
        Err(err) if err.kind() == ErrorKind::DisplayHelp => Request::Control(Control::UseHelp),
        Err(err) => return Err(clap_failure(command, Some("use"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Reads the `update` subcommand, its optional role and `--check`, `tokens` starting at its
/// name.
fn update_route(command: &mut Command, tokens: &[OsString]) -> Result<Route, UsageError> {
    let request = match command.try_get_matches_from_mut(tokens) {
        Ok(matches) => {
            let matches = matches
                .subcommand_matches("update")
                .expect("the update subcommand matched");
            Request::Manage(Management::Update {
                role: matches.get_one::<Role>("role").copied(),
                check: matches.get_flag("check"),
            })
        }
        Err(err) if err.kind() == ErrorKind::DisplayHelp => Request::Control(Control::UpdateHelp),
        Err(err) => return Err(clap_failure(command, Some("update"), &err)),
    };
    Ok(Route::Foundation(request))
}

/// Lets the root parser read an option prefix that names no legacy command.
fn inspect(
    command: &mut Command,
    args: &[OsString],
    overridden: bool,
) -> Result<Route, UsageError> {
    let parsed = command.try_get_matches_from_mut(args);
    if let Ok(matches) = &parsed {
        // A platform command counts only at the leading position.
        if let Some(name) = matches.subcommand_name() {
            let message = format!("unexpected argument '{name}'");
            return Err(usage_error(command, None, &message, &[]));
        }
        if overridden {
            return Err(override_without_command(command));
        }
    }
    control(command, parsed).map(|control| Route::Foundation(Request::Control(control)))
}

fn is_legacy_command(token: &OsStr) -> bool {
    LEGACY_COMMANDS.iter().any(|name| token == *name)
}

/// A lone `-` is a value, not an option.
fn is_option(token: &OsStr) -> bool {
    matches!(token.as_bytes(), [b'-', _, ..])
}

fn reject_override(
    command: &mut Command,
    overridden: bool,
    token: &OsStr,
) -> Result<(), UsageError> {
    if !overridden {
        return Ok(());
    }
    let message = format!(
        "'--winter=PATH' selects a legacy source and cannot be used with '{}'",
        token.display()
    );
    Err(usage_error(command, None, &message, &[]))
}

fn override_without_command(command: &mut Command) -> UsageError {
    usage_error(
        command,
        None,
        "'--winter=PATH' needs a legacy command or 'init'",
        &[],
    )
}

/// Renders the reply for a control request.
pub fn control_reply(request: Control, identity: CliIdentity) -> Reply {
    let trimmed = |mut text: String| {
        text.truncate(text.trim_end_matches('\n').len());
        text.push('\n');
        text
    };
    let stdout = match request {
        Control::Help => trimmed(command(&identity).render_help().to_string()),
        Control::Version => command(&identity).render_version(),
        Control::InstallHelp => trimmed(subcommand_help(identity, "install")),
        Control::WhichHelp => trimmed(subcommand_help(identity, "which")),
        Control::ListHelp => trimmed(subcommand_help(identity, "list")),
        Control::RunHelp => trimmed(subcommand_help(identity, "run")),
        Control::UseHelp => trimmed(subcommand_help(identity, "use")),
        Control::CurrentHelp => trimmed(subcommand_help(identity, "current")),
        Control::UpdateHelp => trimmed(subcommand_help(identity, "update")),
        Control::UninstallHelp => trimmed(subcommand_help(identity, "uninstall")),
        Control::HelpHelp => trimmed(subcommand_help(identity, "help")),
        Control::ContextHelp => trimmed(subcommand_help(identity, "context")),
        Control::Context(guide) => guide_text(guide),
        Control::ContextTopics => topics_text(),
    };
    Reply {
        stdout: stdout.into_bytes(),
        stderr: Vec::new(),
        exit_code: 0,
    }
}

/// The help of a registered subcommand.
fn subcommand_help(identity: CliIdentity, name: &str) -> String {
    let mut command = command(&identity);
    // Building names the subcommand `winter <name>` in its usage line.
    command.build();
    command
        .find_subcommand_mut(name)
        .expect("the subcommand is registered")
        .render_help()
        .to_string()
}

/// Renders the answer of `which`: the native path bytes and a line feed, exit 0.
pub fn which_reply(executable: &Path) -> Reply {
    let mut stdout = executable.as_os_str().as_bytes().to_vec();
    stdout.push(b'\n');
    Reply {
        stdout,
        stderr: Vec::new(),
        exit_code: 0,
    }
}

/// Renders a retirement without implying that a committed removal was rolled back.
pub fn uninstall_reply(report: &UninstallReport, lock_wait: Duration) -> Reply {
    let role = report.role.name();
    let version = report.version.as_str();
    let mut stderr = String::new();
    if let Some((path, error)) = &report.warning {
        stderr.push_str(&format!(
            "winter: {} changed but durability is uncertain: {error}\n",
            path.display()
        ));
    }
    let (stdout, exit_code) = match &report.result {
        Ok(Removed::Absent) => (format!("{role} {version} already-absent\n"), 0),
        Ok(Removed::Detached) => (format!("{role} {version} removed\n"), 0),
        Ok(Removed::CleanupPending(path, error)) => {
            stderr.push_str(&format!("winter: cannot uninstall {role} {version}: removed; cleanup pending at {}: {error}\n", path.display()));
            (String::new(), 1)
        }
        Err(error) => {
            let detail = match error {
                UninstallError::Protected { effective, default } => {
                    let mut parts = Vec::new();
                    if let Some(selection) = effective
                        && !matches!(selection.source, SelectionSource::UserDefault { .. })
                    {
                        parts.push(format!(
                            "{} {}; edit {}",
                            source_kind(&selection.source),
                            selection.source.describe(),
                            selection.source.describe()
                        ));
                    }
                    if let Some(path) = default {
                        parts.push(format!(
                            "default {}; winter use {role} --clear",
                            path.display()
                        ));
                    }
                    format!("protected by {}", parts.join("; "))
                }
                UninstallError::Cache(CacheError::Busy(path))
                | UninstallError::Default(DefaultError::Busy(path)) => {
                    format!("{} busy after {:?}; retry", path.display(), lock_wait)
                }
                _ => error.to_string(),
            };
            stderr.push_str(&format!(
                "winter: cannot uninstall {role} {version}: {detail}\n"
            ));
            (String::new(), 1)
        }
    };
    Reply {
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
        exit_code,
    }
}

/// Renders the reply for a failed management command, exit 1, with nothing on stdout.
///
/// The line names the action and role, the selected version and its source file once one is
/// selected, and the cause. An uncached selection gains the install command that fetches it, as
/// for dispatch.
pub fn manage_failure_reply(
    request: &Management,
    error: DispatchError,
    inherited: &[(OsString, OsString)],
    access: ReleaseAccess,
) -> Reply {
    let action = request.action();
    let role = request
        .role()
        .expect("a failure of one role's selection names it")
        .name();
    let selection = match &error {
        DispatchError::NotCached { selection, .. }
        | DispatchError::InvalidManifest { selection, .. }
        | DispatchError::IncompatibleHandoff { selection, .. }
        | DispatchError::Cache { selection, .. }
        | DispatchError::Install { selection, .. }
        | DispatchError::Replacement { selection, .. } => Some(selection),
        DispatchError::NoSelection { .. } | DispatchError::InvalidConfig { .. } => None,
    };
    let detail = match &error {
        DispatchError::NoSelection { searched, .. } => {
            let mut detail = "no version is selected; searched:".to_owned();
            for file in searched {
                detail.push_str(&format!("\n  {}", file.display()));
            }
            detail
        }
        DispatchError::IncompatibleHandoff { .. } => {
            format!("{error}; this launcher supports {HANDOFF}")
        }
        _ => error.to_string(),
    };
    let mut stderr = match selection {
        Some(selection) => format!(
            "winter: cannot {action} {role} {} (from {}): {}\n",
            selection.version.as_str(),
            selection.source.describe(),
            detail.trim_end()
        ),
        None => format!("winter: cannot {action} {role}: {}\n", detail.trim_end()),
    };
    if let DispatchError::NotCached { selection, .. } = &error {
        let unset = present_repo_variable(selection.role, inherited);
        stderr.push_str(&install_hint(
            selection.role,
            &selection.version,
            unset.as_deref(),
            access,
        ));
    }
    Reply {
        stdout: Vec::new(),
        stderr: stderr.into_bytes(),
        exit_code: 1,
    }
}

/// The word a listing gives the file that selected a version.
fn source_kind(source: &SelectionSource) -> &'static str {
    match source {
        SelectionSource::Pin { .. } => "pin",
        SelectionSource::Directory { .. } => "directory",
        SelectionSource::UserDefault { .. } => "default",
        SelectionSource::Argument => "argument",
    }
}

fn installation_word(installation: &Installation) -> &'static str {
    match installation {
        Installation::Installed => "installed",
        Installation::Missing => "missing",
        Installation::Invalid(_) => "invalid",
    }
}

/// Renders a local listing, exit 0, or 1 when any role or entry failed.
///
/// Each role in turn: one row per version, highest first, as
/// `<role> <version> <installed|missing|invalid>[ default][ selected <pin|directory|default>
/// <file>]`; then `<role> - unselected` when no file selects a version, and `<role> none
/// installed` when the cache holds no entry of it. A failed role has no row and a
/// `winter: cannot list <role>: <cause>` line on stderr; an invalid entry keeps its row and adds
/// `winter: cannot list <role> <version>: <cause>`.
pub fn inventory_reply(report: &[RoleInventory]) -> Reply {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for inventory in report {
        let role = inventory.role.name();
        let listing = match &inventory.listing {
            Ok(listing) => listing,
            Err(error) => {
                stderr.extend(format!("winter: cannot list {role}: {error}\n").into_bytes());
                continue;
            }
        };
        for row in &listing.rows {
            let version = row.version.as_str();
            let mut line =
                format!("{role} {version} {}", installation_word(&row.installation)).into_bytes();
            if row.default {
                line.extend_from_slice(b" default");
            }
            if let Some(source) = &row.selected {
                line.extend(format!(" selected {}", source_kind(source)).into_bytes());
                if let Some(file) = source.file() {
                    line.push(b' ');
                    line.extend_from_slice(file.as_os_str().as_bytes());
                }
            }
            line.push(b'\n');
            stdout.extend(line);
            if let Installation::Invalid(cause) = &row.installation {
                stderr.extend(
                    format!("winter: cannot list {role} {version}: {cause}\n").into_bytes(),
                );
            }
        }
        if !listing.selected {
            stdout.extend(format!("{role} - unselected\n").into_bytes());
        }
        if !listing.installed {
            stdout.extend(format!("{role} none installed\n").into_bytes());
        }
    }
    let exit_code = u8::from(!stderr.is_empty());
    Reply {
        stdout,
        stderr,
        exit_code,
    }
}

/// Renders the effective selection of each role, exit 0, or 1 when any role or entry is invalid.
///
/// One row per role in role order: `<role> <version> <pin|directory|default> <file>
/// <installed|missing|invalid>`, or `<role> - unselected (first online run resolves latest
/// stable)`. A selection that cannot be read is `<role> - invalid` with `winter: cannot inspect
/// <role>: <cause>` on stderr, and an invalid entry adds `winter: cannot inspect <role>
/// <version>: <cause>`; neither stops the later roles.
pub fn current_reply(report: &[RoleCurrent]) -> Reply {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for row in report {
        let role = row.role.name();
        match &row.current {
            Err(error) => {
                stdout.extend(format!("{role} - invalid\n").into_bytes());
                stderr.extend(format!("winter: cannot inspect {role}: {error}\n").into_bytes());
            }
            Ok(Current::Unselected) => stdout.extend(
                format!("{role} - unselected (first online run resolves latest stable)\n")
                    .into_bytes(),
            ),
            Ok(Current::Selected {
                selection,
                installation,
            }) => {
                let version = selection.version.as_str();
                let mut line =
                    format!("{role} {version} {}", source_kind(&selection.source)).into_bytes();
                if let Some(file) = selection.source.file() {
                    line.push(b' ');
                    line.extend_from_slice(file.as_os_str().as_bytes());
                }
                line.extend(format!(" {}\n", installation_word(installation)).into_bytes());
                stdout.extend(line);
                if let Installation::Invalid(cause) = installation {
                    stderr.extend(
                        format!("winter: cannot inspect {role} {version}: {cause}\n").into_bytes(),
                    );
                }
            }
        }
    }
    let exit_code = u8::from(!stderr.is_empty());
    Reply {
        stdout,
        stderr,
        exit_code,
    }
}

/// The cause line of a failed release discovery of `role`, on `target` when the caller has one.
fn discovery_cause(role: &str, target: Option<&str>, error: &DiscoveryError) -> String {
    match error {
        DiscoveryError::OfflineCatalog => format!(
            "release information requires online access; omit --offline and unset \
             {OFFLINE_VARIABLE}"
        ),
        DiscoveryError::Catalog(error) => error.to_string(),
        DiscoveryError::NoStable => {
            let on = target.map_or_else(String::new, |target| format!(" for {target}"));
            format!("no stable {role} release{on}; inspect `winter list {role} --available`")
        }
    }
}

/// Renders the published releases of `role`, exit 0, or 1 on any failure.
///
/// One row per release, highest first, as `<role> <version> <stable|prerelease>[ installed|
/// invalid]`, or `<role> none available` for an empty collection. An invalid entry adds a
/// `winter: cannot list <role> <version>: <cause>` line. A failed listing writes nothing on
/// stdout: offline it says release information needs online access, and a catalog failure
/// names the repository, the page and its cause.
pub fn available_reply(role: Role, result: &Result<Vec<AvailableRow>, AvailableError>) -> Reply {
    let role = role.name();
    let rows = match result {
        Ok(rows) => rows,
        Err(error) => {
            let cause = match error {
                AvailableError::Discovery(error) => discovery_cause(role, None, error),
                error => error.to_string(),
            };
            return Reply {
                stdout: Vec::new(),
                stderr: format!("winter: cannot list {role}: {cause}\n").into_bytes(),
                exit_code: 1,
            };
        }
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    for row in rows {
        let version = row.published.version.as_str();
        let kind = if row.is_prerelease() {
            "prerelease"
        } else {
            "stable"
        };
        stdout.push_str(&format!("{role} {version} {kind}"));
        match &row.installation {
            Installation::Missing => {}
            installation => {
                stdout.push(' ');
                stdout.push_str(installation_word(installation));
            }
        }
        stdout.push('\n');
        if let Installation::Invalid(cause) = &row.installation {
            stderr.push_str(&format!("winter: cannot list {role} {version}: {cause}\n"));
        }
    }
    if rows.is_empty() {
        stdout.push_str(&format!("{role} none available\n"));
    }
    let exit_code = u8::from(!stderr.is_empty());
    Reply {
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
        exit_code,
    }
}

/// The notice that a release fetched for a launch was published but may not be durable yet,
/// worded as the install outcome words it. It is written before the launch goes on.
pub fn fetch_warning_notice(warning: &FetchWarning) -> Vec<u8> {
    format!(
        "winter: warning: installed {} {} but could not sync the cache directory: {}\n",
        warning.release.role.name(),
        warning.release.version.as_str(),
        warning.error
    )
    .into_bytes()
}
/// The stderr lines an ordinary invocation writes before its replacement, or before its failure:
/// each fetch warning in acquisition order, then the saved default and, when its publication is
/// not known to be durable, that uncertainty.
pub fn launch_notice(warnings: &[FetchWarning], saved: Option<&SavedDefault>) -> Vec<u8> {
    let mut notice: Vec<u8> = warnings.iter().flat_map(fetch_warning_notice).collect();
    if let Some(saved) = saved {
        notice.extend(
            format!(
                "winter: saved {} {} as your default\n",
                saved.role.name(),
                saved.version.as_str()
            )
            .into_bytes(),
        );
        if let Publication::CommittedWithWarning(path, error) = &saved.publication {
            notice.extend(
                format!(
                    "winter: {} changed but durability is uncertain: {error}\n",
                    path.display()
                )
                .into_bytes(),
            );
        }
    }
    notice
}

/// Renders the reply for an ordinary invocation that built no handoff: a dispatch failure as
/// [`dispatch_failure_reply`] renders it, or, exit 126, a first release that could not be named
/// or saved.
pub fn group_failure_reply(
    failure: LaunchFailure,
    inherited: &[(OsString, OsString)],
    access: ReleaseAccess,
    target: &str,
    lock_wait: Duration,
) -> Reply {
    let stderr = match failure {
        LaunchFailure::Dispatch(error) => return dispatch_failure_reply(error, inherited, access),
        LaunchFailure::Discovery { role, error } => {
            let name = role.name();
            let cause = match error {
                DiscoveryError::NoStable => discovery_cause(name, Some(target), &error),
                error => error.to_string(),
            };
            format!("winter: cannot run {name}: {cause}\n")
        }
        LaunchFailure::Save {
            role,
            version,
            error,
        } => {
            let retry = match &*error {
                DefaultError::Busy(_) => format!(", held for {} s; retry", lock_wait.as_secs()),
                _ => String::new(),
            };
            format!(
                "winter: cannot run {} {}: cannot save it as your default: {error}{retry}\n",
                role.name(),
                version.as_str()
            )
        }
    };
    Reply {
        stdout: Vec::new(),
        stderr: stderr.into_bytes(),
        exit_code: 126,
    }
}

/// The words naming the selection that still selects another version, and its file.
fn still_selected_by(selection: &Selection) -> String {
    format!(
        "{} still selected by {}{}",
        selection.version.as_str(),
        source_kind(&selection.source),
        selection
            .source
            .file()
            .map(|file| format!(" {}", file.display()))
            .unwrap_or_default()
    )
}

/// Renders a `use`: `<role> default <version>` or `<role> default cleared`, exit 0, or exit 1
/// with nothing on stdout when the default was left as it was.
///
/// Whether or not the file changed, a pin or directory selection hiding the default is named
/// on stderr, as is a fetch or a publication whose durability is uncertain; neither is a
/// failure. A failure names the role, and the version once known, with how to recover: the
/// install command of an offline miss, the listing to inspect after a competing change, and a
/// retry after a busy lock or a changed entry.
pub fn use_reply(
    report: &UseReport,
    inherited: &[(OsString, OsString)],
    access: ReleaseAccess,
    lock_wait: Duration,
) -> Reply {
    let role = report.role.name();
    let subject = match &report.version {
        Some(version) => format!("{role} {}", version.as_str()),
        None => role.to_owned(),
    };
    let mut stderr = Vec::new();
    for warning in &report.warnings {
        stderr.extend(fetch_warning_notice(warning));
    }
    let used = match &report.result {
        Ok(used) => used,
        Err(error) => {
            let cause = change_cause(
                report.role,
                report.target,
                error,
                inherited,
                access,
                lock_wait,
            );
            stderr.extend(format!("winter: cannot use {subject}: {cause}\n").into_bytes());
            return Reply {
                stdout: Vec::new(),
                stderr,
                exit_code: 1,
            };
        }
    };
    stderr.extend(write_notices(report.role, used).into_bytes());
    let stdout = match &report.version {
        Some(version) => format!("{role} default {}\n", version.as_str()),
        None => format!("{role} default cleared\n"),
    };
    Reply {
        stdout: stdout.into_bytes(),
        stderr,
        exit_code: 0,
    }
}

/// Renders an `update`: one line per role that succeeded, or `<role> no-default` or
/// `no defaults configured` when there is no default to judge.
///
/// stderr keeps role order: each role's fetch warnings, then either its failure line, or the
/// uncertain durability of its write and the pin or directory selection hiding the new default.
/// Exit 1 when any role failed, the successful lines staying.
pub fn update_reply(
    report: &UpdateReport,
    inherited: &[(OsString, OsString)],
    access: ReleaseAccess,
    lock_wait: Duration,
) -> Reply {
    let mut stdout = String::new();
    let mut stderr = Vec::new();
    let mut exit_code = 0;
    if report.roles.is_empty() {
        stdout = match report.role {
            Some(role) => format!("{} no-default\n", role.name()),
            None => "no defaults configured\n".to_owned(),
        };
    }
    for update in &report.roles {
        let role = update.role.name();
        for warning in &update.warnings {
            stderr.extend(fetch_warning_notice(warning));
        }
        match &update.result {
            Ok(UpdateOutcome::Available { default, latest }) => stdout.push_str(&format!(
                "{role} {} -> {} available\n",
                default.as_str(),
                latest.as_str()
            )),
            Ok(UpdateOutcome::UpToDate { default, latest }) => {
                let compared = if report.check {
                    format!(" latest-stable {}", latest.as_str())
                } else {
                    String::new()
                };
                stdout.push_str(&format!(
                    "{role} {}{compared} up-to-date\n",
                    default.as_str()
                ));
            }
            Ok(UpdateOutcome::Updated {
                default,
                latest,
                write,
            }) => {
                stdout.push_str(&format!(
                    "{role} {} -> {} updated\n",
                    default.as_str(),
                    latest.as_str()
                ));
                stderr.extend(write_notices(update.role, write).into_bytes());
            }
            Err(error) => {
                let candidate = update
                    .candidate
                    .as_ref()
                    .map(|version| format!(" {}", version.as_str()))
                    .unwrap_or_default();
                let cause = change_cause(
                    update.role,
                    report.target,
                    error,
                    inherited,
                    access,
                    lock_wait,
                );
                stderr.extend(
                    format!("winter: cannot update {role}{candidate}: {cause}\n").into_bytes(),
                );
                exit_code = 1;
            }
        }
    }
    Reply {
        stdout: stdout.into_bytes(),
        stderr,
        exit_code,
    }
}

/// The notices of a default that was saved or cleared: an uncertain publication, and the pin or
/// directory selection that still wins.
fn write_notices(role: Role, write: &DefaultWrite) -> String {
    let mut notices = String::new();
    if let Publication::CommittedWithWarning(path, error) = &write.publication {
        notices.push_str(&format!(
            "winter: {} changed but durability is uncertain: {error}\n",
            path.display()
        ));
    }
    if let Some(selection) = &write.overriding {
        notices.push_str(&format!(
            "winter: {} {}\n",
            role.name(),
            still_selected_by(selection)
        ));
    }
    notices
}

/// The cause of a failed change to `role`'s user default, with its recovery.
fn change_cause(
    role: Role,
    target: &str,
    error: &ChangeError,
    inherited: &[(OsString, OsString)],
    access: ReleaseAccess,
    lock_wait: Duration,
) -> String {
    let name = role.name();
    match error {
        // A change to a default says that discovery failed ahead of the catalog's own cause.
        ChangeError::Discovery(DiscoveryError::Catalog(_)) => error.to_string(),
        ChangeError::Discovery(error) => discovery_cause(name, Some(target), error),
        ChangeError::Commit(CommitError::Default(DefaultError::Stale)) => {
            format!("{name} default changed; inspect `winter list {name}` and retry")
        }
        ChangeError::Commit(CommitError::Default(DefaultError::Busy(_)))
        | ChangeError::Commit(CommitError::Ready(ReadyError::Cache {
            cause: CacheError::Busy(_),
            ..
        })) => format!("{error}, held for {} s; retry", lock_wait.as_secs()),
        ChangeError::Commit(CommitError::Ready(ReadyError::Missing { release })) => {
            let unset = present_repo_variable(release.role, inherited);
            let hint = install_hint(release.role, &release.version, unset.as_deref(), access);
            format!("{error}\n{}", hint.trim_end())
        }
        error => error.to_string(),
    }
}

/// Renders the reply for a failed sample handoff.
#[cfg(feature = "dev-sample")]
pub fn launch_failure_reply(error: LaunchError) -> Reply {
    let detail = match &error {
        LaunchError::MissingPath | LaunchError::RelativePath(_) => {
            format!("{error} (set {SAMPLE_PATH_ENV} to the sample's absolute path)")
        }
        LaunchError::Replacement { .. } => error.to_string(),
    };
    Reply {
        stdout: Vec::new(),
        stderr: format!("winter: development sample handoff failed: {detail}\n").into_bytes(),
        exit_code: 1,
    }
}

/// Renders the reply for a failed component dispatch: exit 127 when nothing is selected or
/// cached, 126 otherwise.
///
/// No selection gains a line naming `winter use`, which selects an installed version.
/// An uncached selection gains a second line naming the install command that fetches it. When
/// `inherited` holds the role's release repository variable, whatever its value, the command
/// unsets it so that it fetches into the cache dispatch searched. Offline, the line says to run
/// it with release access.
pub fn dispatch_failure_reply(
    error: DispatchError,
    inherited: &[(OsString, OsString)],
    access: ReleaseAccess,
) -> Reply {
    let selected = |selection: &Selection| {
        format!(
            "{} {} (from {})",
            selection.role.name(),
            selection.version.as_str(),
            selection.source.describe()
        )
    };
    let (subject, detail, exit_code) = match &error {
        DispatchError::NoSelection { role, searched } => {
            let mut detail = "no version is selected; searched:".to_owned();
            for file in searched {
                detail.push_str(&format!("\n  {}", file.display()));
            }
            (role.name().to_owned(), detail, 127)
        }
        DispatchError::NotCached { selection, dir } => (
            selection.role.name().to_owned(),
            format!(
                "version {} (from {}) is not cached; expected {}",
                selection.version.as_str(),
                selection.source.describe(),
                dir.display()
            ),
            127,
        ),
        DispatchError::InvalidConfig { role, .. } => {
            (role.name().to_owned(), error.to_string(), 126)
        }
        DispatchError::InvalidManifest { selection, .. }
        | DispatchError::Install { selection, .. }
        | DispatchError::Replacement { selection, .. } => {
            (selected(selection), error.to_string(), 126)
        }
        DispatchError::IncompatibleHandoff { selection, .. } => (
            selected(selection),
            format!("{error}; this launcher supports {HANDOFF}"),
            126,
        ),
        DispatchError::Cache { selection, cause } => {
            let retry = if matches!(cause, CacheError::Changed) {
                "; retry"
            } else {
                ""
            };
            (selected(selection), format!("{error}{retry}"), 126)
        }
    };
    let mut stderr = format!("winter: cannot run {subject}: {}\n", detail.trim_end());
    if let DispatchError::NoSelection { role, .. } = &error {
        stderr.push_str(&format!(
            "winter: select an installed version with `winter use {} <version>`\n",
            role.name()
        ));
    }
    if let DispatchError::NotCached { selection, .. } = &error {
        let unset = present_repo_variable(selection.role, inherited);
        stderr.push_str(&install_hint(
            selection.role,
            &selection.version,
            unset.as_deref(),
            access,
        ));
    }
    Reply {
        stdout: Vec::new(),
        stderr: stderr.into_bytes(),
        exit_code,
    }
}

/// The role's release repository variable when `inherited` holds it, whatever its value.
fn present_repo_variable(role: Role, inherited: &[(OsString, OsString)]) -> Option<String> {
    let key = repo_variable(role);
    inherited
        .iter()
        .any(|(name, _)| name == key.as_str())
        .then_some(key)
}

/// The line naming the install command that fetches `version` of `role` into the cache the
/// caller searched, first unsetting `unset` when given.
fn install_hint(
    role: Role,
    version: &Version,
    unset: Option<&str>,
    access: ReleaseAccess,
) -> String {
    let unset = unset.map_or_else(String::new, |key| format!("env -u {key} "));
    let command = format!("{unset}winter install {} {}", role.name(), version.as_str());
    match access {
        ReleaseAccess::Online => format!("winter: run `{command}` to fetch it\n"),
        ReleaseAccess::Offline => {
            format!("winter: run `{command}` without --offline or {OFFLINE_VARIABLE} to fetch it\n")
        }
    }
}

/// Renders the reply for a failed legacy launch. Every line names the legacy workspace.
///
/// A synchronizer killed by a signal exits 128 plus its number; a caller that re-raises the
/// signal instead reads it from the error before rendering.
pub fn legacy_failure_reply(error: LegacyError) -> Reply {
    let mut detail = error.to_string();
    let exit_code = match &error {
        LegacyError::Disabled { .. } => 2,
        LegacyError::NoWorkspace
        | LegacyError::MissingCli { .. }
        | LegacyError::InvalidSource { .. } => 1,
        LegacyError::InvalidConfig { .. } | LegacyError::Setup { .. } => 126,
        LegacyError::Busy { .. } => {
            detail.push_str("; retry after the active command or setup finishes");
            1
        }
        LegacyError::Sync { status, .. } => status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1),
        LegacyError::Replacement { source, .. } => match source.kind() {
            io::ErrorKind::NotFound => 127,
            _ => 126,
        },
    };
    let stderr: String = detail
        .trim_end()
        .lines()
        .map(|line| format!("winter: cannot run legacy workspace: {line}\n"))
        .collect();
    Reply {
        stdout: Vec::new(),
        stderr: stderr.into_bytes(),
        exit_code,
    }
}

/// Renders the reply for an install: one outcome line per role on stdout, and on stderr a
/// diagnostic per failed role and unsynced publication, in role order. Exit 1 when a role
/// failed or nothing was selected. A role whose version was not resolved has `-` for it. After
/// an explicit latest, a notice names the selection that still selects another version.
///
/// A release an offline install could not find gains a line naming the install command to run
/// with release access. When `inherited` holds the role's release repository variable,
/// whatever its value, the command unsets it so that it fetches into the same cache.
pub fn install_reply(report: InstallReport, inherited: &[(OsString, OsString)]) -> Reply {
    render_install(report, |role| present_repo_variable(role, inherited))
}

fn render_install(report: InstallReport, unset: impl Fn(Role) -> Option<String>) -> Reply {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code = 0;
    for entry in &report.results {
        let role = entry.role.name();
        let version = entry.version.as_ref().map_or("-", Version::as_str);
        // A version that was not resolved has none to name.
        let subject = match &entry.version {
            Some(version) => format!("{role} {}", version.as_str()),
            None => role.to_owned(),
        };
        let (outcome, cause) = match &entry.result {
            Ok(InstallOutcome::Fetched { sync_warning }) => {
                if let Some(error) = sync_warning {
                    stderr.push_str(&format!(
                        "winter: warning: installed {subject} but could not sync the cache \
                         directory: {error}\n"
                    ));
                }
                ("fetched", None)
            }
            Ok(InstallOutcome::AlreadyPresent) => ("already-present", None),
            Err(InstallFailure::Install(error)) => ("failed", Some(error.to_string())),
            Err(InstallFailure::Config(error)) => ("failed", Some(error.to_string())),
            Err(InstallFailure::Discovery {
                role,
                target,
                error,
            }) => (
                "failed",
                Some(discovery_cause(role.name(), Some(target), error)),
            ),
        };
        stdout.push_str(&format!("{role} {version} {outcome}\n"));
        if let Some(cause) = cause {
            exit_code = 1;
            stderr.push_str(&format!(
                "winter: cannot install {subject}: {}\n",
                cause.trim_end()
            ));
        }
        if let Err(InstallFailure::Install(InstallError::Source {
            release,
            cause: SourceError::Offline,
        })) = &entry.result
        {
            let unset = unset(release.role);
            stderr.push_str(&install_hint(
                release.role,
                &release.version,
                unset.as_deref(),
                ReleaseAccess::Offline,
            ));
        }
    }
    if let Some(selection) = &report.still_selected {
        for entry in &report.results {
            if let Some(installed) = &entry.version
                && entry.role == selection.role
            {
                stderr.push_str(&format!(
                    "winter: installed {} {}; {}\n",
                    entry.role.name(),
                    installed.as_str(),
                    still_selected_by(selection)
                ));
            }
        }
    }
    if let Some(searched) = &report.unselected {
        exit_code = 1;
        stderr.push_str("winter: cannot install: no version is selected; searched:");
        for file in searched {
            stderr.push_str(&format!("\n  {}", file.display()));
        }
        stderr.push('\n');
    }
    Reply {
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
        exit_code,
    }
}

/// Renders [`install_reply`] for a request rehearsed from `fork` into its cache `home`, led on
/// stderr by the line that names both. The install command an offline miss names keeps the
/// fork's variable, which selects that cache again.
pub fn rehearsal_reply(fork: &ReleaseFork, home: &Path, report: InstallReport) -> Reply {
    let mut reply = render_install(report, |_| None);
    let mut stderr = format!(
        "winter: {} rehearsal from {}; XDG_CACHE_HOME={}\n",
        fork.role().name(),
        fork.repository(),
        home.display()
    )
    .into_bytes();
    stderr.append(&mut reply.stderr);
    reply.stderr = stderr;
    reply
}

/// Renders the reply for a rehearsal variable that is not `owner/repo`, naming the variable and
/// never its value. `version` is that of the named release.
pub fn invalid_release_repo_reply(error: InvalidReleaseRepo, version: &Version) -> Reply {
    let subject = format!("{} {}", error.role().name(), version.as_str());
    Reply {
        stdout: format!("{subject} failed\n").into_bytes(),
        stderr: format!("winter: cannot install {subject}: {error}\n").into_bytes(),
        exit_code: 1,
    }
}

/// Renders the reply for a usage error.
pub fn usage_reply(error: UsageError) -> Reply {
    Reply {
        stdout: Vec::new(),
        stderr: error.0.into_bytes(),
        exit_code: 2,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;
    use std::process::ExitStatus;

    use super::*;
    use crate::versions::EntryFault;

    const ID: CliIdentity = CliIdentity {
        version: "9.8.7-test",
    };

    fn argv(args: &[&str]) -> Vec<OsString> {
        std::iter::once("winter")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect()
    }

    fn parse(argv: Vec<OsString>) -> Result<Request, UsageError> {
        match classify(argv, &ID)?.route {
            Route::Foundation(request) => Ok(request),
            other => panic!("expected a foundation route, got {other:?}"),
        }
    }

    fn help_for(argv: Vec<OsString>) -> Reply {
        let Request::Control(c) = parse(argv).unwrap() else {
            panic!("expected a control request");
        };
        control_reply(c, ID)
    }

    #[test]
    fn bare_short_and_long_help_are_identical() {
        let bare = help_for(argv(&[]));
        for args in [&["-h"][..], &["--help"][..], &["--"][..]] {
            assert_eq!(parse(argv(args)).unwrap(), Request::Control(Control::Help));
            assert_eq!(help_for(argv(args)), bare);
        }
        assert!(bare.stdout.ends_with(b"\n") && !bare.stdout.ends_with(b"\n\n"));
        assert!(bare.stderr.is_empty());
        assert_eq!(bare.exit_code, 0);
    }

    /// The root help of a production build, byte for byte.
    const ROOT_HELP: &str = "\
Run the Winter tools and manage their versions

Usage: winter [OPTIONS] <COMMAND> [ARG]...

Tools:
  workspace  Manage a Winter workspace: repositories, environments, services
  hub        Steer a fleet of coding agents through its hub
  runner     Operate the machine that runs a fleet's agents

Versions:
  install    Install a version of a tool, or every version selected here
  use        Set or clear your default version of a tool
  update     Move your default versions to the latest stable releases
  current    Show the version of each tool that runs here, and why
  list       List installed versions, or the releases available for a tool
  which      Print the path of the executable a tool runs here
  run        Run one exact version of a tool, whatever is selected
  uninstall  Remove an installed version that is not selected

Help:
  help       Show the help of a command
  context    Read built-in guides by topic

Options:
      --offline  Use installed versions only; give it before the command [env: WINTER_OFFLINE]
  -v, --verbose  Report what the launcher does on stderr; give it before the command
  -h, --help     Print help
  -V, --version  Print version

Run 'winter <COMMAND> --help' for a command's details.
";

    /// The root help this build prints: a development build adds its group before `Help:`.
    fn expected_root_help() -> String {
        #[cfg(feature = "dev-sample")]
        return ROOT_HELP.replace(
            "Help:\n",
            "Development:\n  sample     Replace this process with the development sample\n\nHelp:\n",
        );
        #[cfg(not(feature = "dev-sample"))]
        ROOT_HELP.to_owned()
    }

    #[test]
    fn every_spelling_prints_the_root_help_byte_for_byte() {
        for args in [&[][..], &["-h"], &["--help"], &["help"]] {
            assert_eq!(parse(argv(args)).unwrap(), Request::Control(Control::Help));
            let reply = help_for(argv(args));
            assert_eq!(
                String::from_utf8(reply.stdout).unwrap(),
                expected_root_help()
            );
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
        }
        for banned in [
            "enable-legacy-winter",
            "winter init",
            "--winter=PATH",
            "Python",
        ] {
            assert!(!ROOT_HELP.contains(banned), "unexpected {banned}");
        }
        for name in LEGACY_COMMANDS {
            assert!(
                !ROOT_HELP
                    .lines()
                    .any(|line| line.starts_with(&format!("  {name} "))),
                "unexpected {name}"
            );
        }
    }

    #[test]
    fn help_names_a_command_and_hands_a_tool_its_rest() {
        assert_eq!(
            parse(argv(&["help", "install"])).unwrap(),
            Request::Control(Control::InstallHelp)
        );
        assert_eq!(
            parse(argv(&["help", "uninstall"])).unwrap(),
            Request::Control(Control::UninstallHelp)
        );
        for args in [&["help", "help"][..], &["help", "-h"], &["help", "--help"]] {
            assert_eq!(
                parse(argv(args)).unwrap(),
                Request::Control(Control::HelpHelp)
            );
        }
        for args in [
            &["help", "context"][..],
            &["context", "-h"],
            &["context", "--help"],
        ] {
            assert_eq!(
                parse(argv(args)).unwrap(),
                Request::Control(Control::ContextHelp)
            );
        }
        for (control, usage) in [
            (Control::HelpHelp, "Usage: winter help [COMMAND [ARG]...]"),
            (Control::ContextHelp, "Usage: winter context [TOPIC]"),
        ] {
            let text = String::from_utf8(control_reply(control, ID).stdout).unwrap();
            assert!(text.contains(usage), "{text}");
        }
        let guide_hint = classify(argv(&["help", "offline"]), &ID)
            .unwrap_err()
            .to_string();
        assert!(
            guide_hint.contains("winter context offline"),
            "{guide_hint}"
        );
        let classification =
            classify(argv(&["--offline", "help", "workspace", "env"]), &ID).unwrap();
        assert!(classification.offline);
        assert_eq!(
            classification.route,
            Route::Modern(DispatchRequest {
                role: Role::Workspace,
                args: vec!["env".into(), "--help".into()],
            })
        );
        assert_eq!(
            classify(argv(&["help", "hub"]), &ID).unwrap().route,
            Route::Modern(DispatchRequest {
                role: Role::Hub,
                args: vec!["--help".into()],
            })
        );
        for args in [
            &["help", "ws"][..],
            &["help", "bogus"],
            &["help", "install", "extra"],
            &["--winter=x", "help"],
        ] {
            assert!(classify(argv(args), &ID).is_err(), "{args:?}");
        }
    }

    #[test]
    fn context_prints_an_overview_and_one_guide_per_topic() {
        let guide = |args: &[&str]| String::from_utf8(help_for(argv(args)).stdout).unwrap();
        let overview = guide(&["context"]);
        assert!(overview.starts_with("# "), "{overview}");
        for (_, topic, _) in Guide::TOPICS {
            assert!(overview.contains(&format!("`{topic}`")), "{overview}");
            assert!(guide(&["context", topic]).starts_with("# "));
        }
        let offline = guide(&["context", "offline"]);
        for want in [
            "--offline",
            "WINTER_OFFLINE",
            "`0` or `1`",
            "cached",
            "never reaches",
        ] {
            assert!(offline.contains(want), "missing {want}: {offline}");
        }
        let legacy = guide(&["context", "legacy"]);
        for want in [
            "enable-legacy-winter = true",
            ".winter/config.toml",
            "--winter=PATH",
            "winter init",
            "`winter workspace` replaces",
        ] {
            assert!(legacy.contains(want), "missing {want}: {legacy}");
        }
        for args in [
            &["context", "bogus"][..],
            &["context", "offline", "extra"],
            &["--winter=x", "context"],
        ] {
            assert!(classify(argv(args), &ID).is_err(), "{args:?}");
        }
        assert!(
            !is_legacy_command(OsStr::new("help")) && !is_legacy_command(OsStr::new("context"))
        );
    }

    #[test]
    fn legacy_guide_lists_exactly_the_forwarded_names() {
        let text = guide_text(Guide::Legacy);
        let listed: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("- `")?.strip_suffix('`'))
            .collect();
        assert_eq!(listed, LEGACY_COMMANDS, "{text}");
    }

    fn usage_text(args: &[&str]) -> String {
        let reply = usage_reply(classify(argv(args), &ID).expect_err(&format!("{args:?}")));
        assert!(reply.stdout.is_empty());
        assert_eq!(reply.exit_code, 2);
        String::from_utf8(reply.stderr).unwrap()
    }

    #[test]
    fn a_mistyped_tool_is_suggested_and_never_run() {
        assert_eq!(
            usage_text(&["wrkspace"]),
            "error: unknown command 'wrkspace'\n\
             tip: did you mean 'workspace'?\n\
             Usage: winter [OPTIONS] <COMMAND> [ARG]...\n\
             For help, run 'winter --help'.\n"
        );
        assert_eq!(
            usage_text(&["instal", "hub"]),
            "error: unknown command 'instal'\n\
             tip: did you mean 'install'?\n\
             Usage: winter [OPTIONS] <COMMAND> [ARG]...\n\
             For help, run 'winter --help'.\n"
        );
    }

    #[test]
    fn nothing_close_leaves_the_tip_out() {
        assert_eq!(
            usage_text(&["zzzzzzzz"]),
            "error: unknown command 'zzzzzzzz'\n\
             Usage: winter [OPTIONS] <COMMAND> [ARG]...\n\
             For help, run 'winter --help'.\n"
        );
    }

    #[test]
    fn usage_errors_name_the_subcommand_usage_and_help() {
        assert_eq!(
            usage_text(&["list", "hbu"]),
            "error: invalid value 'hbu' for '[ROLE]'\n\
             tip: did you mean 'hub'?\n\
             Usage: winter list [OPTIONS] [ROLE]\n\
             For help, run 'winter list --help'.\n"
        );
        for (args, sub) in [
            (&["use", "hub", "lates"][..], "use"),
            (&["use", "hub", "latset"], "use"),
            (&["install", "hub", "lastest"], "install"),
        ] {
            let text = usage_text(args);
            assert!(text.starts_with("error: invalid value '"), "{text}");
            assert!(text.contains("\ntip: did you mean 'latest'?\n"), "{text}");
            assert!(text.ends_with(&format!("For help, run 'winter {sub} --help'.\n")));
        }
        assert!(!usage_text(&["use", "hub", "9"]).contains("tip:"));
        assert_eq!(
            usage_text(&["install", "--hlep"]),
            "error: unknown option '--hlep'\n\
             tip: did you mean '--help'?\n\
             Usage: winter install [ROLE] [VERSION]\n\
             For help, run 'winter install --help'.\n"
        );
        assert_eq!(
            usage_text(&["--oflfine", "install"]),
            "error: unknown option '--oflfine'\n\
             tip: did you mean '--offline'?\n\
             Usage: winter [OPTIONS] <COMMAND> [ARG]...\n\
             For help, run 'winter --help'.\n"
        );
        assert_eq!(
            usage_text(&["context", "oflfine"]),
            "error: unknown topic 'oflfine'\n\
             tip: did you mean 'offline'?\n\
             Usage: winter context [TOPIC]\n\
             For help, run 'winter context --help'.\n"
        );
        let run = usage_text(&["run", "hub", "1.0.0"]);
        assert!(
            run.starts_with("error: the component arguments must follow '--'"),
            "{run}"
        );
        assert!(
            run.ends_with("For help, run 'winter run --help'.\n"),
            "{run}"
        );
    }

    #[test]
    fn every_usage_error_has_the_shared_form() {
        for args in [
            &["--bogus"][..],
            &["use", "hub"],
            &["use", "hub", "1.0.0", "--clear"],
            &["uninstall", "hub", "nope"],
            &["which"],
            &["help", "bogus"],
            &["help", "offline"],
            &["context", "a", "b"],
            &["--winter=x", "list"],
            &["--winter="],
        ] {
            let text = usage_text(args);
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines[0].starts_with("error: "), "{args:?}: {text}");
            assert!(
                lines[lines.len() - 2].starts_with("Usage: winter"),
                "{args:?}: {text}"
            );
            assert!(
                lines[lines.len() - 1].starts_with("For help, run 'winter"),
                "{args:?}: {text}"
            );
            assert!(!text.contains("For more information"), "{args:?}: {text}");
        }
    }

    #[test]
    fn a_legacy_name_still_routes_to_the_legacy_cli() {
        for name in LEGACY_COMMANDS {
            let route = classify(argv(&[name]), &ID).expect(name).route;
            assert!(matches!(route, Route::Legacy(_)), "{name}: {route:?}");
        }
    }

    #[test]
    fn context_topics_lists_each_guide_with_its_command() {
        let text = String::from_utf8(help_for(argv(&["context", "topics"])).stdout).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), Guide::TOPICS.len(), "{text}");
        for ((_, topic, when), line) in Guide::TOPICS.iter().zip(&lines) {
            let (command, rest) = line.split_once("  ").expect("two columns");
            assert_eq!(command, format!("winter context {topic}"));
            assert_eq!(rest.trim_start(), *when);
        }
        for topic in ["variables", "exit-codes"] {
            assert!(Guide::named(OsStr::new(topic)).is_some(), "{topic}");
        }
    }

    #[test]
    fn the_variables_guide_names_every_variable_the_launcher_reads() {
        let text = guide_text(Guide::Variables);
        for variable in [
            OFFLINE_VARIABLE,
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "HOME",
            "GITHUB_TOKEN",
            "HTTPS_PROXY",
            "NO_PROXY",
            "SSL_CERT_FILE",
            "WINTER_RELEASE_DOWNLOAD_URL",
            "WINTER_RELEASE_API_URL",
            "PATH",
        ] {
            assert!(
                text.contains(&format!("`{variable}`")),
                "{variable}: {text}"
            );
        }
        for role in Role::ALL {
            let variable = repo_variable(role);
            assert!(text.contains(&format!("`{variable}`")), "{variable}");
        }
    }

    /// Every variable name the launcher's code spells out, outside its tests.
    fn spelled_variables() -> Vec<String> {
        let sources = [
            include_str!("capture.rs"),
            include_str!("cli.rs"),
            include_str!("dispatch.rs"),
            include_str!("exec_image.rs"),
            include_str!("install.rs"),
            include_str!("install/github.rs"),
            include_str!("install/cache.rs"),
            include_str!("legacy.rs"),
            include_str!("legacy/uv.rs"),
            include_str!("legacy/venv.rs"),
            include_str!("process.rs"),
            include_str!("selection.rs"),
            include_str!("versions.rs"),
            include_str!("versions/defaults.rs"),
            include_str!("../../cli/src/main.rs"),
        ];
        let mut names = Vec::new();
        for source in sources {
            let code = source.split("#[cfg(test)]").next().unwrap_or_default();
            for piece in code.split('"').skip(1).step_by(2) {
                let is_name = piece.len() > 2
                    && piece.contains('_')
                    && piece
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    || ["HOME", "PATH"].contains(&piece);
                if is_name && !names.iter().any(|name| name == piece) {
                    names.push(piece.to_owned());
                }
            }
        }
        names
    }

    #[test]
    fn the_variables_guide_names_every_variable_the_code_spells() {
        // Set for a child and never read, or a compile-time input.
        const NOT_READ: [&str; 6] = [
            "WINTER_INVOKED_AS",
            "WINTER_INVOCATION_CWD",
            "WINTER_LAUNCH_TIME",
            "PYTHONHOME",
            "VIRTUAL_ENV",
            "CARGO_PKG_VERSION",
        ];
        let text = guide_text(Guide::Variables);
        let names = spelled_variables();
        assert!(
            names.iter().any(|name| name == "UV_PROJECT_ENVIRONMENT"),
            "{names:?}"
        );
        for name in names {
            if NOT_READ.contains(&name.as_str()) || name == "WINTER_TARGET" {
                continue;
            }
            assert!(
                text.contains(&format!("`{name}`")),
                "the variables guide omits {name}"
            );
        }
    }

    #[test]
    fn the_exit_codes_guide_covers_the_launcher_codes_and_the_tools() {
        let text = guide_text(Guide::ExitCodes);
        for code in ["`0`", "`1`", "`2`", "`126`", "`127`", "`128+N`"] {
            assert!(text.contains(code), "{code}: {text}");
        }
        assert!(text.contains("tool's own exit code"), "{text}");
    }

    #[test]
    fn help_of_an_unknown_command_is_an_error_even_with_help_asked() {
        for args in [
            &["help", "wrkspace"][..],
            &["help", "wrkspace", "-h"],
            &["help", "wrkspace", "--help"],
        ] {
            let text = usage_text(args);
            assert!(
                text.starts_with(
                    "error: unknown command 'wrkspace'\ntip: did you mean 'workspace'?\n"
                ),
                "{text}"
            );
        }
        assert_eq!(
            parse(argv(&["help", "install", "--help"])).unwrap(),
            Request::Control(Control::HelpHelp)
        );
        assert_eq!(
            parse(argv(&["help", "-h"])).unwrap(),
            Request::Control(Control::HelpHelp)
        );
        assert!(
            usage_text(&["help", "help", "bogus"])
                .starts_with("error: unexpected argument 'bogus'")
        );
        assert!(
            usage_text(&["--verbose=1", "current"])
                .starts_with("error: '--verbose' takes no value, but was given '1'\n")
        );
    }

    #[test]
    fn clap_wording_never_reaches_stderr() {
        assert!(
            usage_text(&["--offline=1", "install"])
                .starts_with("error: '--offline' takes no value, but was given '1'\n")
        );
        assert!(usage_text(&["--", "wrkspace"]).contains("\ntip: did you mean 'workspace'?\n"));
        let utf8 = usage_reply(
            classify(
                [
                    OsString::from("winter"),
                    "install".into(),
                    OsString::from_vec(vec![0xff]),
                ],
                &ID,
            )
            .unwrap_err(),
        );
        assert!(
            String::from_utf8_lossy(&utf8.stderr)
                .starts_with("error: an argument is not valid UTF-8\n")
        );
        assert_eq!(
            parse(argv(&["context", "topics", "--help"])).unwrap(),
            Request::Control(Control::ContextHelp)
        );
        assert!(
            usage_text(&["context", "--hlep", "--help"])
                .starts_with("error: unknown option '--hlep'\n")
        );
    }

    #[test]
    fn single_letter_options_get_no_unrelated_tip_and_repeats_are_named() {
        let text = usage_text(&["-x"]);
        assert!(
            text.starts_with("error: unknown option '-x'\nUsage:"),
            "{text}"
        );
        let text = usage_text(&["list", "hub", "--available", "--available"]);
        assert!(
            text.starts_with("error: '--available' is given more than once\n"),
            "{text}"
        );
    }

    #[test]
    fn help_of_a_guide_names_its_context_command() {
        for (_, topic, _) in Guide::TOPICS {
            let text = usage_text(&["help", topic]);
            assert!(
                text.contains(&format!("run 'winter context {topic}'")),
                "{text}"
            );
        }
    }

    // The checker owns quoting, comments, prompt removal and physical-line continuations.
    // Only its argv output goes to the launcher parser; no example is dispatched.
    fn check_help_example(owner: &str, examples: &str) -> Result<usize, String> {
        let output = std::process::Command::new("python3")
            .args([
                "-I",
                "-c",
                r#"import json, runpy, sys
split = runpy.run_path(sys.argv[1])["example_invocations"]
print(json.dumps(list(split(sys.argv[2].split("\n")))))"#,
            ])
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/cli-conformance.py"
            ))
            .arg(examples)
            .output()
            .expect("run checker tokenizer");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        type Invocation = (String, Option<Vec<String>>, Option<String>);
        let lines: Vec<Invocation> =
            serde_json::from_slice(&output.stdout).expect("tokenizer output");
        for (text, words, error) in &lines {
            let words = words
                .as_ref()
                .ok_or_else(|| error.clone().expect("lexical error"))?;
            check_example_args(owner, words).map_err(|error| format!("{text}: {error}"))?;
        }
        Ok(lines.len())
    }

    fn check_example_args(owner: &str, words: &[String]) -> Result<(), String> {
        let mut args = words.iter().map(String::as_str);
        if args.next() != Some("winter") {
            return Err("expected winter executable".into());
        }
        let mut args = args.skip_while(|arg| matches!(*arg, "--offline" | "--verbose" | "-v"));
        if args.next() != Some(owner) {
            return Err(format!("expected winter {owner}"));
        }
        let classification =
            classify(words.iter().map(OsString::from), &ID).map_err(|err| format!("{err:?}"))?;
        if !example_route_matches(owner, &args.collect::<Vec<_>>(), &classification.route) {
            return Err(format!("unexpected {owner} route: {classification:?}"));
        }
        Ok(())
    }

    fn example_route_matches(owner: &str, args: &[&str], route: &Route) -> bool {
        match route {
            Route::Foundation(request) => match request {
                Request::Install(_) => owner == "install",
                Request::Run(_) => owner == "run",
                Request::Manage(action) => {
                    owner
                        == match action {
                            Management::Which(_) => "which",
                            Management::List { .. } => "list",
                            Management::Use { .. } => "use",
                            Management::Current => "current",
                            Management::Update { .. } => "update",
                            Management::Uninstall(..) => "uninstall",
                        }
                }
                Request::Control(Control::Context(_) | Control::ContextTopics) => {
                    owner == "context"
                }
                Request::Control(control) if owner == "help" => match control {
                    Control::Help => args.is_empty(),
                    Control::InstallHelp => args == ["install"],
                    Control::WhichHelp => args == ["which"],
                    Control::ListHelp => args == ["list"],
                    Control::RunHelp => args == ["run"],
                    Control::UseHelp => args == ["use"],
                    Control::CurrentHelp => args == ["current"],
                    Control::UpdateHelp => args == ["update"],
                    Control::UninstallHelp => args == ["uninstall"],
                    Control::HelpHelp => args == ["help"],
                    Control::ContextHelp => args == ["context"],
                    _ => false,
                },
                _ => false,
            },
            Route::Modern(dispatch) if owner == dispatch.role.name() => dispatch
                .args
                .iter()
                .map(OsString::as_os_str)
                .eq(args.iter().copied().map(OsStr::new)),
            Route::Modern(dispatch) => {
                owner == "help"
                    && args.first() == Some(&dispatch.role.name())
                    && dispatch.args.iter().map(OsString::as_os_str).eq(args[1..]
                        .iter()
                        .copied()
                        .chain(["--help"])
                        .map(OsStr::new))
            }
            Route::Legacy(_) => false,
        }
    }

    #[test]
    fn help_example_rejects_conflicting_choices() {
        assert!(check_help_example("use", "winter use hub latest --clear").is_err());
    }

    #[test]
    fn help_example_rejects_valid_but_wrong_routes() {
        assert!(check_help_example("use", "winter install hub latest").is_err());
        assert!(check_help_example("use", "winter use --help").is_err());
        let route = classify(argv(&["help", "hub", "env"]), &ID).unwrap().route;
        assert!(!example_route_matches(
            "help",
            &["workspace", "env"],
            &route
        ));
    }

    #[test]
    fn help_example_preserves_shell_quoting() {
        check_help_example("use", "winter use 'hub' \"latest\"").unwrap();
        assert_eq!(
            check_help_example(
                "use",
                "$ winter use hub \\\n    latest # release\nwinter use hub latest"
            )
            .unwrap(),
            2
        );
        check_help_example("help", "winter help workspace 'two words' ''").unwrap();
        check_help_example("workspace", "winter workspace 'two words' ''").unwrap();
        assert!(check_help_example("help", "winter help workspace 'open").is_err());
    }

    #[test]
    fn help_examples_parse_as_written() {
        fn visit(command: &mut Command) -> usize {
            let text = command.render_help().to_string();
            let mut count = 0;
            if let Some((_, examples)) = text.split_once("Examples:\n") {
                count = check_help_example(command.get_name(), examples).unwrap();
            }
            count + command.get_subcommands_mut().map(visit).sum::<usize>()
        }
        let mut root = command(&ID);
        root.build();
        assert!(visit(&mut root) > 0);
    }

    #[cfg(not(feature = "dev-sample"))]
    #[test]
    fn help_content_is_production_only() {
        let text = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
        for banned in ["sample", "Development", "\x1b"] {
            assert!(!text.contains(banned), "unexpected {banned}");
        }
        assert!(text.lines().all(|l| l.chars().count() <= 100));
    }

    #[test]
    fn version_uses_injected_identity() {
        for flag in ["-V", "--version"] {
            let Request::Control(c) = parse(argv(&[flag])).unwrap() else {
                panic!("expected a control request");
            };
            assert_eq!(c, Control::Version);
            let reply = control_reply(c, ID);
            assert_eq!(reply.stdout, b"winter 9.8.7-test\n");
            assert!(reply.stderr.is_empty());
            assert_eq!(reply.exit_code, 0);
        }
        assert_ne!(ID.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn argv0_is_ignored() {
        let expected = help_for(argv(&[]));
        let elsewhere = vec![OsString::from("/elsewhere/not-winter")];
        let non_utf8 = vec![OsString::from_vec(vec![0xff, 0xfe])];
        assert_eq!(help_for(elsewhere), expected);
        assert_eq!(help_for(non_utf8), expected);
        assert!(
            String::from_utf8(expected.stdout)
                .unwrap()
                .contains("Usage: winter")
        );
    }

    #[test]
    fn unsupported_input_is_a_usage_error() {
        let mut cases: Vec<(&[&str], Option<&str>)> = vec![(&["--bogus"], Some("--bogus"))];
        #[cfg(not(feature = "dev-sample"))]
        cases.extend([
            (&["sample"][..], Some("sample")),
            (&["sample", "--help"][..], Some("sample")),
        ]);
        #[cfg(feature = "dev-sample")]
        cases.extend([
            (&["--", "sample"][..], Some("sample")),
            (&["--bogus", "sample"][..], Some("--bogus")),
        ]);
        for (args, token) in cases {
            let err = parse(argv(args)).unwrap_err();
            let reply = usage_reply(err);
            let stderr = String::from_utf8(reply.stderr).unwrap();
            assert!(reply.stdout.is_empty());
            assert_eq!(reply.exit_code, 2);
            assert!(stderr.contains(token.unwrap()), "{stderr}");
            assert!(
                stderr.contains("--help") && !stderr.contains('\x1b'),
                "{stderr}"
            );
        }
        let mut bad = argv(&[]);
        bad.push(OsString::from_vec(vec![0xff, 0xfe]));
        let reply = usage_reply(parse(bad).unwrap_err());
        assert!(reply.stdout.is_empty() && reply.exit_code == 2);
        assert!(String::from_utf8_lossy(&reply.stderr).contains("--help"));
    }

    mod classification {
        use std::path::PathBuf;

        use super::*;

        fn run(args: &[&str]) -> Result<Classification, UsageError> {
            classify(argv(args), &ID)
        }

        fn route(args: &[&str]) -> Route {
            run(args).unwrap().route
        }

        fn os_args(args: &[&str]) -> Vec<OsString> {
            args.iter().map(OsString::from).collect()
        }

        fn native(bytes: &[u8]) -> OsString {
            OsString::from_vec(bytes.to_vec())
        }

        fn modern(role: Role, args: &[&str]) -> Route {
            Route::Modern(DispatchRequest {
                role,
                args: os_args(args),
            })
        }

        fn legacy(args: &[&str], source: Option<&str>, init_index: Option<usize>) -> Route {
            Route::Legacy(LegacyRequest {
                args: os_args(args),
                source_override: source.map(PathBuf::from),
                init_index,
            })
        }

        /// A flag-gated route that forwards `args` as they are.
        fn forwarded(args: &[&str]) -> Route {
            legacy(args, None, None)
        }

        fn answered(control: Control) -> Route {
            Route::Foundation(Request::Control(control))
        }

        fn assert_usage(args: &[&str], want: &str) {
            let reply = usage_reply(run(args).expect_err(&format!("{args:?}")));
            let stderr = String::from_utf8(reply.stderr).unwrap();
            assert!(reply.stdout.is_empty());
            assert_eq!(reply.exit_code, 2);
            assert!(stderr.contains(want), "{args:?}: {stderr}");
            assert!(
                stderr.contains("--help") && !stderr.contains('\x1b'),
                "{args:?}: {stderr}"
            );
        }

        #[test]
        fn documented_invocations() {
            const SOURCE: Option<&str> = Some("./alpha/winter");
            const CONTROL: &str = "--winter=./alpha/winter";
            const PROVIDER: &str = "--service-orchestrator=./alpha/provider";
            let cases: Vec<(&[&str], Route)> = vec![
                (
                    &["workspace", "ws", "init"],
                    modern(Role::Workspace, &["ws", "init"]),
                ),
                (
                    &["--verbose", "hub", "--help"],
                    modern(Role::Hub, &["--help"]),
                ),
                (&["ws", "init"], forwarded(&["ws", "init"])),
                (
                    &[CONTROL, "service", "status", "alpha"],
                    legacy(&["service", "status", "alpha"], SOURCE, None),
                ),
                (
                    &[CONTROL, PROVIDER, "service", "status", "alpha"],
                    legacy(&[PROVIDER, "service", "status", "alpha"], SOURCE, None),
                ),
                (
                    &[
                        "--service-orchestrator",
                        "./alpha/provider",
                        "service",
                        "status",
                        "alpha",
                    ],
                    forwarded(&[
                        "--service-orchestrator",
                        "./alpha/provider",
                        "service",
                        "status",
                        "alpha",
                    ]),
                ),
                (
                    &[
                        "--service-orchestrator",
                        "init",
                        "service",
                        "status",
                        "alpha",
                    ],
                    forwarded(&[
                        "--service-orchestrator",
                        "init",
                        "service",
                        "status",
                        "alpha",
                    ]),
                ),
                (
                    &[
                        "--service-orchestrator",
                        "hub",
                        "service",
                        "status",
                        "alpha",
                    ],
                    forwarded(&[
                        "--service-orchestrator",
                        "hub",
                        "service",
                        "status",
                        "alpha",
                    ]),
                ),
                (
                    &["service", "--unknown-option", "runner"],
                    forwarded(&["service", "--unknown-option", "runner"]),
                ),
                (
                    &["init", "--json"],
                    legacy(&["init", "--json"], None, Some(0)),
                ),
                (
                    &[CONTROL, "init", "--json"],
                    legacy(&["init", "--json"], SOURCE, Some(0)),
                ),
                (&[], answered(Control::Help)),
                (&["--verbose"], answered(Control::Help)),
                (&["-V"], answered(Control::Version)),
                (&["--verbose", "--version"], answered(Control::Version)),
                (&["--help"], answered(Control::Help)),
            ];
            for (args, want) in cases {
                assert_eq!(route(args), want, "{args:?}");
            }
            assert_usage(&[CONTROL, "workspace", "ws", "init"], "workspace");
        }

        #[test]
        fn every_legacy_command_routes_at_the_leading_position_and_after_a_prefix() {
            let names = [
                "agents",
                "capabilities",
                "clean",
                "dashboard",
                "doctor",
                "env",
                "ext",
                "graph",
                "lint",
                "provision",
                "repo",
                "service",
                "space",
                "ws",
            ];
            assert_eq!(LEGACY_COMMANDS, names);
            for name in names {
                for args in [
                    &[name][..],
                    &["--verbose", name, "--help"],
                    &["--opt", "value", name],
                    &["--", name],
                ] {
                    assert_eq!(route(args), forwarded(args), "{args:?}");
                }
            }
        }

        #[test]
        fn modern_tails_are_untouched() {
            for (group, role) in [
                ("workspace", Role::Workspace),
                ("hub", Role::Hub),
                ("runner", Role::Runner),
            ] {
                assert_eq!(route(&[group]), modern(role, &[]));
                let tail = [
                    "a b",
                    "",
                    "--",
                    "--help",
                    "-h",
                    "--version",
                    "-V",
                    "-v",
                    "--verbose",
                    "--offline",
                    "--winter=x",
                    "--winter",
                    "ws",
                    "init",
                    "sample",
                    "hub",
                ];
                let mut full = argv(&["-v", "--offline", "--verbose", group]);
                full.extend(os_args(&tail));
                full.push(native(b"\xff\xfe"));
                let mut want = os_args(&tail);
                want.push(native(b"\xff\xfe"));
                assert_eq!(
                    classify(full, &ID).unwrap(),
                    Classification {
                        verbose: true,
                        offline: true,
                        route: Route::Modern(DispatchRequest { role, args: want }),
                    }
                );
            }
        }

        #[test]
        fn leading_offline_is_consumed_in_any_order_and_repetition() {
            let flags = |args: &[&str]| {
                let classification = run(args).unwrap();
                (classification.verbose, classification.offline)
            };
            for (args, want) in [
                (&["hub"][..], (false, false)),
                (&["--offline", "hub"], (false, true)),
                (&["--offline", "--offline", "hub"], (false, true)),
                (&["--offline", "-v", "hub"], (true, true)),
                (&["-v", "--offline", "--verbose", "hub"], (true, true)),
                (&["--winter=x", "--offline", "ws"], (false, true)),
                (&["hub", "--offline"], (false, false)),
                (&["--opt", "--offline", "ws"], (false, false)),
                (&["--offline=1", "ws"], (false, false)),
                (&["--offline", "install"], (false, true)),
            ] {
                assert_eq!(flags(args), want, "{args:?}");
            }
            for args in [
                &["--offline", "hub", "x"][..],
                &["--offline", "--offline", "hub", "x"],
            ] {
                assert_eq!(route(args), modern(Role::Hub, &["x"]), "{args:?}");
            }
            assert_eq!(
                route(&["--offline", "hub", "--offline"]),
                modern(Role::Hub, &["--offline"])
            );
        }

        #[test]
        fn controls_and_usage_errors_accept_the_offline_flag() {
            for (args, want) in [
                (&["--offline"][..], answered(Control::Help)),
                (&["--offline", "--help"], answered(Control::Help)),
                (
                    &["--offline", "-v", "--version"],
                    answered(Control::Version),
                ),
                (
                    &["--offline", "install", "--help"],
                    answered(Control::InstallHelp),
                ),
            ] {
                assert_eq!(route(args), want, "{args:?}");
            }
            assert_usage(&["--offline", "unknown"], "unknown");
            assert_usage(&["--offline", "install", "hub", "1"], "'1'");
            assert_usage(&["install", "--offline"], "--offline");
        }

        #[test]
        fn legacy_and_sample_tails_lose_only_the_leading_offline_flag() {
            for (args, want) in [
                (
                    &["--offline", "ws", "--offline"][..],
                    &["ws", "--offline"][..],
                ),
                (&["-v", "--offline", "-v", "ws"], &["-v", "-v", "ws"]),
                (
                    &["--offline", "--opt", "--offline", "env"],
                    &["--opt", "--offline", "env"],
                ),
            ] {
                assert_eq!(route(args), forwarded(want), "{args:?}");
            }
            assert_eq!(
                route(&["--winter=a", "--offline", "-v", "init", "x"]),
                legacy(&["-v", "init", "x"], Some("a"), Some(1))
            );
        }

        #[test]
        fn legacy_args_keep_everything_but_the_initial_source_control() {
            for args in [
                &[
                    "--verbose",
                    "-v",
                    "ws",
                    "--unknown",
                    "--k=v",
                    "--k",
                    "v",
                    "a b",
                    "",
                ][..],
                &["--verbose", "--winter=x", "ws"],
                &["ws", "--winter=x", "--winter"],
                &["--winterfell", "ws"],
                &["--winter-source", "x", "ws"],
                &["--verbose=1", "env", "show", "--", "--help"],
                &["-vv", "--", "repo", "hub", "init"],
                &["--opt=--help", "-h", "--version", "ws"],
            ] {
                assert_eq!(route(args), forwarded(args), "{args:?}");
            }
            assert_eq!(
                route(&["--winter=a", "--winter=b", "-v", "ws", "--winter=c"]),
                legacy(&["--winter=b", "-v", "ws", "--winter=c"], Some("a"), None)
            );
            assert_eq!(
                route(&["--winter=a=b c", "-v", "--verbose", "init", "init"]),
                legacy(&["-v", "--verbose", "init", "init"], Some("a=b c"), Some(2))
            );
        }

        #[test]
        fn native_bytes_survive_in_the_source_path_and_legacy_args() {
            let full = vec![
                native(b"\xff"),
                native(b"--winter=/src/\xfe dir"),
                native(b"--\xfd"),
                native(b""),
                native(b"\xfc"),
                "ws".into(),
            ];
            let want = Route::Legacy(LegacyRequest {
                args: full[2..].to_vec(),
                source_override: Some(PathBuf::from(native(b"/src/\xfe dir"))),
                init_index: None,
            });
            assert_eq!(classify(full, &ID).unwrap().route, want);
        }

        #[test]
        fn verbosity_is_reported_only_for_exact_leading_tokens() {
            for (args, verbose) in [
                (&["hub"][..], false),
                (&["-v", "hub"], true),
                (&["--winter=x", "--verbose", "ws"], true),
                (&["--verbose", "--opt", "ws"], true),
                (&["--opt", "--verbose", "ws"], false),
                (&["hub", "-v"], false),
            ] {
                assert_eq!(run(args).unwrap().verbose, verbose, "{args:?}");
            }
        }

        #[test]
        fn option_values_never_activate_other_routes() {
            for value in [
                "init",
                "workspace",
                "hub",
                "runner",
                "sample",
                "--help",
                "-h",
                "--version",
                "-V",
            ] {
                let args = ["--opt", value, "ws"];
                assert_eq!(route(&args), forwarded(&args), "{args:?}");
            }
            // Without a legacy name the prefix is only ever inspected, never routed.
            for value in ["init", "workspace", "hub", "runner", "sample"] {
                assert_usage(&["--opt", value], "--opt");
                assert_usage(&["-v", "--", value], value);
                assert_usage(&["-vv", value], value);
            }
        }

        #[test]
        fn inspection_combinations_stay_with_the_foundation() {
            for (args, want) in [
                (&["-h", "--bogus"][..], Control::Help),
                (&["-h", "ws"], Control::Help),
                (&["--help", "ws"], Control::Help),
                (&["-V", "ws"], Control::Version),
                (&["--version", "ws"], Control::Version),
                (&["-hV"], Control::Help),
                (&["-Vh"], Control::Version),
                (&["-vh"], Control::Help),
                (&["-vV"], Control::Version),
                (&["-vv"], Control::Help),
                (&["-vv", "--version"], Control::Version),
                (&["--"], Control::Help),
                (&["-v", "--"], Control::Help),
                (&["--winter=x", "--help"], Control::Help),
                (&["--winter=x", "-v", "-V"], Control::Version),
                (&["--winter=x", "-vh"], Control::Help),
            ] {
                assert_eq!(route(args), answered(want), "{args:?}");
            }
        }

        #[test]
        fn unsupported_input_is_a_usage_error() {
            assert_usage(&["unknown"], "unknown");
            assert_usage(&["unknown", "--help"], "unknown");
            assert_usage(&["unknown", "ws"], "unknown");
            assert_usage(&["-v", "Workspace"], "Workspace");
            assert_usage(&["-", "ws"], "'-'");
            assert_usage(&["", "ws"], "error:");
            assert_usage(&["--bogus"], "--bogus");
            assert_usage(&["--help=x"], "--help");
            assert_usage(&["--winter=a", "--winter=b"], "--winter");
            assert_usage(&["--winter=a", "--winter=b", "init"], "--winter");
            let mut bad = argv(&[]);
            bad.push(native(b"\xff"));
            assert_eq!(usage_reply(classify(bad, &ID).unwrap_err()).exit_code, 2);
        }

        #[test]
        fn source_control_errors_consume_nothing_further() {
            for control in ["--winter", "--winter="] {
                for rest in [&[][..], &["./src", "ws"], &["--help"], &["init"]] {
                    let mut args = vec![control];
                    args.extend(rest);
                    assert_usage(&args, "--winter=PATH");
                }
            }
        }

        #[test]
        fn source_override_needs_a_legacy_route() {
            assert_usage(&["--winter=x"], "needs a legacy command");
            assert_usage(&["--winter=x", "--verbose"], "needs a legacy command");
            assert_usage(&["--winter=x", "-vv"], "needs a legacy command");
            assert_usage(&["--winter=x", "--"], "needs a legacy command");
            for group in ["workspace", "hub", "runner"] {
                assert_usage(&["--winter=x", "-v", group, "ws"], group);
            }
        }

        #[test]
        fn registered_platform_commands_belong_to_the_foundation() {
            // `ws` is also a legacy name: registration wins at the leading position.
            let registered = |args: &[&str]| {
                let command = command(&ID)
                    .subcommand(Command::new("inspect"))
                    .subcommand(Command::new("ws"));
                classify_with(command, os_args(args)).map(|c| c.route)
            };
            for args in [&["inspect"][..], &["-v", "inspect"], &["ws"]] {
                assert_eq!(registered(args).unwrap(), answered(Control::Help));
            }
            assert!(registered(&["--winter=x", "inspect"]).is_err());
            assert!(registered(&["-vv", "inspect"]).is_err());
            assert_eq!(
                registered(&["--opt", "inspect", "ws"]).unwrap(),
                forwarded(&["--opt", "inspect", "ws"])
            );
        }

        fn installs(target: InstallTarget) -> Route {
            Route::Foundation(Request::Install(target))
        }

        #[test]
        fn each_install_form_names_its_target() {
            assert_eq!(route(&["install"]), installs(InstallTarget::SelectedRoles));
            for (group, role) in [
                ("workspace", Role::Workspace),
                ("hub", Role::Hub),
                ("runner", Role::Runner),
            ] {
                assert_eq!(
                    route(&["install", group]),
                    installs(InstallTarget::Effective(role))
                );
                assert_eq!(
                    route(&["install", group, "latest"]),
                    installs(InstallTarget::Named(role, Wanted::Latest))
                );
                let exact = Wanted::Exact(Version::parse("1.2.3-rc.1").unwrap());
                assert_eq!(
                    route(&["install", group, "1.2.3-rc.1"]),
                    installs(InstallTarget::Named(role, exact))
                );
            }
            for args in [&["-v", "install"][..], &["--verbose", "-v", "install"]] {
                let classification = run(args).unwrap();
                assert!(classification.verbose);
                assert_eq!(
                    classification.route,
                    installs(InstallTarget::SelectedRoles),
                    "{args:?}"
                );
            }
            for args in [
                &["install", "--help"][..],
                &["install", "-h"],
                &["-v", "install", "hub", "--help"],
            ] {
                assert_eq!(route(args), answered(Control::InstallHelp), "{args:?}");
            }
        }

        #[test]
        fn malformed_install_arguments_are_usage_errors() {
            assert_usage(&["install", "fleet", "1.2.3"], "fleet");
            assert_usage(&["install", "Hub", "1.2.3"], "Hub");
            assert_usage(&["install", "latest"], "latest");
            assert_usage(&["install", "1.2.3"], "1.2.3");
            assert_usage(&["install", "latest", "hub"], "latest");
            assert_usage(&["install", "hub", "Latest"], "Latest");
            assert_usage(&["install", "hub", "v1.2.3"], "v1.2.3");
            assert_usage(&["install", "hub", "../1.2.3"], "../1.2.3");
            assert_usage(&["install", "hub", "latest", "extra"], "extra");
            assert_usage(&["install", "hub", "1.2.3", "extra"], "extra");
            assert_usage(&["install", "--version"], "--version");
            assert_usage(&["install", "-v"], "-v");
            assert_usage(&["--winter=x", "install"], "install");
            assert_usage(&["--winter=x", "-v", "install", "hub", "1.2.3"], "install");
            assert_usage(&["--opt", "install"], "--opt");
            for bad in [&["install"][..], &["install", "hub"]] {
                let mut full = argv(bad);
                full.push(native(b"\xff"));
                assert_eq!(usage_reply(classify(full, &ID).unwrap_err()).exit_code, 2);
            }
        }

        #[test]
        fn install_is_listed_in_the_help_and_has_its_own() {
            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.starts_with("  install "), "{root}");

            let reply = help_for(argv(&["install", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(
                text.contains("Usage: winter install [ROLE] [VERSION]"),
                "{text}"
            );
            for want in ["workspace", "hub", "runner", "latest", "-h, --help"] {
                assert!(text.contains(want), "missing {want}: {text}");
            }
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(!text.contains('\x1b'));
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }

        fn which(role: Role) -> Route {
            Route::Foundation(Request::Manage(Management::Which(role)))
        }

        #[test]
        fn uninstall_requires_exact_role_and_version() {
            for role in Role::ALL {
                assert_eq!(
                    route(&["uninstall", role.name(), "1.2.3"]),
                    Route::Foundation(Request::Manage(Management::Uninstall(
                        role,
                        Version::parse("1.2.3").unwrap()
                    )))
                );
            }
            assert_eq!(
                route(&["uninstall", "--help"]),
                answered(Control::UninstallHelp)
            );
            for args in [
                &["uninstall"][..],
                &["uninstall", "hub"],
                &["uninstall", "fleet", "1.2.3"],
                &["uninstall", "hub", "latest"],
                &["uninstall", "hub", "v1.2.3"],
                &["uninstall", "hub", "1.2.3", "extra"],
                &["uninstall", "hub", "1.2.3", "--force"],
                &["--winter=x", "uninstall", "hub", "1.2.3"],
            ] {
                assert!(run(args).is_err(), "{args:?}");
            }
        }

        #[test]
        fn which_takes_exactly_one_role() {
            for role in Role::ALL {
                assert_eq!(route(&["which", role.name()]), which(role));
                let classification = run(&["--offline", "-v", "which", role.name()]).unwrap();
                assert!(classification.verbose && classification.offline);
                assert_eq!(classification.route, which(role));
            }
            for args in [
                &["which", "--help"][..],
                &["which", "-h"],
                &["-v", "which", "hub", "--help"],
                &["--offline", "which", "-h"],
            ] {
                assert_eq!(route(args), answered(Control::WhichHelp), "{args:?}");
            }
        }

        #[test]
        fn malformed_which_arguments_are_usage_errors() {
            assert_usage(&["which"], "<ROLE>");
            assert_usage(&["which", "fleet"], "fleet");
            assert_usage(&["which", "Hub"], "Hub");
            assert_usage(&["which", "hub", "extra"], "extra");
            assert_usage(&["which", "hub", "runner"], "runner");
            assert_usage(&["which", "--version"], "--version");
            assert_usage(&["--winter=x", "which", "hub"], "which");
            assert_usage(&["--winter=x", "-v", "which"], "which");
            assert_usage(&["--opt", "which", "hub"], "--opt");
            let mut full = argv(&["which"]);
            full.push(native(b"\xff"));
            assert_eq!(usage_reply(classify(full, &ID).unwrap_err()).exit_code, 2);
        }

        fn list(role: Option<Role>, available: bool) -> Route {
            Route::Foundation(Request::Manage(Management::List { role, available }))
        }

        #[test]
        fn list_takes_an_optional_role_and_a_role_scoped_available() {
            assert_eq!(route(&["list"]), list(None, false));
            for role in Role::ALL {
                assert_eq!(route(&["list", role.name()]), list(Some(role), false));
                assert_eq!(
                    route(&["list", role.name(), "--available"]),
                    list(Some(role), true)
                );
                assert_eq!(
                    route(&["list", "--available", role.name()]),
                    list(Some(role), true)
                );
                let classification = run(&["--offline", "-v", "list", role.name()]).unwrap();
                assert!(classification.verbose && classification.offline);
                assert_eq!(classification.route, list(Some(role), false));
            }
            for args in [
                &["list", "--help"][..],
                &["list", "-h"],
                &["list", "hub", "--available", "--help"],
                &["--offline", "list", "-h"],
            ] {
                assert_eq!(route(args), answered(Control::ListHelp), "{args:?}");
            }
        }

        #[test]
        fn malformed_list_arguments_are_usage_errors() {
            assert_usage(&["list", "--available"], "<ROLE>");
            assert_usage(&["list", "fleet"], "fleet");
            assert_usage(&["list", "Hub"], "Hub");
            assert_usage(&["list", "hub", "extra"], "extra");
            assert_usage(&["list", "hub", "runner"], "runner");
            assert_usage(
                &["list", "hub", "--available", "--available"],
                "--available",
            );
            assert_usage(&["list", "--local"], "--local");
            assert_usage(&["--winter=x", "list"], "list");
        }

        #[test]
        fn list_is_listed_in_the_help_and_has_its_own() {
            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.contains("\n  list "), "{root}");
            assert!(!is_legacy_command(OsStr::new("list")));

            let reply = help_for(argv(&["list", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(
                text.contains("Usage: winter list [OPTIONS] [ROLE]"),
                "{text}"
            );
            assert!(text.contains("--available"), "{text}");
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }

        #[test]
        fn which_is_listed_in_the_help_and_has_its_own() {
            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.contains("\n  which "), "{root}");
            assert!(!is_legacy_command(OsStr::new("which")));

            let reply = help_for(argv(&["which", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(text.contains("Usage: winter which <ROLE>"), "{text}");
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }

        #[test]
        fn current_takes_no_operand_and_answers_its_help_alone() {
            let current = Route::Foundation(Request::Manage(Management::Current));
            assert_eq!(route(&["current"]), current);
            let classification = run(&["--offline", "-v", "current"]).unwrap();
            assert!(classification.offline && classification.verbose);
            assert_eq!(classification.route, current);
            for args in [
                &["current", "--help"][..],
                &["current", "-h"],
                &["-v", "current", "-h"],
            ] {
                assert_eq!(route(args), answered(Control::CurrentHelp), "{args:?}");
            }
            assert_usage(&["current", "hub"], "hub");
            assert_usage(&["current", "hub", "runner"], "hub");
            assert_usage(&["current", "--available"], "--available");
            assert_usage(&["--winter=x", "current"], "current");
            assert!(!is_legacy_command(OsStr::new("current")));

            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.contains("\n  current "), "{root}");
            let reply = help_for(argv(&["current", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(text.contains("Usage: winter current\n"), "{text}");
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }

        fn one_off(role: Role, version: &str, args: Vec<OsString>) -> Route {
            Route::Foundation(Request::Run(RunRequest {
                role,
                version: Version::parse(version).unwrap(),
                args,
            }))
        }

        #[test]
        fn run_parses_only_the_prefix_and_keeps_every_later_token() {
            for role in Role::ALL {
                let classification =
                    run(&["--offline", "-v", "run", role.name(), "1.2.3-rc.1", "--"]).unwrap();
                assert!(classification.offline && classification.verbose);
                assert_eq!(classification.route, one_off(role, "1.2.3-rc.1", vec![]));
            }
            let tail = [
                "--",
                "--help",
                "-h",
                "--offline",
                "-v",
                "--version",
                "",
                "--winter=x",
                "ws",
                "--",
            ];
            let mut args = vec!["run", "hub", "1.0.0", "--"];
            args.extend(tail);
            assert_eq!(route(&args), one_off(Role::Hub, "1.0.0", os_args(&tail)));

            let mut full = argv(&["run", "runner", "2.0.0", "--"]);
            let native_tail = vec![native(b"\xff"), native(b"--\xfe"), native(b""), "--".into()];
            full.extend(native_tail.clone());
            assert_eq!(
                classify(full, &ID).unwrap().route,
                one_off(Role::Runner, "2.0.0", native_tail)
            );
        }

        #[test]
        fn run_without_the_delimiter_is_help_or_a_usage_error() {
            for args in [
                &["run", "--help"][..],
                &["run", "-h"],
                &["run", "hub", "--help"],
                &["run", "hub", "1.0.0", "-h"],
                &["--offline", "run", "-h", "--", "x"],
                &["-v", "run", "hub", "1.0.0", "--help", "--"],
            ] {
                assert_eq!(route(args), answered(Control::RunHelp), "{args:?}");
            }
            assert_usage(&["run", "hub", "1.0.0"], "'--'");
            assert_usage(&["run", "hub", "1.0.0", "x"], "x");
            assert_usage(&["run"], "<ROLE>");
            assert_usage(&["run", "--"], "<ROLE>");
            assert_usage(&["run", "hub", "--"], "<VERSION>");
            assert_usage(&["run", "hub", "latest", "--"], "latest");
            assert_usage(&["run", "hub", "v1.0.0", "--"], "v1.0.0");
            assert_usage(&["run", "hub", "1.0", "--"], "1.0");
            assert_usage(&["run", "fleet", "1.0.0", "--"], "fleet");
            assert_usage(&["run", "Hub", "1.0.0", "--"], "Hub");
            assert_usage(&["run", "hub", "1.0.0", "extra", "--"], "extra");
            assert_usage(&["run", "hub", "1.0.0", "--local", "--"], "--local");
            assert_usage(&["run", "hub", "1.0.0", "--force", "--"], "--force");
            assert_usage(&["--winter=x", "run", "hub", "1.0.0", "--"], "run");
            assert_usage(&["--opt", "run", "hub", "1.0.0", "--"], "--opt");
        }

        #[test]
        fn run_is_listed_in_the_help_and_has_its_own() {
            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.contains("\n  run "), "{root}");
            assert!(!is_legacy_command(OsStr::new("run")));

            let reply = help_for(argv(&["run", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(
                text.contains("Usage: winter run <ROLE> <VERSION> -- [ARG]..."),
                "{text}"
            );
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }
        fn updates(role: Option<Role>, check: bool) -> Route {
            Route::Foundation(Request::Manage(Management::Update { role, check }))
        }

        #[test]
        fn update_takes_an_optional_role_and_check_in_either_order() {
            assert_eq!(route(&["update"]), updates(None, false));
            assert_eq!(route(&["update", "--check"]), updates(None, true));
            for role in Role::ALL {
                let name = role.name();
                assert_eq!(route(&["update", name]), updates(Some(role), false));
                for args in [["update", name, "--check"], ["update", "--check", name]] {
                    assert_eq!(route(&args), updates(Some(role), true), "{args:?}");
                }
            }
            let classification = run(&["--offline", "-v", "update"]).unwrap();
            assert!(classification.offline && classification.verbose);
            assert_eq!(classification.route, updates(None, false));
            for args in [
                &["update", "--help"][..],
                &["update", "-h"],
                &["update", "hub", "--check", "--help"],
                &["--offline", "update", "-h"],
            ] {
                assert_eq!(route(args), answered(Control::UpdateHelp), "{args:?}");
            }
        }

        #[test]
        fn malformed_update_arguments_are_usage_errors() {
            assert_usage(&["update", "fleet"], "fleet");
            assert_usage(&["update", "hub", "runner"], "runner");
            assert_usage(&["update", "hub", "--local"], "--local");
            assert_usage(&["update", "--force"], "--force");
            assert_usage(&["update", "--check", "--check"], "--check");
            assert_usage(&["--winter=x", "update"], "update");
        }

        #[test]
        fn update_is_listed_in_the_help_and_has_its_own() {
            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.contains("\n  update "), "{root}");
            assert!(!is_legacy_command(OsStr::new("update")));

            let reply = help_for(argv(&["update", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(
                text.contains("Usage: winter update [ROLE] [--check]"),
                "{text}"
            );
            for word in ["--check", "without a default is skipped", ".winterrc"] {
                assert!(text.contains(word), "{word}: {text}");
            }
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }

        fn uses(role: Role, choice: Choice) -> Route {
            Route::Foundation(Request::Manage(Management::Use { role, choice }))
        }

        #[test]
        fn use_takes_a_role_and_one_of_a_version_latest_or_clear() {
            for role in Role::ALL {
                let name = role.name();
                assert_eq!(
                    route(&["use", name, "1.10.0-rc.1"]),
                    uses(
                        role,
                        Choice::Set(Wanted::Exact(Version::parse("1.10.0-rc.1").unwrap()))
                    )
                );
                assert_eq!(
                    route(&["use", name, "latest"]),
                    uses(role, Choice::Set(Wanted::Latest))
                );
                assert_eq!(route(&["use", name, "--clear"]), uses(role, Choice::Clear));
                assert_eq!(route(&["use", "--clear", name]), uses(role, Choice::Clear));
                let classification = run(&["--offline", "-v", "use", name, "latest"]).unwrap();
                assert!(classification.offline && classification.verbose);
                assert_eq!(
                    classification.route,
                    uses(role, Choice::Set(Wanted::Latest))
                );
            }
            for args in [
                &["use", "--help"][..],
                &["use", "-h"],
                &["use", "hub", "latest", "--help"],
                &["--offline", "use", "-h"],
            ] {
                assert_eq!(route(args), answered(Control::UseHelp), "{args:?}");
            }
        }

        #[test]
        fn malformed_use_arguments_are_usage_errors() {
            assert_usage(&["use"], "<ROLE>");
            assert_usage(&["use", "hub"], "<VERSION|--clear>");
            assert_usage(&["use", "fleet", "1.0.0"], "fleet");
            assert_usage(&["use", "hub", "1.0.0", "--clear"], "--clear");
            assert_usage(&["use", "hub", "--clear", "latest"], "--clear");
            assert_usage(&["use", "hub", "--clear", "--clear"], "--clear");
            assert_usage(&["use", "hub", "1.0.0", "2.0.0"], "2.0.0");
            assert_usage(&["use", "hub", "v1.0.0"], "v1.0.0");
            assert_usage(&["use", "hub", "1.0"], "1.0");
            assert_usage(&["use", "hub", "Latest"], "Latest");
            assert_usage(&["use", "hub", "1.0.0", "--local"], "--local");
            assert_usage(&["use", "hub", "--local", "--clear"], "--local");
            assert_usage(&["use", "hub", "--force", "latest"], "--force");
            assert_usage(&["--winter=x", "use", "hub", "latest"], "use");
        }

        #[test]
        fn use_is_listed_in_the_help_and_has_its_own() {
            let root = String::from_utf8(help_for(argv(&[])).stdout).unwrap();
            let (_, commands) = root.split_once("Versions:\n").expect("a versions section");
            assert!(commands.contains("\n  use "), "{root}");
            assert!(!is_legacy_command(OsStr::new("use")));

            let reply = help_for(argv(&["use", "--help"]));
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
            let text = String::from_utf8(reply.stdout).unwrap();
            assert!(
                text.contains("Usage: winter use <ROLE> <VERSION | latest | --clear>"),
                "{text}"
            );
            for word in [
                "latest",
                "--clear",
                "your user\nconfiguration only",
                ".winterrc",
            ] {
                assert!(text.contains(word), "{word}: {text}");
            }
            assert!(!text.contains("--local"), "{text}");
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100), "{text}");
        }

        #[cfg(not(feature = "dev-sample"))]
        #[test]
        fn production_does_not_support_sample() {
            assert_usage(&["sample"], "sample");
            assert_usage(&["-v", "sample", "ws"], "sample");
            assert_usage(&["--winter=x", "sample"], "sample");
            assert_usage(&["--offline", "sample"], "sample");
        }

        #[cfg(feature = "dev-sample")]
        #[test]
        fn development_sample_keeps_its_raw_tail() {
            let mut full = argv(&["-v", "sample", "--help", "--", "", "ws", "-v"]);
            full.push(native(b"\xff"));
            let want = SampleRequest {
                args: full[3..].to_vec(),
            };
            assert_eq!(
                classify(full, &ID).unwrap().route,
                Route::Foundation(Request::Sample(want))
            );
            assert_usage(&["--winter=x", "sample"], "sample");
            let mut full = argv(&["--offline", "-v", "sample", "--offline", "x"]);
            full.push(native(b"\xff"));
            let want = SampleRequest {
                args: full[4..].to_vec(),
            };
            let classification = classify(full, &ID).unwrap();
            assert!(classification.offline && classification.verbose);
            assert_eq!(
                classification.route,
                Route::Foundation(Request::Sample(want))
            );
        }
    }

    #[cfg(feature = "dev-sample")]
    mod sample {
        use super::*;

        fn sample_args(args: &[&str]) -> Vec<OsString> {
            match parse(argv(args)).unwrap() {
                Request::Sample(s) => s.args,
                other => panic!("expected sample, got {other:?}"),
            }
        }

        #[test]
        fn raw_tail_is_forwarded_untouched() {
            assert!(sample_args(&["sample"]).is_empty());
            for tail in [&["--help"][..], &["--version"], &["--", "--help"]] {
                let mut full = vec!["sample"];
                full.extend(tail);
                let want: Vec<OsString> = tail.iter().map(OsString::from).collect();
                assert_eq!(sample_args(&full), want);
            }
            let mut bad = argv(&["sample", "inspect", "--unknown"]);
            bad.push(OsString::from_vec(vec![0xff]));
            let Request::Sample(s) = parse(bad).unwrap() else {
                panic!("expected sample");
            };
            assert_eq!(s.args.len(), 3);
            assert_eq!(s.args[2], OsString::from_vec(vec![0xff]));
        }

        #[test]
        fn help_advertises_sample_within_width() {
            let bare = help_for(argv(&[]));
            let text = String::from_utf8(bare.stdout.clone()).unwrap();
            assert!(text.contains("\n  sample     "), "{text}");
            assert!(text.lines().all(|l| l.chars().count() <= 100));
            assert_eq!(help_for(argv(&["--help"])), bare);
        }

        #[test]
        fn launch_failures_render_exit_one() {
            for error in [
                LaunchError::MissingPath,
                LaunchError::RelativePath("rel/p".into()),
            ] {
                let r = launch_failure_reply(error);
                let text = String::from_utf8(r.stderr).unwrap();
                assert!(r.stdout.is_empty() && r.exit_code == 1);
                assert!(text.starts_with("winter: development sample handoff failed:"));
                assert!(text.contains(SAMPLE_PATH_ENV), "{text}");
            }
        }
    }

    mod one_off {
        use super::*;
        use crate::install::Release;

        fn argument(version: &str) -> Selection {
            Selection {
                role: Role::Runner,
                version: Version::parse(version).unwrap(),
                source: SelectionSource::Argument,
            }
        }

        #[test]
        fn a_named_version_is_from_the_command_line_and_has_no_file() {
            assert_eq!(SelectionSource::Argument.file(), None);
            assert_eq!(SelectionSource::Argument.describe(), "command line");
            let pin = SelectionSource::Pin {
                file: "/w/.winter/config.toml".into(),
            };
            assert_eq!(pin.file(), Some(Path::new("/w/.winter/config.toml")));
            assert_eq!(pin.describe(), "/w/.winter/config.toml");
        }

        #[test]
        fn failures_name_the_command_line_and_keep_the_exit_codes_of_dispatch() {
            let missing = dispatch_failure_reply(
                DispatchError::NotCached {
                    selection: argument("2.0.0"),
                    dir: "/c/winter/versions/runner/2.0.0/t".into(),
                },
                &[("WINTER_RUNNER_RELEASE_REPO".into(), "x".into())],
                ReleaseAccess::Offline,
            );
            assert_eq!(missing.exit_code, 127);
            assert!(missing.stdout.is_empty());
            assert_eq!(
                String::from_utf8(missing.stderr).unwrap(),
                "winter: cannot run runner: version 2.0.0 (from command line) is not cached; \
                 expected /c/winter/versions/runner/2.0.0/t\nwinter: run `env -u \
                 WINTER_RUNNER_RELEASE_REPO winter install runner 2.0.0` without --offline or \
                 WINTER_OFFLINE to fetch it\n"
            );
            let release = Release {
                role: Role::Runner,
                version: Version::parse("2.0.0").unwrap(),
                target: "t",
            };
            let failed = dispatch_failure_reply(
                DispatchError::Install {
                    selection: argument("2.0.0"),
                    source: Box::new(InstallError::Source {
                        release,
                        cause: SourceError::UnknownVersion {
                            repository: "c5xlabs/winter-fleet".into(),
                        },
                    }),
                },
                &[],
                ReleaseAccess::Online,
            );
            assert_eq!(failed.exit_code, 126);
            let text = String::from_utf8(failed.stderr).unwrap();
            assert!(
                text.starts_with("winter: cannot run runner 2.0.0 (from command line): "),
                "{text}"
            );
            assert_eq!(text.lines().count(), 1, "{text}");
        }

        #[test]
        fn a_fetch_warning_names_the_release_and_cause_once() {
            let warning = FetchWarning {
                release: Release {
                    role: Role::Hub,
                    version: Version::parse("1.0.0-rc.1").unwrap(),
                    target: "t",
                },
                error: io::Error::other("disk"),
            };
            assert_eq!(
                fetch_warning_notice(&warning),
                b"winter: warning: installed hub 1.0.0-rc.1 but could not sync the cache \
                  directory: disk\n"
            );
        }
    }

    mod manage {
        #[test]
        fn uninstall_protection_names_each_source_and_remedy() {
            use super::*;
            let version = Version::parse("1.2.3").unwrap();
            let selection = Selection {
                role: Role::Workspace,
                version: version.clone(),
                source: SelectionSource::Pin {
                    file: "/project/.winter/config.toml".into(),
                },
            };
            for (effective, default, expected) in [
                (
                    Some(selection.clone()),
                    None,
                    vec![
                        "pin /project/.winter/config.toml",
                        "edit /project/.winter/config.toml",
                    ],
                ),
                (
                    None,
                    Some(PathBuf::from("/config/winter/config.toml")),
                    vec![
                        "default /config/winter/config.toml",
                        "winter use workspace --clear",
                    ],
                ),
                (
                    Some(selection.clone()),
                    Some(PathBuf::from("/config/winter/config.toml")),
                    vec![
                        "pin /project/.winter/config.toml",
                        "default /config/winter/config.toml",
                        "winter use workspace --clear",
                    ],
                ),
            ] {
                let report = UninstallReport {
                    role: Role::Workspace,
                    version: version.clone(),
                    result: Err(UninstallError::Protected { effective, default }),
                    warning: None,
                };
                let reply = uninstall_reply(&report, Duration::from_secs(300));
                assert_eq!(reply.exit_code, 1);
                assert!(reply.stdout.is_empty());
                let text = String::from_utf8(reply.stderr).unwrap();
                for part in expected {
                    assert!(text.contains(part), "{text}");
                }
            }
            for (removed, expected) in [
                (Removed::Absent, "already-absent"),
                (Removed::Detached, "removed"),
            ] {
                let report = UninstallReport {
                    role: Role::Workspace,
                    version: version.clone(),
                    result: Ok(removed),
                    warning: None,
                };
                let reply = uninstall_reply(&report, Duration::from_secs(300));
                assert_eq!(reply.exit_code, 0);
                assert!(String::from_utf8(reply.stdout).unwrap().contains(expected));
            }
        }
        use super::*;
        use crate::versions::{
            CatalogError, CatalogFault, ListError, Listing, LocalRow, Published, RoleUpdate,
        };

        const WHICH: Management = Management::Which(Role::Hub);
        const WAIT: Duration = Duration::from_secs(30);

        fn selected(
            role: Role,
            version: &str,
            source: SelectionSource,
            installation: Installation,
        ) -> RoleCurrent {
            RoleCurrent {
                role,
                current: Ok(Current::Selected {
                    selection: Selection {
                        role,
                        version: Version::parse(version).unwrap(),
                        source,
                    },
                    installation,
                }),
            }
        }

        #[test]
        fn current_renders_missing_and_unselected_rows_as_success() {
            let reply = current_reply(&[
                selected(
                    Role::Workspace,
                    "1.9.0",
                    SelectionSource::Pin {
                        file: "/w/.winter/config.toml".into(),
                    },
                    Installation::Installed,
                ),
                selected(
                    Role::Hub,
                    "2.0.0",
                    SelectionSource::UserDefault {
                        file: "/c/winter/config.toml".into(),
                    },
                    Installation::Missing,
                ),
                RoleCurrent {
                    role: Role::Runner,
                    current: Ok(Current::Unselected),
                },
            ]);
            assert_eq!(
                String::from_utf8(reply.stdout).unwrap(),
                "workspace 1.9.0 pin /w/.winter/config.toml installed\n\
                 hub 2.0.0 default /c/winter/config.toml missing\n\
                 runner - unselected (first online run resolves latest stable)\n"
            );
            assert!(reply.stderr.is_empty());
            assert_eq!(reply.exit_code, 0);
        }

        #[test]
        fn current_keeps_invalid_rows_with_their_diagnostic_and_the_later_roles() {
            let reply = current_reply(&[
                RoleCurrent {
                    role: Role::Workspace,
                    current: Err(DispatchError::InvalidConfig {
                        role: Role::Workspace,
                        file: "/w/.winterrc".into(),
                        reason: "bad".into(),
                    }),
                },
                selected(
                    Role::Hub,
                    "2.0.0",
                    SelectionSource::Directory {
                        file: "/w/.winterrc".into(),
                    },
                    Installation::Invalid(CacheError::Missing),
                ),
                RoleCurrent {
                    role: Role::Runner,
                    current: Ok(Current::Unselected),
                },
            ]);
            let stdout = String::from_utf8(reply.stdout).unwrap();
            assert_eq!(
                stdout,
                "workspace - invalid\nhub 2.0.0 directory /w/.winterrc invalid\n\
                 runner - unselected (first online run resolves latest stable)\n"
            );
            let stderr = String::from_utf8(reply.stderr).unwrap();
            let lines: Vec<_> = stderr.lines().collect();
            assert_eq!(lines.len(), 2, "{stderr}");
            assert_eq!(
                lines[0],
                "winter: cannot inspect workspace: invalid configuration /w/.winterrc: bad"
            );
            assert!(
                lines[1].starts_with("winter: cannot inspect hub 2.0.0: "),
                "{stderr}"
            );
            assert!(!stderr.contains("latest"), "{stderr}");
            assert_eq!(reply.exit_code, 1);
        }

        fn v(s: &str) -> Version {
            Version::parse(s).unwrap()
        }

        fn row(
            version: &str,
            installation: Installation,
            default: bool,
            selected: Option<SelectionSource>,
        ) -> LocalRow {
            LocalRow {
                version: v(version),
                installation,
                default,
                selected,
            }
        }

        fn text(bytes: Vec<u8>) -> String {
            String::from_utf8(bytes).unwrap()
        }

        #[test]
        fn a_local_listing_renders_roles_in_order_with_independent_flags_and_empty_states() {
            let pin = SelectionSource::Pin {
                file: "/work/.winter/config.toml".into(),
            };
            let user = SelectionSource::UserDefault {
                file: "/home/me/.config/winter/config.toml".into(),
            };
            let report = [
                RoleInventory {
                    role: Role::Workspace,
                    listing: Ok(Listing {
                        rows: vec![
                            row("1.10.0", Installation::Installed, true, None),
                            row("1.9.0", Installation::Installed, false, Some(pin)),
                        ],
                        selected: true,
                        installed: true,
                    }),
                },
                RoleInventory {
                    role: Role::Hub,
                    listing: Ok(Listing {
                        rows: vec![row("2.0.0", Installation::Missing, true, Some(user))],
                        selected: true,
                        installed: false,
                    }),
                },
                RoleInventory {
                    role: Role::Runner,
                    listing: Ok(Listing {
                        rows: vec![],
                        selected: false,
                        installed: false,
                    }),
                },
            ];
            let reply = inventory_reply(&report);
            assert_eq!(
                text(reply.stdout),
                "workspace 1.10.0 installed default\n\
                 workspace 1.9.0 installed selected pin /work/.winter/config.toml\n\
                 hub 2.0.0 missing default selected default \
                 /home/me/.config/winter/config.toml\n\
                 hub none installed\n\
                 runner - unselected\n\
                 runner none installed\n"
            );
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
        }

        #[test]
        fn a_failed_role_or_entry_exits_1_and_keeps_the_other_rows() {
            let report = [
                RoleInventory {
                    role: Role::Workspace,
                    listing: Err(ListError::Selection(DispatchError::InvalidConfig {
                        role: Role::Workspace,
                        file: "/w/.winterrc".into(),
                        reason: "bad".into(),
                    })),
                },
                RoleInventory {
                    role: Role::Hub,
                    listing: Ok(Listing {
                        rows: vec![
                            row(
                                "2.0.0",
                                Installation::Invalid(CacheError::Invalid(EntryFault::Handoff(9))),
                                false,
                                None,
                            ),
                            row("1.0.0", Installation::Installed, false, None),
                        ],
                        selected: false,
                        installed: true,
                    }),
                },
            ];
            let reply = inventory_reply(&report);
            assert_eq!(reply.exit_code, 1);
            assert_eq!(
                text(reply.stdout),
                "hub 2.0.0 invalid\nhub 1.0.0 installed\nhub - unselected\n"
            );
            assert_eq!(
                text(reply.stderr),
                "winter: cannot list workspace: invalid configuration /w/.winterrc: bad\n\
                 winter: cannot list hub 2.0.0: invalid cache entry: unsupported handoff 9\n"
            );
        }

        fn published(version: &str, prerelease: bool, installation: Installation) -> AvailableRow {
            AvailableRow {
                published: Published {
                    version: v(version),
                    prerelease,
                },
                installation,
            }
        }

        #[test]
        fn an_available_listing_marks_kind_and_installation_and_its_empty_state() {
            let rows = vec![
                published("2.1.0-rc.1", false, Installation::Missing),
                published("2.0.1", true, Installation::Missing),
                published("2.0.0", false, Installation::Installed),
            ];
            let reply = available_reply(Role::Hub, &Ok(rows));
            assert_eq!(
                text(reply.stdout),
                "hub 2.1.0-rc.1 prerelease\nhub 2.0.1 prerelease\nhub 2.0.0 stable installed\n"
            );
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);

            let reply = available_reply(Role::Runner, &Ok(vec![]));
            assert_eq!(text(reply.stdout), "runner none available\n");
            assert_eq!(reply.exit_code, 0);
        }

        #[test]
        fn a_failed_available_listing_writes_no_rows_and_names_its_cause() {
            let offline = Err(AvailableError::Discovery(DiscoveryError::OfflineCatalog));
            let reply = available_reply(Role::Hub, &offline);
            assert!(reply.stdout.is_empty() && reply.exit_code == 1);
            assert_eq!(
                text(reply.stderr),
                "winter: cannot list hub: release information requires online access; omit \
                 --offline and unset WINTER_OFFLINE\n"
            );
            let failed = Err(AvailableError::Discovery(DiscoveryError::Catalog(
                CatalogError {
                    repository: "c5xlabs/fleet",
                    page: 2,
                    cause: CatalogFault::InvalidPage,
                },
            )));
            let reply = available_reply(Role::Hub, &failed);
            assert!(reply.stdout.is_empty() && reply.exit_code == 1);
            assert_eq!(
                text(reply.stderr),
                "winter: cannot list hub: catalog c5xlabs/fleet, page 2: invalid catalog page\n"
            );
        }

        fn used(version: Option<&str>, result: Result<DefaultWrite, ChangeError>) -> UseReport {
            UseReport {
                role: Role::Hub,
                target: "t",
                version: version.map(v),
                result,
                warnings: Vec::new(),
            }
        }

        fn hidden(publication: Publication) -> Result<DefaultWrite, ChangeError> {
            Ok(DefaultWrite {
                publication,
                overriding: Some(Selection {
                    role: Role::Hub,
                    version: v("1.9.0"),
                    source: SelectionSource::Directory {
                        file: "/w/.winterrc".into(),
                    },
                }),
            })
        }

        #[test]
        fn an_unchanged_use_still_reports_the_overriding_local_file() {
            for (version, stdout) in [
                (Some("2.0.0"), "hub default 2.0.0\n"),
                (None, "hub default cleared\n"),
            ] {
                for publication in [Publication::Unchanged, Publication::Committed] {
                    let report = used(version, hidden(publication));
                    let reply = use_reply(&report, &[], ReleaseAccess::Online, WAIT);
                    assert_eq!(reply.exit_code, 0);
                    assert_eq!(text(reply.stdout), stdout);
                    assert_eq!(
                        text(reply.stderr),
                        "winter: hub 1.9.0 still selected by directory /w/.winterrc\n"
                    );
                }
            }
            let plain = Ok(DefaultWrite {
                publication: Publication::Unchanged,
                overriding: None,
            });
            let reply = use_reply(
                &used(Some("2.0.0"), plain),
                &[],
                ReleaseAccess::Offline,
                WAIT,
            );
            assert_eq!(
                reply,
                Reply {
                    stdout: b"hub default 2.0.0\n".to_vec(),
                    stderr: Vec::new(),
                    exit_code: 0,
                }
            );
        }

        #[test]
        fn committed_warnings_are_rendered_beside_a_success() {
            let warning =
                Publication::CommittedWithWarning("/c/winter".into(), io::Error::other("sync"));
            let mut report = used(Some("2.0.0"), hidden(warning));
            report.warnings.push(crate::versions::FetchWarning {
                release: crate::install::Release {
                    role: Role::Hub,
                    version: v("2.0.0"),
                    target: "t",
                },
                error: io::Error::other("dir"),
            });
            let reply = use_reply(&report, &[], ReleaseAccess::Online, WAIT);
            assert_eq!(reply.exit_code, 0);
            assert_eq!(text(reply.stdout), "hub default 2.0.0\n");
            assert_eq!(
                text(reply.stderr),
                "winter: warning: installed hub 2.0.0 but could not sync the cache directory: dir\n\
                 winter: /c/winter changed but durability is uncertain: sync\n\
                 winter: hub 1.9.0 still selected by directory /w/.winterrc\n"
            );
        }

        #[test]
        fn use_failures_render_their_recovery_and_exit_1() {
            let release = crate::install::Release {
                role: Role::Hub,
                version: v("2.0.0"),
                target: "t",
            };
            let missing = || {
                ChangeError::Commit(CommitError::Ready(ReadyError::Missing {
                    release: release.clone(),
                }))
            };
            let key = [("WINTER_HUB_RELEASE_REPO".into(), "not a repo".into())];
            type Case<'a> = (
                UseReport,
                &'a [(OsString, OsString)],
                ReleaseAccess,
                &'a str,
            );
            let cases: [Case; 8] = [
                (
                    used(None, Err(ChangeError::Commit(DefaultError::Stale.into()))),
                    &[],
                    ReleaseAccess::Online,
                    "winter: cannot use hub: hub default changed; inspect `winter list hub` and \
                     retry\n",
                ),
                (
                    used(
                        Some("2.0.0"),
                        Err(ChangeError::Commit(
                            DefaultError::Busy("/c/l".into()).into(),
                        )),
                    ),
                    &[],
                    ReleaseAccess::Online,
                    "winter: cannot use hub 2.0.0: defaults busy: /c/l, held for 30 s; retry\n",
                ),
                (
                    used(Some("2.0.0"), Err(missing())),
                    &[],
                    ReleaseAccess::Offline,
                    "winter: cannot use hub 2.0.0: hub 2.0.0 is not cached\nwinter: run `winter \
                     install hub 2.0.0` without --offline or WINTER_OFFLINE to fetch it\n",
                ),
                (
                    used(Some("2.0.0"), Err(missing())),
                    &key,
                    ReleaseAccess::Offline,
                    "winter: cannot use hub 2.0.0: hub 2.0.0 is not cached\nwinter: run `env -u \
                     WINTER_HUB_RELEASE_REPO winter install hub 2.0.0` without --offline or \
                     WINTER_OFFLINE to fetch it\n",
                ),
                (
                    used(
                        None,
                        Err(ChangeError::Discovery(DiscoveryError::OfflineCatalog)),
                    ),
                    &[],
                    ReleaseAccess::Offline,
                    "winter: cannot use hub: release information requires online access; omit \
                     --offline and unset WINTER_OFFLINE\n",
                ),
                (
                    used(None, Err(ChangeError::Discovery(DiscoveryError::NoStable))),
                    &[],
                    ReleaseAccess::Online,
                    "winter: cannot use hub: no stable hub release for t; inspect `winter list hub \
                     --available`\n",
                ),
                (
                    used(
                        None,
                        Err(ChangeError::Discovery(DiscoveryError::Catalog(
                            crate::versions::CatalogError {
                                repository: "c5xlabs/winter-fleet",
                                page: 2,
                                cause: crate::versions::CatalogFault::InvalidPage,
                            },
                        ))),
                    ),
                    &[],
                    ReleaseAccess::Online,
                    "winter: cannot use hub: release discovery failed: catalog \
                     c5xlabs/winter-fleet, page 2: invalid catalog page\n",
                ),
                (
                    used(
                        None,
                        Err(ChangeError::Selection(DispatchError::InvalidConfig {
                            role: Role::Hub,
                            file: "/w/.winterrc".into(),
                            reason: "bad".into(),
                        })),
                    ),
                    &[],
                    ReleaseAccess::Online,
                    "",
                ),
            ];
            for (report, inherited, access, want) in cases {
                let reply = use_reply(&report, inherited, access, WAIT);
                assert!(reply.stdout.is_empty() && reply.exit_code == 1);
                let stderr = text(reply.stderr);
                if want.is_empty() {
                    assert!(stderr.starts_with("winter: cannot use hub: "), "{stderr}");
                    assert!(stderr.contains("/w/.winterrc"), "{stderr}");
                } else {
                    assert_eq!(stderr, want);
                }
            }
        }

        fn outcome(role: Role, result: Result<UpdateOutcome, ChangeError>) -> RoleUpdate {
            RoleUpdate {
                role,
                candidate: None,
                result,
                warnings: Vec::new(),
            }
        }

        fn updated_report(role: Option<Role>, check: bool, roles: Vec<RoleUpdate>) -> UpdateReport {
            UpdateReport {
                role,
                check,
                target: "t",
                roles,
            }
        }

        fn updated(write: DefaultWrite) -> Result<UpdateOutcome, ChangeError> {
            Ok(UpdateOutcome::Updated {
                default: v("1.9.0"),
                latest: v("1.10.0"),
                write,
            })
        }

        fn quiet() -> DefaultWrite {
            DefaultWrite {
                publication: Publication::Committed,
                overriding: None,
            }
        }

        fn rendered_update(report: &UpdateReport) -> (u8, String, String) {
            let reply = update_reply(report, &[], ReleaseAccess::Online, WAIT);
            (reply.exit_code, text(reply.stdout), text(reply.stderr))
        }

        #[test]
        fn update_renders_each_outcome_line() {
            let available = Ok(UpdateOutcome::Available {
                default: v("1.9.0"),
                latest: v("1.10.0"),
            });
            let ahead = Ok(UpdateOutcome::UpToDate {
                default: v("2.1.0-rc.1"),
                latest: v("2.0.0"),
            });
            let equal = Ok(UpdateOutcome::UpToDate {
                default: v("2.0.0"),
                latest: v("2.0.0"),
            });
            let report = updated_report(
                None,
                true,
                vec![
                    outcome(Role::Workspace, available),
                    outcome(Role::Hub, ahead),
                    outcome(Role::Runner, equal),
                ],
            );
            assert_eq!(
                rendered_update(&report),
                (
                    0,
                    "workspace 1.9.0 -> 1.10.0 available\n\
                     hub 2.1.0-rc.1 latest-stable 2.0.0 up-to-date\n\
                     runner 2.0.0 latest-stable 2.0.0 up-to-date\n"
                        .into(),
                    String::new()
                )
            );

            let current = Ok(UpdateOutcome::UpToDate {
                default: v("2.0.0"),
                latest: v("2.0.0"),
            });
            let report = updated_report(
                None,
                false,
                vec![
                    outcome(Role::Workspace, updated(quiet())),
                    outcome(Role::Hub, current),
                ],
            );
            assert_eq!(
                rendered_update(&report),
                (
                    0,
                    "workspace 1.9.0 -> 1.10.0 updated\nhub 2.0.0 up-to-date\n".into(),
                    String::new()
                )
            );

            for (role, stdout) in [
                (Some(Role::Runner), "runner no-default\n"),
                (None, "no defaults configured\n"),
            ] {
                for check in [false, true] {
                    assert_eq!(
                        rendered_update(&updated_report(role, check, Vec::new())),
                        (0, stdout.into(), String::new())
                    );
                }
            }
        }

        #[test]
        fn update_keeps_a_roles_notices_in_order_and_hides_no_other_failure() {
            let release = |role| crate::install::Release {
                role,
                version: v("1.10.0"),
                target: "t",
            };
            let mut workspace = outcome(
                Role::Workspace,
                updated(DefaultWrite {
                    publication: Publication::CommittedWithWarning(
                        "/c/winter".into(),
                        io::Error::other("sync"),
                    ),
                    overriding: Some(Selection {
                        role: Role::Workspace,
                        version: v("1.9.0"),
                        source: SelectionSource::Directory {
                            file: "/w/.winterrc".into(),
                        },
                    }),
                }),
            );
            workspace.warnings.push(crate::versions::FetchWarning {
                release: release(Role::Workspace),
                error: io::Error::other("dir"),
            });
            let mut hub = outcome(
                Role::Hub,
                Err(ChangeError::Commit(DefaultError::Stale.into())),
            );
            hub.candidate = Some(v("1.10.0"));
            let report = updated_report(None, false, vec![workspace, hub]);
            assert_eq!(
                rendered_update(&report),
                (
                    1,
                    "workspace 1.9.0 -> 1.10.0 updated\n".into(),
                    "winter: warning: installed workspace 1.10.0 but could not sync the cache \
                     directory: dir\n\
                     winter: /c/winter changed but durability is uncertain: sync\n\
                     winter: workspace 1.9.0 still selected by directory /w/.winterrc\n\
                     winter: cannot update hub 1.10.0: hub default changed; inspect `winter list \
                     hub` and retry\n"
                        .into()
                )
            );
        }

        #[test]
        fn update_failures_name_the_role_and_its_recovery() {
            let missing = ChangeError::Commit(CommitError::Ready(ReadyError::Missing {
                release: crate::install::Release {
                    role: Role::Hub,
                    version: v("2.0.0"),
                    target: "t",
                },
            }));
            let invalid = ChangeError::Selection(DispatchError::InvalidConfig {
                role: Role::Hub,
                file: "/w/.winterrc".into(),
                reason: "bad".into(),
            });
            for (error, want) in [
                (
                    ChangeError::Discovery(DiscoveryError::OfflineCatalog),
                    "release information requires online access; omit --offline and unset \
                     WINTER_OFFLINE",
                ),
                (
                    ChangeError::Discovery(DiscoveryError::NoStable),
                    "no stable hub release for t; inspect `winter list hub --available`",
                ),
                (
                    ChangeError::Commit(DefaultError::Busy("/c/l".into()).into()),
                    "defaults busy: /c/l, held for 30 s; retry",
                ),
                (
                    ChangeError::Commit(CommitError::Ready(ReadyError::Cache {
                        release: crate::install::Release {
                            role: Role::Hub,
                            version: v("2.0.0"),
                            target: "t",
                        },
                        cause: CacheError::Busy("/k/l".into()),
                    })),
                    "cache entry busy: /k/l, held for 30 s; retry",
                ),
                (
                    missing,
                    "hub 2.0.0 is not cached\nwinter: run `winter install hub 2.0.0` to fetch it",
                ),
                (invalid, "/w/.winterrc"),
            ] {
                let report =
                    updated_report(Some(Role::Hub), false, vec![outcome(Role::Hub, Err(error))]);
                let (code, stdout, stderr) = rendered_update(&report);
                assert_eq!((code, stdout.as_str()), (1, ""));
                assert!(
                    stderr.starts_with("winter: cannot update hub: "),
                    "{stderr}"
                );
                assert!(stderr.contains(want), "{want}: {stderr}");
                assert!(stderr.ends_with('\n'), "{stderr}");
            }
        }

        fn selection() -> Selection {
            Selection {
                role: Role::Hub,
                version: Version::parse("1.2.3").unwrap(),
                source: SelectionSource::Pin {
                    file: "/w/.winter/config.toml".into(),
                },
            }
        }

        #[test]
        fn which_writes_the_native_bytes_and_one_line_feed() {
            let path = PathBuf::from(OsString::from_vec(b"/c\xff/winter-hub".to_vec()));
            let reply = which_reply(&path);
            assert_eq!(reply.stdout, b"/c\xff/winter-hub\n");
            assert!(reply.stderr.is_empty() && reply.exit_code == 0);
        }

        #[test]
        fn failures_exit_1_with_empty_stdout_and_name_action_role_and_source() {
            let cases = [
                (
                    DispatchError::NoSelection {
                        role: Role::Hub,
                        searched: vec!["/w/.winterrc".into()],
                    },
                    "winter: cannot locate hub: no version is selected; searched:\n  /w/.winterrc\n",
                ),
                (
                    DispatchError::InvalidConfig {
                        role: Role::Hub,
                        file: "/w/.winterrc".into(),
                        reason: "bad".into(),
                    },
                    "winter: cannot locate hub: invalid configuration /w/.winterrc: bad\n",
                ),
                (
                    DispatchError::Cache {
                        selection: selection(),
                        cause: CacheError::Invalid(EntryFault::Executable("/x".into())),
                    },
                    "winter: cannot locate hub 1.2.3 (from /w/.winter/config.toml): invalid cache \
                     entry: unusable executable /x\n",
                ),
            ];
            for (error, want) in cases {
                let reply = manage_failure_reply(&WHICH, error, &[], ReleaseAccess::Online);
                assert!(reply.stdout.is_empty() && reply.exit_code == 1);
                assert_eq!(String::from_utf8(reply.stderr).unwrap(), want);
            }
            let missing = DispatchError::NotCached {
                selection: selection(),
                dir: "/c/hub".into(),
            };
            let reply = manage_failure_reply(&WHICH, missing, &[], ReleaseAccess::Offline);
            let text = String::from_utf8(reply.stderr).unwrap();
            assert!(reply.stdout.is_empty() && reply.exit_code == 1);
            assert!(
                text.starts_with("winter: cannot locate hub 1.2.3 (from "),
                "{text}"
            );
            assert!(
                text.contains("winter install hub 1.2.3` without --offline"),
                "{text}"
            );
        }
    }

    mod install {
        use crate::dispatch::DispatchError;
        use crate::install::{InstallError, InstallRequest, Release, RoleResult, SourceError};
        use crate::versions::{CatalogError, CatalogFault};

        use super::*;

        fn version(value: &str) -> Version {
            Version::parse(value).unwrap()
        }

        fn release() -> Release {
            Release {
                role: Role::Runner,
                version: version("1.9.2"),
                target: "test-target",
            }
        }

        fn result(
            role: Role,
            selected: Option<&str>,
            result: Result<InstallOutcome, InstallFailure>,
        ) -> RoleResult {
            RoleResult {
                role,
                version: selected.map(version),
                result,
            }
        }

        fn warned() -> Result<InstallOutcome, InstallFailure> {
            Ok(InstallOutcome::Fetched {
                sync_warning: Some(io::Error::other("not-synced")),
            })
        }

        fn refused() -> Result<InstallOutcome, InstallFailure> {
            Err(InstallFailure::Install(InstallError::Unusable {
                release: release(),
                reason: "refused".to_owned(),
            }))
        }

        fn report(results: Vec<RoleResult>) -> InstallReport {
            InstallReport {
                results,
                unselected: None,
                still_selected: None,
            }
        }

        fn reply(stdout: &str, stderr: &str, exit_code: u8) -> Reply {
            Reply {
                stdout: stdout.into(),
                stderr: stderr.into(),
                exit_code,
            }
        }

        const WARNING: &str = "winter: warning: installed hub 2.0.0 but could not sync the cache \
                               directory: not-synced\n";

        #[test]
        fn satisfied_roles_exit_zero_with_one_outcome_line_each() {
            let results = vec![
                result(
                    Role::Workspace,
                    Some("1.4.0"),
                    Ok(InstallOutcome::Fetched { sync_warning: None }),
                ),
                result(Role::Hub, Some("2.0.0"), Ok(InstallOutcome::AlreadyPresent)),
            ];
            assert_eq!(
                install_reply(report(results), &[]),
                reply(
                    "workspace 1.4.0 fetched\nhub 2.0.0 already-present\n",
                    "",
                    0
                )
            );
        }

        #[test]
        fn a_sync_warning_alone_keeps_the_install_successful() {
            let results = vec![result(Role::Hub, Some("2.0.0"), warned())];
            assert_eq!(
                install_reply(report(results), &[]),
                reply("hub 2.0.0 fetched\n", WARNING, 0)
            );
        }

        #[test]
        fn a_mixed_report_exits_one_with_messages_in_role_order() {
            let invalid = DispatchError::InvalidConfig {
                role: Role::Workspace,
                file: "/a/.winterrc".into(),
                reason: "broken\n".to_owned(),
            };
            let results = vec![
                result(Role::Workspace, None, Err(InstallFailure::Config(invalid))),
                result(Role::Hub, Some("2.0.0"), warned()),
                result(Role::Runner, Some("1.9.2"), refused()),
            ];
            let stderr = format!(
                "winter: cannot install workspace: invalid configuration /a/.winterrc: broken\n\
                 {WARNING}\
                 winter: cannot install runner 1.9.2: not a usable component: refused\n"
            );
            assert_eq!(
                install_reply(report(results), &[]),
                reply(
                    "workspace - failed\nhub 2.0.0 fetched\nrunner 1.9.2 failed\n",
                    &stderr,
                    1
                )
            );
        }

        #[test]
        fn each_install_error_is_the_cause_of_one_diagnostic() {
            let errors = [
                InstallError::Source {
                    release: release(),
                    cause: SourceError::UnknownVersion {
                        repository: "c5xlabs/winter-fleet".to_owned(),
                    },
                },
                InstallError::Source {
                    release: release(),
                    cause: SourceError::NotPublishedForTarget {
                        repository: "c5xlabs/winter-fleet".to_owned(),
                    },
                },
                InstallError::Source {
                    release: release(),
                    cause: SourceError::Network {
                        url: "https://example.com/a".to_owned(),
                        detail: "no bytes for 30 s".to_owned(),
                        bound: None,
                    },
                },
                InstallError::Source {
                    release: release(),
                    cause: SourceError::MalformedChecksum {
                        url: "https://example.com/a".to_owned(),
                    },
                },
                InstallError::ChecksumMismatch {
                    release: release(),
                    url: "https://example.com/a".to_owned(),
                },
                InstallError::Unusable {
                    release: release(),
                    reason: "refused".to_owned(),
                },
                InstallError::NeedsNewerWinter {
                    release: release(),
                    entry: None,
                    declared: 2,
                    supported: 1,
                },
                InstallError::InvalidEntry {
                    release: release(),
                    dir: "/cache/entry".into(),
                    reason: "no manifest".to_owned(),
                },
                InstallError::LockTimeout {
                    release: release(),
                    lock: "/cache/entry.lock".into(),
                },
                InstallError::Cache {
                    release: release(),
                    path: "/cache/entry".into(),
                    cause: io::Error::other("disk full"),
                },
            ];
            for error in errors {
                let line = format!("winter: cannot install runner 1.9.2: {error}\n");
                let results = vec![result(
                    Role::Runner,
                    Some("1.9.2"),
                    Err(InstallFailure::Install(error)),
                )];
                assert_eq!(
                    install_reply(report(results), &[]),
                    reply("runner 1.9.2 failed\n", &line, 1)
                );
            }
        }

        fn undiscovered(role: Role, error: DiscoveryError) -> RoleResult {
            let failure = InstallFailure::Discovery {
                role,
                target: "test-target",
                error,
            };
            result(role, None, Err(failure))
        }

        #[test]
        fn an_undiscovered_latest_has_no_version_and_names_its_cause() {
            let catalog = CatalogError {
                repository: "c5xlabs/winter-fleet",
                page: 2,
                cause: CatalogFault::InvalidPage,
            };
            for (error, cause) in [
                (
                    DiscoveryError::OfflineCatalog,
                    "release information requires online access; omit --offline and unset \
                     WINTER_OFFLINE",
                ),
                (
                    DiscoveryError::NoStable,
                    "no stable hub release for test-target; inspect `winter list hub --available`",
                ),
                (
                    DiscoveryError::Catalog(catalog),
                    "catalog c5xlabs/winter-fleet, page 2: invalid catalog page",
                ),
            ] {
                assert_eq!(
                    install_reply(report(vec![undiscovered(Role::Hub, error)]), &[]),
                    reply(
                        "hub - failed\n",
                        &format!("winter: cannot install hub: {cause}\n"),
                        1
                    )
                );
            }
        }

        #[test]
        fn a_surviving_selection_is_noted_beside_the_successful_row_and_its_warning() {
            let file = || PathBuf::from("/a/selects");
            for (source, word) in [
                (SelectionSource::Pin { file: file() }, "pin"),
                (SelectionSource::Directory { file: file() }, "directory"),
                (SelectionSource::UserDefault { file: file() }, "default"),
            ] {
                // Only the selected role's own result is noted.
                let mut noted = report(vec![
                    result(
                        Role::Workspace,
                        Some("3.0.0"),
                        Ok(InstallOutcome::AlreadyPresent),
                    ),
                    result(Role::Hub, Some("2.0.0"), warned()),
                ]);
                noted.still_selected = Some(Selection {
                    role: Role::Hub,
                    version: version("1.0.0"),
                    source,
                });
                let notice = format!(
                    "winter: installed hub 2.0.0; 1.0.0 still selected by {word} /a/selects\n"
                );
                assert_eq!(
                    install_reply(noted, &[]),
                    reply(
                        "workspace 3.0.0 already-present\nhub 2.0.0 fetched\n",
                        &format!("{WARNING}{notice}"),
                        0
                    )
                );
            }
        }

        fn offline(role: Role, selected: &str) -> RoleResult {
            let release = Release {
                role,
                version: version(selected),
                target: "test-target",
            };
            result(
                role,
                Some(selected),
                Err(InstallFailure::Install(InstallError::Source {
                    release,
                    cause: SourceError::Offline,
                })),
            )
        }

        #[test]
        fn an_offline_miss_names_the_install_to_run_online() {
            let results = vec![
                result(
                    Role::Workspace,
                    Some("1.4.0"),
                    Ok(InstallOutcome::AlreadyPresent),
                ),
                offline(Role::Hub, "2.0.0"),
            ];
            let stderr = "winter: cannot install hub 2.0.0: v2.0.0 is not cached and release \
                          access is offline\n\
                          winter: run `winter install hub 2.0.0` without --offline or \
                          WINTER_OFFLINE to fetch it\n";
            let want = reply(
                "workspace 1.4.0 already-present\nhub 2.0.0 failed\n",
                stderr,
                1,
            );
            assert_eq!(install_reply(report(results), &[]), want);
        }

        #[test]
        fn only_the_failed_roles_own_variable_unsets_it_for_the_retry() {
            let hint = |inherited: &[(&str, &str)]| {
                let inherited: Vec<(OsString, OsString)> = inherited
                    .iter()
                    .map(|(key, value)| (key.into(), value.into()))
                    .collect();
                let reply = install_reply(report(vec![offline(Role::Runner, "1.9.2")]), &inherited);
                let stderr = String::from_utf8(reply.stderr).unwrap();
                stderr.lines().nth(1).unwrap().to_owned()
            };
            let plain = "winter: run `winter install runner 1.9.2` without --offline or \
                         WINTER_OFFLINE to fetch it";
            assert_eq!(hint(&[]), plain);
            assert_eq!(hint(&[("WINTER_HUB_RELEASE_REPO", "a/b")]), plain);
            for value in ["a/b", "", "https://user:secret@host/r"] {
                let line = hint(&[("WINTER_RUNNER_RELEASE_REPO", value)]);
                assert_eq!(
                    line,
                    "winter: run `env -u WINTER_RUNNER_RELEASE_REPO winter install runner 1.9.2` \
                     without --offline or WINTER_OFFLINE to fetch it"
                );
                assert!(value.is_empty() || !line.contains(value), "{line}");
            }
        }

        #[test]
        fn an_offline_rehearsal_miss_keeps_its_source_and_the_forks_variable() {
            let reply = rehearsal_reply(
                &fork(),
                Path::new("/k/fork"),
                report(vec![offline(Role::Hub, "2.0.0")]),
            );
            assert_eq!(
                reply,
                Reply {
                    stdout: b"hub 2.0.0 failed\n".to_vec(),
                    stderr: b"winter: hub rehearsal from example/fork; XDG_CACHE_HOME=/k/fork\n\
                              winter: cannot install hub 2.0.0: v2.0.0 is not cached and release \
                              access is offline\n\
                              winter: run `winter install hub 2.0.0` without --offline or \
                              WINTER_OFFLINE to fetch it\n"
                        .to_vec(),
                    exit_code: 1,
                }
            );
        }

        #[test]
        fn no_selection_lists_the_searched_files_and_exits_one() {
            let report = InstallReport {
                results: vec![],
                unselected: Some(vec!["/a/.winterrc".into(), "/xdg/config.toml".into()]),
                still_selected: None,
            };
            let stderr = "winter: cannot install: no version is selected; searched:\n  \
                          /a/.winterrc\n  /xdg/config.toml\n";
            assert_eq!(install_reply(report, &[]), reply("", stderr, 1));
        }

        fn fork() -> ReleaseFork {
            let request = InstallRequest {
                release: Some((Role::Hub, version("2.0.0"))),
            };
            let inherited = [("WINTER_HUB_RELEASE_REPO".into(), "Example/Fork".into())];
            ReleaseFork::for_request(&request, &inherited)
                .unwrap()
                .unwrap()
        }

        #[test]
        fn a_rehearsal_leads_with_its_source_and_keeps_the_outcome() {
            let source = "winter: hub rehearsal from example/fork; XDG_CACHE_HOME=/k/fork\n";
            let results = vec![result(Role::Hub, Some("2.0.0"), warned())];
            assert_eq!(
                rehearsal_reply(&fork(), Path::new("/k/fork"), report(results)),
                reply("hub 2.0.0 fetched\n", &format!("{source}{WARNING}"), 0)
            );
            let results = vec![result(Role::Hub, Some("2.0.0"), refused())];
            let failed = "winter: cannot install hub 2.0.0: not a usable component: refused\n";
            assert_eq!(
                rehearsal_reply(&fork(), Path::new("/k/fork"), report(results)),
                reply("hub 2.0.0 failed\n", &format!("{source}{failed}"), 1)
            );
        }

        #[test]
        fn an_invalid_release_repo_names_only_the_variable() {
            let request = InstallRequest {
                release: Some((Role::Hub, version("2.0.0"))),
            };
            let inherited = [(
                "WINTER_HUB_RELEASE_REPO".into(),
                "https://user:secret@host/r".into(),
            )];
            let error = ReleaseFork::for_request(&request, &inherited).unwrap_err();
            assert_eq!(
                invalid_release_repo_reply(error, &version("2.0.0")),
                reply(
                    "hub 2.0.0 failed\n",
                    "winter: cannot install hub 2.0.0: WINTER_HUB_RELEASE_REPO must be owner/repo\n",
                    1
                )
            );
        }
    }

    #[test]
    fn dispatch_failures_render_their_subject_cause_and_exit_code() {
        let selection = || Selection {
            role: Role::Runner,
            version: Version::parse("1.9.2").unwrap(),
            source: SelectionSource::Pin {
                file: "/src/pin.toml".into(),
            },
        };
        let selected = "winter: cannot run runner 1.9.2 (from /src/pin.toml): ";
        let role = "winter: cannot run runner: ";
        let cases: [(DispatchError, u8, &str, &[&str]); 8] = [
            (
                DispatchError::NoSelection {
                    role: Role::Runner,
                    searched: vec!["/a/.winterrc".into(), "/xdg/config.toml".into()],
                },
                127,
                role,
                &["/a/.winterrc", "/xdg/config.toml"],
            ),
            (
                DispatchError::NotCached {
                    selection: selection(),
                    dir: "/cache/dir".into(),
                },
                127,
                role,
                &["1.9.2", "/src/pin.toml", "/cache/dir"],
            ),
            (
                DispatchError::InvalidConfig {
                    role: Role::Runner,
                    file: "/a/.winterrc".into(),
                    reason: "broken".into(),
                },
                126,
                role,
                &["/a/.winterrc", "broken"],
            ),
            (
                DispatchError::InvalidManifest {
                    selection: selection(),
                    file: "/cache/component.toml".into(),
                    reason: "broken".into(),
                },
                126,
                selected,
                &["/cache/component.toml", "broken"],
            ),
            (
                DispatchError::IncompatibleHandoff {
                    selection: selection(),
                    handoff: 7,
                },
                126,
                selected,
                &["handoff version 7", "supports 1"],
            ),
            (
                DispatchError::Replacement {
                    selection: selection(),
                    executable: "/cache/bin".into(),
                    source: std::io::ErrorKind::NotFound.into(),
                },
                126,
                selected,
                &["/cache/bin", "not found"],
            ),
            (
                DispatchError::Cache {
                    selection: selection(),
                    cause: CacheError::Invalid(EntryFault::UnsafePath("/cache/link".into())),
                },
                126,
                selected,
                &["unsafe entry path /cache/link"],
            ),
            (
                DispatchError::Cache {
                    selection: selection(),
                    cause: CacheError::Changed,
                },
                126,
                selected,
                &["cache entry changed; retry"],
            ),
        ];
        for (error, exit_code, prefix, body) in cases {
            let reply = dispatch_failure_reply(error, &[], ReleaseAccess::Online);
            let text = String::from_utf8(reply.stderr).unwrap();
            assert!(reply.stdout.is_empty());
            assert_eq!(reply.exit_code, exit_code, "{text}");
            assert!(text.starts_with(prefix), "{text}");
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            for part in body {
                assert!(text.contains(part), "{part}: {text}");
            }
        }
    }

    #[test]
    fn uncached_failures_render_the_command_that_installs_them() {
        for access in [ReleaseAccess::Online, ReleaseAccess::Offline] {
            uncached_failure_hints(access);
        }
    }

    fn uncached_failure_hints(access: ReleaseAccess) {
        let reply = |role, inherited: &[(OsString, OsString)]| {
            let error = DispatchError::NotCached {
                selection: Selection {
                    role,
                    version: Version::parse("1.9.2").unwrap(),
                    source: SelectionSource::Pin {
                        file: "/src/pin.toml".into(),
                    },
                },
                dir: "/cache/dir".into(),
            };
            let reply = dispatch_failure_reply(error, inherited, access);
            assert!(reply.stdout.is_empty());
            assert_eq!(reply.exit_code, 127);
            String::from_utf8(reply.stderr).unwrap()
        };
        let variables = [
            (Role::Workspace, "WINTER_WORKSPACE_RELEASE_REPO"),
            (Role::Hub, "WINTER_HUB_RELEASE_REPO"),
            (Role::Runner, "WINTER_RUNNER_RELEASE_REPO"),
        ];
        for (role, own) in variables {
            let name = role.name();
            let online = match access {
                ReleaseAccess::Online => "",
                ReleaseAccess::Offline => " without --offline or WINTER_OFFLINE",
            };
            let lines = |unset: &str| {
                format!(
                    "winter: cannot run {name}: version 1.9.2 (from /src/pin.toml) is not \
                     cached; expected /cache/dir\n\
                     winter: run `{unset}winter install {name} 1.9.2`{online} to fetch it\n"
                )
            };
            assert_eq!(reply(role, &[]), lines(""));
            let unrelated: Vec<(OsString, OsString)> = variables
                .iter()
                .filter(|(other, _)| *other != role)
                .map(|(_, key)| (key.into(), "example/fork".into()))
                .collect();
            assert_eq!(reply(role, &unrelated), lines(""));
            for value in ["example/fork", "", "https://user:secret@example.invalid"] {
                let inherited = [(own.into(), value.into())];
                assert_eq!(reply(role, &inherited), lines(&format!("env -u {own} ")));
            }
        }
    }

    #[test]
    fn legacy_failures_render_their_path_cause_and_exit_code() {
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "denied-cause");
        let sync = |raw| LegacyError::Sync {
            executable: "/bin/uv".into(),
            status: ExitStatus::from_raw(raw),
        };
        let replacement = |errno| LegacyError::Replacement {
            executable: "/venv/bin/winter".into(),
            source: io::Error::from_raw_os_error(errno),
        };
        let cases: [(LegacyError, u8, &[&str]); 12] = [
            (LegacyError::NoWorkspace, 1, &["no workspace found"]),
            (
                LegacyError::Disabled {
                    file: "/ws/config.toml".into(),
                },
                2,
                &["/ws/config.toml", "enable-legacy-winter = true"],
            ),
            (
                LegacyError::MissingCli {
                    dir: "/ws/cli".into(),
                },
                1,
                &["missing legacy CLI directory /ws/cli"],
            ),
            (
                LegacyError::InvalidSource {
                    path: "/src".into(),
                    reason: "bad-source".into(),
                },
                1,
                &["/src", "bad-source"],
            ),
            (
                LegacyError::InvalidConfig {
                    file: "/ws/config.toml".into(),
                    reason: "first line\nsecond line\n".into(),
                },
                126,
                &["/ws/config.toml", "first line", "second line"],
            ),
            (
                LegacyError::Setup {
                    path: "/venv".into(),
                    source: denied(),
                },
                126,
                &["/venv", "denied-cause"],
            ),
            (
                LegacyError::Busy {
                    venv: "/venv".into(),
                },
                1,
                &["/venv", "retry after the active command or setup finishes"],
            ),
            // A raw wait status: an exit code is in the high byte, a signal in the low one.
            (sync(3 << 8), 3, &["/bin/uv", "exit status: 3"]),
            (sync(libc::SIGINT), 130, &["/bin/uv", "signal: 2"]),
            (sync(libc::SIGTERM), 143, &["/bin/uv", "signal: 15"]),
            (
                replacement(libc::ENOENT),
                127,
                &["/venv/bin/winter", "os error 2"],
            ),
            (
                replacement(libc::EACCES),
                126,
                &["/venv/bin/winter", "os error 13"],
            ),
        ];
        for (error, exit_code, wanted) in cases {
            let reply = legacy_failure_reply(error);
            let text = String::from_utf8(reply.stderr).unwrap();
            assert_eq!(reply.exit_code, exit_code, "{text}");
            assert!(reply.stdout.is_empty());
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{text}");
            for line in text.lines() {
                assert!(
                    line.starts_with("winter: cannot run legacy workspace: "),
                    "{text}"
                );
            }
            for part in wanted {
                assert!(text.contains(part), "{part}: {text}");
            }
        }
    }
}
