mod apply;
mod compare;
mod files;
mod native;
mod preview;
mod save;
mod selector;
mod tui;

use rclrs::*;
use ros_env::rcl_interfaces::{
    msg::ParameterValue,
    srv::{
        GetParameters, GetParameters_Request, GetParameters_Response, ListParameters,
        ListParameters_Request, ListParameters_Response,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io::{self, IsTerminal, Write},
    process::ExitCode,
    sync::{Mutex, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const USAGE: &str = "Usage: anbai --help | anbai --version | anbai nodes | anbai fetch /fully/qualified/node | anbai preview FILE /fully/qualified/node PARAMETER YAML_SCALAR | anbai compare FILE /fully/qualified/node [--differences-only] | anbai tui FILE [/fully/qualified/node] | anbai tui --file FILE [--file FILE ...] [--node /fully/qualified/node] | anbai apply FILE /fully/qualified/node [--parameter NAME] [-n|--dry-run | -y|--yes] | anbai save FILE /fully/qualified/node [--parameter NAME [--shared-selector PATTERN]] [-n|--dry-run | -y|--yes]";
const DISCOVERY: Duration = Duration::from_secs(5);
const RESPONSE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(100);
// Exclude only helper node identities actually created by this process.
// A separate process or user node is still part of the observed graph.
static OWNED_ROS_NAMES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteMode {
    Confirm,
    DryRun,
    Yes,
}

#[derive(Debug, PartialEq, Eq)]
enum Command<'a> {
    Help,
    Version,
    Nodes,
    Fetch(&'a str),
    Compare(&'a str, &'a str, bool),
    Tui(Vec<&'a str>, Option<&'a str>),
    Write {
        path: &'a str,
        target: &'a str,
        direction: write::Direction,
        scope: write::Scope,
        mode: WriteMode,
    },
    Preview(&'a str, &'a str, &'a str, &'a str),
}

fn parse<'a>(args: &[&'a str]) -> std::result::Result<Command<'a>, &'static str> {
    match args {
        [] | ["--help" | "-h"] => Ok(Command::Help),
        ["--version" | "-V"] => Ok(Command::Version),
        ["nodes"] => Ok(Command::Nodes),
        [action @ ("apply" | "save"), rest @ ..] => parse_write(action, rest),
        ["tui", path] if !path.starts_with('-') => Ok(Command::Tui(vec![path], None)),
        ["tui", path, fqn] if !path.starts_with('-') && valid_fqn(fqn) => {
            Ok(Command::Tui(vec![path], Some(fqn)))
        }
        ["tui", "--file", ..] => {
            let mut files = Vec::new();
            let mut target = None;
            let mut options = args[1..].chunks_exact(2);
            for option in &mut options {
                match option {
                    ["--file", file] if !file.is_empty() && !file.starts_with("--") => {
                        if files.contains(file) {
                            return Err("duplicate TUI file");
                        }
                        files.push(*file);
                    }
                    ["--node", name] if target.is_none() && valid_fqn(name) => {
                        target = Some(*name);
                    }
                    _ => return Err("expected --file FILE or --node /fully/qualified/node"),
                }
            }
            if files.is_empty() || !options.remainder().is_empty() {
                return Err("expected --file FILE or --node /fully/qualified/node");
            }
            Ok(Command::Tui(files, target))
        }
        ["compare", path, fqn] if valid_fqn(fqn) => Ok(Command::Compare(path, fqn, false)),
        ["compare", path, fqn, "--differences-only"] if valid_fqn(fqn) => {
            Ok(Command::Compare(path, fqn, true))
        }
        ["preview", path, fqn, parameter, token] if valid_fqn(fqn) => {
            Ok(Command::Preview(path, fqn, parameter, token))
        }
        ["fetch", fqn] if valid_fqn(fqn) => Ok(Command::Fetch(fqn)),
        ["fetch", _] => {
            Err("fetch requires a fully qualified ROS node name, e.g. /robot/controller")
        }
        _ => Err("unknown command or incorrect arguments"),
    }
}

fn parse_write<'a>(
    action: &str,
    args: &[&'a str],
) -> std::result::Result<Command<'a>, &'static str> {
    let mut mode = WriteMode::Confirm;
    let mut parameter = None;
    let mut shared = None;
    let mut positional = Vec::new();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "-n" | "--dry-run" if mode == WriteMode::Confirm => mode = WriteMode::DryRun,
            "-y" | "--yes" if mode == WriteMode::Confirm => mode = WriteMode::Yes,
            "--parameter" if parameter.is_none() => {
                parameter = Some(
                    args.next()
                        .filter(|name| !name.is_empty() && !name.starts_with('-'))
                        .ok_or("expected --parameter NAME")?,
                );
            }
            "--shared-selector" if action == "save" && shared.is_none() => {
                shared = Some(
                    args.next()
                        .filter(|selector| {
                            selector::valid_selector(selector) && !valid_fqn(selector)
                        })
                        .ok_or("expected --shared-selector with a wildcard pattern")?,
                );
            }
            value if !value.starts_with('-') => positional.push(value),
            _ => return Err("unknown or duplicate write option"),
        }
    }
    let [path, target] = positional.as_slice() else {
        return Err("expected FILE /fully/qualified/node");
    };
    if path.is_empty() || !valid_fqn(target) {
        return Err("expected FILE /fully/qualified/node");
    }
    let (direction, scope) = match (action, parameter, shared) {
        ("save", Some(name), Some(selector)) => (
            write::Direction::SaveShared,
            write::Scope::SharedParameter {
                name: name.to_owned(),
                selector: selector.to_owned(),
            },
        ),
        (_, _, Some(_)) => return Err("--shared-selector requires --parameter NAME"),
        (action, parameter, None) => (
            if action == "apply" {
                write::Direction::Apply
            } else {
                write::Direction::Save
            },
            parameter.map_or(write::Scope::All, |name| {
                write::Scope::Parameter(name.to_owned())
            }),
        ),
    };
    Ok(Command::Write {
        path: *path,
        target: *target,
        direction,
        scope,
        mode,
    })
}

