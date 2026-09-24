//! CLI client for the kui devtools channel. Sends one command, prints the
//! JSON response. Exit code 1 on an `Error` response, 2 on connection failure.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use clap::{Parser, Subcommand};
use kui::devtools::{DevtoolsCommand, DevtoolsResponse, Target};

#[derive(Parser)]
#[command(author, version, about)]
struct Cli {
    /// Socket path (default: $KUI_DEVTOOLS_SOCK).
    #[arg(long, env = "KUI_DEVTOOLS_SOCK")]
    sock: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Resolve a target to id + bounds without acting.
    Find {
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Dump every accessibility node (id, role, label, value, bounds).
    Tree,
    /// Dump every command candidate with the reasons it would or would not
    /// resolve. Answers "why did this key do nothing?".
    Commands,
    /// Move the pointer without pressing (hover).
    Hover {
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Left click (press + release) at the target.
    Click {
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Press at `from`, move to `to`, release.
    Drag {
        // "from" target — exactly one required.
        #[arg(long, group = "from_group")]
        from_label: Option<String>,
        #[arg(long, group = "from_group")]
        from_key: Option<String>,
        #[arg(long, group = "from_group")]
        from_role: Option<String>,
        #[arg(long, group = "from_group")]
        from_text: Option<String>,
        /// Explicit from-point: --from-at X Y
        #[arg(long, num_args = 2, value_names = ["X", "Y"], group = "from_group")]
        from_at: Option<Vec<f32>>,
        // "to" target — exactly one required.
        #[arg(long, group = "to_group")]
        to_label: Option<String>,
        #[arg(long, group = "to_group")]
        to_key: Option<String>,
        #[arg(long, group = "to_group")]
        to_role: Option<String>,
        #[arg(long, group = "to_group")]
        to_text: Option<String>,
        /// Explicit to-point: --to-at X Y
        #[arg(long, num_args = 2, value_names = ["X", "Y"], group = "to_group")]
        to_at: Option<Vec<f32>>,
    },
    /// Press the left pointer button at the target, leaving it held.
    PointerDown {
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Move the pointer to the target without changing button state.
    PointerMove {
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Release the left pointer button at the target.
    PointerUp {
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Inject a window-focus lifecycle transition.
    WindowFocus {
        #[arg(action = clap::ArgAction::Set)]
        focused: bool,
    },
    /// Type unicode text into the focused element.
    Type { text: String },
    /// Press + release a named key (e.g. "Enter", "Tab", "Escape").
    Key { name: String },
    /// Scroll by pixel delta at the target.
    Scroll {
        dx: f64,
        dy: f64,
        #[command(flatten)]
        t: TargetArgs,
    },
    /// Report hovered/focused element + cursor style.
    Cursor,
    /// Pump rebuild/layout until the view settles (bounded).
    WaitIdle,
    /// Render the current frame to a PNG at `path`.
    Screenshot { path: String },
}

/// Exactly one of these target selectors is required.
#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct TargetArgs {
    /// Accessible label (exact match).
    #[arg(long)]
    label: Option<String>,
    /// `.key(...)` value hashed via `Key::hash_to_u64`.
    #[arg(long)]
    key: Option<String>,
    /// Accessibility role name (snake_case), first match.
    #[arg(long)]
    role: Option<String>,
    /// A Label-role node whose text matches exactly.
    #[arg(long)]
    text: Option<String>,
    /// Explicit view-space coordinate: --at X Y
    #[arg(long, num_args = 2, value_names = ["X", "Y"])]
    at: Option<Vec<f32>>,
}

impl TargetArgs {
    fn into_target(self) -> Target {
        if let Some(l) = self.label {
            Target::Label(l)
        } else if let Some(k) = self.key {
            Target::Key(k)
        } else if let Some(r) = self.role {
            Target::Role(r)
        } else if let Some(t) = self.text {
            Target::Text(t)
        } else if let Some(p) = self.at {
            Target::Point { x: p[0], y: p[1] }
        } else {
            unreachable!("clap group guarantees exactly one selector")
        }
    }
}

/// Build a `Target` from the flat `--from-*` args on the `Drag` subcommand.
fn drag_target(
    label: Option<String>,
    key: Option<String>,
    role: Option<String>,
    text: Option<String>,
    at: Option<Vec<f32>>,
    side: &str,
) -> Target {
    if let Some(l) = label {
        Target::Label(l)
    } else if let Some(k) = key {
        Target::Key(k)
    } else if let Some(r) = role {
        Target::Role(r)
    } else if let Some(t) = text {
        Target::Text(t)
    } else if let Some(p) = at {
        Target::Point { x: p[0], y: p[1] }
    } else {
        // clap `group` enforces that one is provided; this path is unreachable
        // in normal operation but gives a clear message if the group config
        // ever changes.
        eprintln!("drag: no {side} target specified");
        #[allow(clippy::exit, reason = "CLI tool — process::exit is intentional")]
        std::process::exit(2);
    }
}

fn build_command(cmd: Cmd) -> DevtoolsCommand {
    match cmd {
        Cmd::Find { t } => DevtoolsCommand::Find {
            target: t.into_target(),
        },
        Cmd::Tree => DevtoolsCommand::Tree,
        Cmd::Commands => DevtoolsCommand::Commands,
        Cmd::Hover { t } => DevtoolsCommand::Hover {
            target: t.into_target(),
        },
        Cmd::Click { t } => DevtoolsCommand::Click {
            target: t.into_target(),
        },
        Cmd::Drag {
            from_label,
            from_key,
            from_role,
            from_text,
            from_at,
            to_label,
            to_key,
            to_role,
            to_text,
            to_at,
        } => DevtoolsCommand::Drag {
            from: drag_target(from_label, from_key, from_role, from_text, from_at, "from"),
            to: drag_target(to_label, to_key, to_role, to_text, to_at, "to"),
        },
        Cmd::PointerDown { t } => DevtoolsCommand::PointerDown {
            target: t.into_target(),
        },
        Cmd::PointerMove { t } => DevtoolsCommand::PointerMove {
            target: t.into_target(),
        },
        Cmd::PointerUp { t } => DevtoolsCommand::PointerUp {
            target: t.into_target(),
        },
        Cmd::WindowFocus { focused } => DevtoolsCommand::WindowFocus { focused },
        Cmd::Type { text } => DevtoolsCommand::Type { text },
        Cmd::Key { name } => DevtoolsCommand::Key { name },
        Cmd::Scroll { dx, dy, t } => DevtoolsCommand::Scroll {
            dx,
            dy,
            at: t.into_target(),
        },
        Cmd::Cursor => DevtoolsCommand::Cursor,
        Cmd::WaitIdle => DevtoolsCommand::WaitIdle,
        Cmd::Screenshot { path } => DevtoolsCommand::Screenshot { path },
    }
}

fn main() {
    let cli = Cli::parse();
    let command = build_command(cli.cmd);

    let stream = UnixStream::connect(&cli.sock).unwrap_or_else(|e| {
        eprintln!("connect {}: {e}", cli.sock);
        #[allow(clippy::exit, reason = "CLI tool — process::exit is intentional")]
        std::process::exit(2);
    });

    let mut writer = stream.try_clone().expect("clone stream");
    let mut line = serde_json::to_string(&command).expect("serialize command");
    line.push('\n');
    writer.write_all(line.as_bytes()).expect("write command");

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).expect("read response");
    print!("{resp_line}");

    let resp: DevtoolsResponse =
        serde_json::from_str(resp_line.trim()).expect("parse response JSON");
    if matches!(resp, DevtoolsResponse::Error { .. }) {
        #[allow(clippy::exit, reason = "CLI tool — process::exit is intentional")]
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_command(args: &[&str]) -> DevtoolsCommand {
        let cli = Cli::try_parse_from(args).expect("devtools CLI command must parse");
        build_command(cli.cmd)
    }

    #[test]
    fn split_pointer_and_window_focus_verbs_build_protocol_commands() {
        assert!(matches!(
            parse_command(&[
                "kui-devtools",
                "--sock",
                "/tmp/kui.sock",
                "pointer-down",
                "--label",
                "Replay scrubber",
            ]),
            DevtoolsCommand::PointerDown {
                target: Target::Label(label),
            } if label == "Replay scrubber"
        ));
        assert!(matches!(
            parse_command(&[
                "kui-devtools",
                "--sock",
                "/tmp/kui.sock",
                "pointer-move",
                "--at",
                "640",
                "720",
            ]),
            DevtoolsCommand::PointerMove {
                target: Target::Point { x: 640.0, y: 720.0 },
            }
        ));
        assert!(matches!(
            parse_command(&[
                "kui-devtools",
                "--sock",
                "/tmp/kui.sock",
                "pointer-up",
                "--at",
                "640",
                "720",
            ]),
            DevtoolsCommand::PointerUp {
                target: Target::Point { x: 640.0, y: 720.0 },
            }
        ));
        assert!(matches!(
            parse_command(&[
                "kui-devtools",
                "--sock",
                "/tmp/kui.sock",
                "window-focus",
                "false",
            ]),
            DevtoolsCommand::WindowFocus { focused: false }
        ));
    }
}