fn valid_fqn(name: &str) -> bool {
    name.strip_prefix('/').is_some_and(|path| {
        path.split('/').all(|part| {
            let mut bytes = part.bytes();
            bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    })
}

fn fqn(namespace: &str, name: &str) -> String {
    format!("{}/{name}", namespace.trim_end_matches('/'))
}

// Keep the service request and reply types explicit at each call site.
macro_rules! read_service {
    ($executor:expr, $node:expr, $target:expr, $suffix:literal, $service:ty, $reply:ty, $request:expr) => {{
        let service_name = format!("{}/{}", $target, $suffix);
        let client = $node.create_client::<$service>(service_name.as_str())?;
        let end = Instant::now() + DISCOVERY;
        while !client.service_is_ready()? {
            if Instant::now() >= end {
                return Err(format!("service discovery timed out: {service_name}").into());
            }
            $executor
                .spin(SpinOptions::spin_once().timeout(POLL))
                .timeout_ok()
                .first_error()?;
        }
        let (tx, rx) = mpsc::channel();
        let pending = client
            .call_then($request, move |response: $reply| {
                let _ = tx.send(response);
            })
            .map_err(|e| format!("request could not be sent to {service_name}: {e:?}"))?;
        $executor
            .spin(
                SpinOptions::new()
                    .timeout(RESPONSE)
                    .until_promise_resolved(pending),
            )
            .timeout_ok()
            .first_error()?;
        rx.try_recv()
            .map_err(|_| format!("response timed out: {service_name}"))?
    }};
}

mod write;

fn render(value: &ParameterValue) -> Result<(&'static str, String)> {
    let formatted = match value.type_ {
        0 => ("not_set", String::new()),
        1 => ("bool", format!("{}", value.bool_value)),
        2 => ("integer", format!("{}", value.integer_value)),
        3 => ("double", format!("{:?}", value.double_value)),
        4 => ("string", format!("{:?}", value.string_value)),
        5 => ("byte_array", format!("{:?}", value.byte_array_value)),
        6 => ("bool_array", format!("{:?}", value.bool_array_value)),
        7 => ("integer_array", format!("{:?}", value.integer_array_value)),
        8 => ("double_array", format!("{:?}", value.double_array_value)),
        9 => ("string_array", format!("{:?}", value.string_array_value)),
        kind => return Err(format!("unknown ROS parameter type: {kind}").into()),
    };
    Ok(formatted)
}

fn local_ros() -> Result<(Context, Executor, Node, String)> {
    let context = Context::default_from_env()?;
    let executor = context.create_basic_executor();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let local_name = format!("anbai_cli_{}_{now}", std::process::id());
    let node = executor.create_node(local_name.as_str())?;
    OWNED_ROS_NAMES
        .lock()
        .map_err(|_| "local ROS node registry unavailable")?
        .insert(node.fully_qualified_name());

    Ok((context, executor, node, local_name))
}

fn discover_names(
    executor: &mut Executor,
    node: &Node,
    local_name: &str,
    discovery_window: Duration,
) -> Result<Vec<String>> {
    // DDS discovery is asynchronous. A bounded snapshot, not an inventory.
    let end = Instant::now() + discovery_window;
    while Instant::now() < end {
        executor
            .spin(SpinOptions::spin_once().timeout(POLL))
            .timeout_ok()
            .first_error()?;
    }
    let mut names: Vec<_> = node
        .get_node_names()?
        .into_iter()
        .filter(|entry| entry.name != local_name)
        .map(|entry| fqn(&entry.namespace, &entry.name))
        .collect();
    names.sort_unstable();

    Ok(names)
}

// Shared Save observes concrete application nodes, not our own disposable
// service clients. DDS may briefly retain a previous local helper after drop.
fn discover_shared_names(
    executor: &mut Executor,
    node: &Node,
    local_name: &str,
    discovery_window: Duration,
) -> Result<Vec<String>> {
    let mut names = discover_names(executor, node, local_name, discovery_window)?;
    let owned = OWNED_ROS_NAMES
        .lock()
        .map_err(|_| "local ROS node registry unavailable")?;
    names.retain(|name| !owned.contains(name));
    Ok(names)
}

fn read_live(
    executor: &mut Executor,
    node: &Node,
    target: &str,
    names: &[String],
) -> Result<(Vec<String>, Vec<ParameterValue>)> {
    if names
        .iter()
        .filter(|name| name.as_str() == target)
        .take(2)
        .count()
        == 2
    {
        return Err(format!("multiple visible nodes match {target}").into());
    }

    let listed = read_service!(
        executor,
        node,
        target,
        "list_parameters",
        ListParameters,
        ListParameters_Response,
        ListParameters_Request {
            prefixes: vec![],
            depth: 0
        }
    );
    let mut parameters = listed.result.names;
    parameters.sort_unstable();
    parameters.dedup();
    let values = if parameters.is_empty() {
        Vec::new()
    } else {
        let reply = read_service!(
            executor,
            node,
            target,
            "get_parameters",
            GetParameters,
            GetParameters_Response,
            GetParameters_Request {
                names: parameters.clone()
            }
        );
        if parameters.len() != reply.values.len() {
            return Err(format!("parameter response length mismatch from {target}").into());
        }
        reply.values
    };
    Ok((parameters, values))
}

// Shared YAML and live typed observations; no set service or file write.
fn comparison_snapshot(
    path: &std::path::Path,
    target: &str,
) -> Result<(Vec<compare::ComparisonRow>, bool)> {
    let (file, effective, mut origins) = compare::read_tui_file(path, target)?;
    let (_context, mut executor, node, local_name) = local_ros()?;
    let names = discover_names(
        &mut executor,
        &node,
        &local_name,
        Duration::from_millis(300),
    )?;
    let (parameters, values) = read_live(&mut executor, &node, target, &names)?;
    let live = parameters.into_iter().zip(values).collect();
    let mut rows = compare::comparison_rows(&file, &live)?;
    for row in &mut rows {
        row.origin = origins.remove(&row.name);
    }
    Ok((rows, effective))
}

fn run(command: Command<'_>, mut out: impl Write, interactive: bool) -> Result<()> {
    if command == Command::Help {
        writeln!(out, "{USAGE}")?;
        return Ok(());
    }

    if command == Command::Version {
        writeln!(out, "anbai {}", env!("CARGO_PKG_VERSION"))?;
        return Ok(());
    }

    if let Command::Preview(path, node, parameter, token) = command {
        return preview::run(std::path::Path::new(path), node, parameter, token, out);
    }

    if let Command::Write {
        path,
        target,
        direction,
        scope,
        mode,
    } = command
    {
        return run_write(path, target, direction, scope, mode, out, interactive);
    }
    // Validate a bounded file snapshot before starting ROS discovery.
    let file = match command {
        Command::Compare(path, target, _) => Some(compare::read_effective_file(
            std::path::Path::new(path),
            target,
        )?),
        _ => None,
    };
    let (_context, mut executor, node, local_name) = local_ros()?;

    // DDS discovery is asynchronous. This is a bounded snapshot, not a full inventory.
    let discovery_window = match command {
        Command::Nodes => Duration::from_secs(2),
        Command::Fetch(_) | Command::Compare(..) => Duration::from_millis(300),
        Command::Help
        | Command::Version
        | Command::Preview(..)
        | Command::Tui(..)
        | Command::Write { .. } => {
            unreachable!()
        }
    };
    let names = discover_names(&mut executor, &node, &local_name, discovery_window)?;

    if command == Command::Nodes {
        for name in names {
            writeln!(out, "{name}")?;
        }
        return Ok(());
    }
    let target = match command {
        Command::Fetch(target) | Command::Compare(_, target, _) => target,
        _ => unreachable!(),
    };
    let (parameters, values) = read_live(&mut executor, &node, target, &names)?;
    if let Some(file) = file {
        let live: BTreeMap<_, _> = parameters.into_iter().zip(values).collect();
        let differences_only = matches!(command, Command::Compare(_, _, true));
        return compare::write_comparison(&file, &live, differences_only, out);
    }
    let rendered = values.iter().map(render).collect::<Result<Vec<_>>>()?;
    for (name, (kind, value)) in parameters.iter().zip(rendered) {
        writeln!(out, "{name:?}\t{kind}\t{value}")?;
    }
    Ok(())
}

fn run_write(
    path: &str,
    target: &str,
    direction: write::Direction,
    scope: write::Scope,
    mode: WriteMode,
    mut out: impl Write,
    interactive: bool,
) -> Result<()> {
    let plan = write::Plan::prepare_cli(std::path::Path::new(path), target, direction, scope)?;
    let applying = direction == write::Direction::Apply;
    let no_write = if applying {
        "no update sent"
    } else {
        "file not saved"
    };
    if plan.array_resize() && !plan.effective() {
        writeln!(out, "Warning: {}", save::RESIZE_WARNING)?;
    }
    if mode == WriteMode::DryRun {
        writeln!(out, "dry-run: {} parameter(s); {no_write}", plan.count())?;
        if plan.effective() {
            writeln!(out, "{}", plan.description())?;
        } else {
            plan.write_cli_values(&mut out)?;
        }
        return Ok(());
    }
    if plan.count() == 0 {
        let message = if applying {
            "no request sent"
        } else {
            no_write
        };
        writeln!(out, "no changes; {message}")?;
        return Ok(());
    }
    if mode == WriteMode::Confirm {
        if !interactive {
            let action = if applying { "apply" } else { "save" };
            return Err(format!("confirmation requires a terminal; use --dry-run to inspect or --yes to {action}; {no_write}").into());
        }
        if applying {
            writeln!(
                out,
                "Proposed changes to {target}: {} parameter(s)",
                plan.count()
            )?;
        } else {
            writeln!(
                out,
                "Proposed changes from {target} to {path:?}: {} parameter(s)",
                plan.count()
            )?;
        }
        if plan.effective() {
            writeln!(out, "{}", plan.description())?;
        } else {
            plan.write_cli_values(&mut out)?;
        }
        let prompt = if applying {
            "Apply these changes? [y/N] "
        } else {
            "Save these changes? [y/N] "
        };
        if !apply::confirm(io::stdin().lock(), &mut out, prompt)? {
            let action = if applying { "apply" } else { "save" };
            return Err(format!("{action} cancelled; {no_write}").into());
        }
    } else if plan.effective() {
        // Even unattended wildcard writes must report the explicit write scope
        // and, for Shared Save, its bounded impact audit before committing.
        writeln!(out, "{}", plan.description())?;
        out.flush()?;
    }
    writeln!(out, "{}", plan.execute()?)?;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(args) = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        eprintln!("anbai: arguments must be valid UTF-8");
        return ExitCode::from(2);
    };
    let command = match parse(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("anbai: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let result = if let Command::Tui(files, target) = command {
        tui::run(&files, target)
    } else {
        run(command, io::stdout().lock(), interactive)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("anbai: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_reports_package_version() {
        for flag in ["--version", "-V"] {
            let command = parse(&[flag]).unwrap();
            assert_eq!(command, Command::Version);
            let mut out = Vec::new();
            run(command, &mut out, false).unwrap();
            assert_eq!(
                out,
                concat!("anbai ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
            );
        }
        assert!(parse(&["--version", "extra"]).is_err());
    }

    #[test]
    fn parses_only_absolute_fetch_targets() {
        assert_eq!(
            parse(&["fetch", "/robot/controller"]),
            Ok(Command::Fetch("/robot/controller"))
        );
        for invalid in [
            "robot/controller",
            "/",
            "/robot/",
            "/robot//controller",
            "/a-b",
            "/a/9",
            "/a/../b",
            "/a/~",
        ] {
            assert!(parse(&["fetch", invalid]).is_err(), "{invalid}");
        }
        assert_eq!(
            parse(&["tui", "robot.yaml", "/robot/controller"]),
            Ok(Command::Tui(vec!["robot.yaml"], Some("/robot/controller")))
        );
        assert_eq!(
            parse(&["tui", "robot.yaml"]),
            Ok(Command::Tui(vec!["robot.yaml"], None))
        );
        assert_eq!(
            parse(&[
                "tui",
                "--file",
                "robot.yaml",
                "--file",
                "drive.yaml",
                "--node",
                "/drive"
            ]),
            Ok(Command::Tui(
                vec!["robot.yaml", "drive.yaml"],
                Some("/drive")
            ))
        );
        assert!(parse(&["tui", "--file", "robot.yaml", "--file", "robot.yaml"]).is_err());
        assert!(parse(&["tui", "--file"]).is_err());
        assert!(parse(&["tui", "robot.yaml", "relative"]).is_err());
        assert!(parse(&["tui", "robot.yaml", "/robot/controller", "-y"]).is_err());
        assert_eq!(
            parse(&["compare", "robot.yaml", "/robot/controller"]),
            Ok(Command::Compare("robot.yaml", "/robot/controller", false))
        );
        assert_eq!(
            parse(&[
                "compare",
                "robot.yaml",
                "/robot/controller",
                "--differences-only"
            ]),
            Ok(Command::Compare("robot.yaml", "/robot/controller", true))
        );
        assert!(parse(&["compare", "robot.yaml", "/robot/controller", "--unknown"]).is_err());
        assert!(parse(&["compare", "robot.yaml", "relative"]).is_err());
        for (action, direction) in [
            ("apply", write::Direction::Apply),
            ("save", write::Direction::Save),
        ] {
            let expected = |mode| Command::Write {
                path: "robot.yaml",
                target: "/robot/controller",
                direction,
                scope: write::Scope::All,
                mode,
            };
            assert_eq!(
                parse(&[action, "robot.yaml", "/robot/controller"]),
                Ok(expected(WriteMode::Confirm))
            );
            for (flag, mode) in [
                ("--dry-run", WriteMode::DryRun),
                ("-n", WriteMode::DryRun),
                ("--yes", WriteMode::Yes),
                ("-y", WriteMode::Yes),
            ] {
                assert_eq!(
                    parse(&[action, "robot.yaml", "/robot/controller", flag]),
                    Ok(expected(mode))
                );
                assert_eq!(
                    parse(&[action, flag, "robot.yaml", "/robot/controller"]),
                    Ok(expected(mode))
                );
            }
        }
        assert_eq!(
            parse(&[
                "apply",
                "robot.yaml",
                "/robot/controller",
                "--parameter",
                "gain",
                "-n"
            ]),
            Ok(Command::Write {
                path: "robot.yaml",
                target: "/robot/controller",
                direction: write::Direction::Apply,
                scope: write::Scope::Parameter("gain".into()),
                mode: WriteMode::DryRun,
            })
        );
        assert_eq!(
            parse(&[
                "save",
                "--shared-selector",
                "/robot/*",
                "robot.yaml",
                "/robot/controller",
                "--parameter",
                "gain",
                "-n"
            ]),
            Ok(Command::Write {
                path: "robot.yaml",
                target: "/robot/controller",
                direction: write::Direction::SaveShared,
                scope: write::Scope::SharedParameter {
                    name: "gain".into(),
                    selector: "/robot/*".into()
                },
                mode: WriteMode::DryRun,
            })
        );
        for invalid in [
            vec![
                "apply",
                "robot.yaml",
                "/robot/controller",
                "--shared-selector",
                "/robot/*",
                "--parameter",
                "gain",
            ],
            vec![
                "save",
                "robot.yaml",
                "/robot/controller",
                "--shared-selector",
                "/robot/*",
            ],
            vec![
                "save",
                "robot.yaml",
                "/robot/controller",
                "--shared-selector",
                "/robot/controller",
                "--parameter",
                "gain",
            ],
            vec![
                "save",
                "robot.yaml",
                "/robot/controller",
                "--parameter",
                "gain",
                "--parameter",
                "gain",
            ],
            vec![
                "save",
                "robot.yaml",
                "/robot/controller",
                "--parameter",
                "-y",
            ],
        ] {
            assert!(parse(&invalid).is_err(), "{invalid:?}");
        }
        assert!(parse(&["save", "robot.yaml", "/robot/controller", "-n", "-y"]).is_err());
        assert!(parse(&["apply", "robot.yaml", "/robot/controller", "-n", "-y"]).is_err());
        assert!(parse(&["apply", "robot.yaml", "/robot/controller", "--execute"]).is_err());
        assert!(parse(&["apply", "robot.yaml", "/robot/controller", "--force"]).is_err());
        assert!(parse(&["apply", "robot.yaml", "relative", "--yes"]).is_err());
        assert!(parse(&["push", "/robot/controller"]).is_err());
        assert!(parse(&["nodes", "extra"]).is_err());
    }

    #[test]
    fn names_and_parameter_values_are_unambiguous() {
        assert_eq!(fqn("/", "controller"), "/controller");
        assert_eq!(fqn("/robot", "controller"), "/robot/controller");
        let value = ParameterValue {
            type_: 4,
            string_value: "x\ny\tz".into(),
            ..Default::default()
        };
        assert_eq!(render(&value).unwrap(), ("string", "\"x\\ny\\tz\"".into()));
        let empty = ParameterValue {
            type_: 7,
            ..Default::default()
        };
        assert_eq!(render(&empty).unwrap(), ("integer_array", "[]".into()));
        assert!(
            render(&ParameterValue {
                type_: 255,
                ..Default::default()
            })
            .is_err()
        );
    }
}
