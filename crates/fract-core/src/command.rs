//! The command language. The command-line tool (`fract focus left`), key
//! bindings (`alt-h = "focus left"`) and window rules use the same parser, so a
//! command means the same thing everywhere. Names and arguments follow
//! AeroSpace, so its config converts with few changes.

use crate::layout::{Amount, Dimension, Direction};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    On,
    Off,
    Toggle,
}

impl Toggle {
    fn parse(arg: Option<&str>) -> Result<Toggle, String> {
        match arg {
            None | Some("toggle") => Ok(Toggle::Toggle),
            Some("on") => Ok(Toggle::On),
            Some("off") => Ok(Toggle::Off),
            Some(other) => Err(format!("expected on, off or toggle, not {other:?}")),
        }
    }

    pub fn apply(self, current: bool) -> bool {
        match self {
            Toggle::On => true,
            Toggle::Off => false,
            Toggle::Toggle => !current,
        }
    }
}

/// One argument of `layout`. With several, the first one that does not
/// already hold is applied, so `layout tiles horizontal vertical` flips
/// between horizontal and vertical.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutArg {
    Tiles,
    Accordion,
    Horizontal,
    Vertical,
    HorizontalTiles,
    VerticalTiles,
    HorizontalAccordion,
    VerticalAccordion,
    Floating,
    Tiling,
}

/// Which workspace: by name, or the next or previous one in name order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceTarget {
    Name(String),
    Next { wrap: bool },
    Prev { wrap: bool },
}

/// Which monitor: a direction, the next or previous in left-to-right order,
/// or an index from 1 in that order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorTarget {
    Direction(Direction),
    Next { wrap: bool },
    Prev { wrap: bool },
    Index(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Volume {
    Up,
    Down,
    MuteToggle,
    Set(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseTarget {
    /// The middle of the focused monitor, unless the mouse is already on it.
    MonitorLazyCenter,
    /// The middle of the focused window, unless the mouse is already in it.
    WindowLazyCenter,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Focus(Direction),
    Move(Direction),
    Swap(Direction),
    JoinWith(Direction),
    Resize(Dimension, Amount),
    Layout(Vec<LayoutArg>),
    Fullscreen(Toggle),
    Close,
    CloseAllWindowsButCurrent,
    BalanceSizes,
    FlattenWorkspaceTree,
    Workspace(WorkspaceTarget),
    WorkspaceBackAndForth,
    MoveNodeToWorkspace {
        target: WorkspaceTarget,
        focus_follows_window: bool,
    },
    FocusMonitor(MonitorTarget),
    MoveNodeToMonitor(MonitorTarget),
    MoveWorkspaceToMonitor(MonitorTarget),
    /// Switch the key bindings to another binding mode.
    Mode(String),
    /// Show the window on every workspace (Fract only).
    Sticky(Toggle),
    /// Send the focused window to the scratchpad, or bring the scratchpad
    /// window back and forth (Fract only).
    Scratchpad,
    MoveMouse(MouseTarget),
    Volume(Volume),
    /// Run a shell command and do not wait for it.
    ExecAndForget(String),
    /// Start or stop managing windows.
    Enable(Toggle),
    ReloadConfig,
}

pub const HELP: &str = "\
window commands (also usable in key bindings and window rules):
  focus left|down|up|right       focus the window in that direction
  move left|down|up|right        move the focused window in the tree
  swap left|down|up|right        swap places with the window in that direction
  join-with left|down|up|right   put the window and its neighbour in a new container
  resize width|height|smart [+|-]<points>
                                 grow, shrink or set the window's size
  layout <tiles|accordion|horizontal|vertical|h_tiles|v_tiles|h_accordion|v_accordion|floating|tiling>...
                                 change the container layout or float the window;
                                 with several arguments, the first that does not hold yet
  fullscreen [on|off|toggle]     fill the screen without leaving the layout
  close                          close the focused window
  close-all-windows-but-current  close the other windows of the workspace
  balance-sizes                  give every window the same share
  flatten-workspace-tree         put every window back in one row
workspaces and monitors:
  workspace <name>|next|prev [--wrap-around]
  workspace-back-and-forth
  move-node-to-workspace <name>|next|prev [--focus-follows-window] [--wrap-around]
  focus-monitor left|down|up|right|next|prev|<number> [--wrap-around]
  move-node-to-monitor left|down|up|right|next|prev|<number> [--wrap-around]
  move-workspace-to-monitor next|prev|<number> [--wrap-around]
other:
  mode <name>                    switch to another set of key bindings
  sticky [on|off|toggle]         show the window on every workspace
  scratchpad                     send the window to the scratchpad, or bring it back
  move-mouse monitor-lazy-center|window-lazy-center
  volume up|down|mute-toggle|set <0-100>
  exec-and-forget <shell command>
  enable [on|off|toggle]         start or stop managing windows
  reload-config                  read the config file again";

fn direction(args: &[&str], name: &str) -> Result<Direction, String> {
    match args {
        [d] => Direction::parse(d).ok_or_else(|| format!("{name}: expected left, down, up or right, not {d:?}")),
        _ => Err(format!("usage: {name} left|down|up|right")),
    }
}

fn no_args(args: &[&str], name: &str) -> Result<(), String> {
    if args.is_empty() { Ok(()) } else { Err(format!("{name} takes no arguments")) }
}

fn toggle(args: &[&str], name: &str) -> Result<Toggle, String> {
    match args {
        [] => Ok(Toggle::Toggle),
        [arg] => Toggle::parse(Some(arg)),
        _ => Err(format!("usage: {name} [on|off|toggle]")),
    }
}

/// Removes `flag` from `args`, saying whether it was there.
fn take_flag(args: &mut Vec<&str>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| *a != flag);
    args.len() != before
}

fn workspace_target(args: &[&str], name: &str, wrap: bool) -> Result<WorkspaceTarget, String> {
    match args {
        ["next"] => Ok(WorkspaceTarget::Next { wrap }),
        ["prev"] => Ok(WorkspaceTarget::Prev { wrap }),
        [ws] if ws.starts_with('-') => Err(format!("{name}: unknown option {ws:?}")),
        [ws] => Ok(WorkspaceTarget::Name(ws.to_string())),
        _ => Err(format!("usage: {name} <name>|next|prev")),
    }
}

fn monitor_target(args: &[&str], name: &str, wrap: bool) -> Result<MonitorTarget, String> {
    match args {
        ["next"] => Ok(MonitorTarget::Next { wrap }),
        ["prev"] => Ok(MonitorTarget::Prev { wrap }),
        [n] if n.parse::<usize>().is_ok_and(|n| n > 0) => Ok(MonitorTarget::Index(n.parse().expect("checked"))),
        [d] => Direction::parse(d)
            .map(MonitorTarget::Direction)
            .ok_or_else(|| format!("{name}: expected a direction, next, prev or a number, not {d:?}")),
        _ => Err(format!("usage: {name} left|down|up|right|next|prev|<number>")),
    }
}

/// Parses `focus left`, `resize smart -50` and so on.
pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    // exec-and-forget keeps the rest of the line as written.
    if let Some(rest) = line.strip_prefix("exec-and-forget") {
        if rest.starts_with(char::is_whitespace) && !rest.trim().is_empty() {
            return Ok(Command::ExecAndForget(rest.trim().to_string()));
        }
        return Err("usage: exec-and-forget <shell command>".into());
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    parse_words(&words)
}

pub fn parse_words(words: &[&str]) -> Result<Command, String> {
    let Some((&name, args)) = words.split_first() else { return Err("empty command".into()) };
    let mut args: Vec<&str> = args.to_vec();
    Ok(match name {
        "focus" => Command::Focus(direction(&args, name)?),
        "move" => Command::Move(direction(&args, name)?),
        "swap" => Command::Swap(direction(&args, name)?),
        "join-with" => Command::JoinWith(direction(&args, name)?),
        "resize" => {
            let [dimension, amount] = args[..] else {
                return Err("usage: resize width|height|smart [+|-]<points>".into());
            };
            let dimension = match dimension {
                "width" => Dimension::Width,
                "height" => Dimension::Height,
                "smart" => Dimension::Smart,
                other => return Err(format!("resize: expected width, height or smart, not {other:?}")),
            };
            let number = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite());
            let amount = if let Some(n) = amount.strip_prefix('+').and_then(number) {
                Amount::By(n)
            } else if amount.starts_with('-') {
                Amount::By(number(amount).ok_or_else(|| format!("resize: {amount:?} is not a number"))?)
            } else {
                Amount::To(number(amount).ok_or_else(|| format!("resize: {amount:?} is not a number"))?)
            };
            Command::Resize(dimension, amount)
        }
        "layout" => {
            if args.is_empty() {
                return Err("usage: layout <tiles|accordion|horizontal|vertical|floating|tiling>...".into());
            }
            let parsed = args
                .iter()
                .map(|a| match *a {
                    "tiles" => Ok(LayoutArg::Tiles),
                    "accordion" => Ok(LayoutArg::Accordion),
                    "horizontal" => Ok(LayoutArg::Horizontal),
                    "vertical" => Ok(LayoutArg::Vertical),
                    "h_tiles" => Ok(LayoutArg::HorizontalTiles),
                    "v_tiles" => Ok(LayoutArg::VerticalTiles),
                    "h_accordion" => Ok(LayoutArg::HorizontalAccordion),
                    "v_accordion" => Ok(LayoutArg::VerticalAccordion),
                    "floating" => Ok(LayoutArg::Floating),
                    "tiling" => Ok(LayoutArg::Tiling),
                    other => Err(format!("layout: unknown layout {other:?}")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Command::Layout(parsed)
        }
        "fullscreen" => Command::Fullscreen(toggle(&args, name)?),
        "enable" => Command::Enable(toggle(&args, name)?),
        "sticky" => Command::Sticky(toggle(&args, name)?),
        "close" => no_args(&args, name).map(|_| Command::Close)?,
        "close-all-windows-but-current" => no_args(&args, name).map(|_| Command::CloseAllWindowsButCurrent)?,
        "balance-sizes" => no_args(&args, name).map(|_| Command::BalanceSizes)?,
        "flatten-workspace-tree" => no_args(&args, name).map(|_| Command::FlattenWorkspaceTree)?,
        "reload-config" => no_args(&args, name).map(|_| Command::ReloadConfig)?,
        "workspace-back-and-forth" => no_args(&args, name).map(|_| Command::WorkspaceBackAndForth)?,
        "scratchpad" => no_args(&args, name).map(|_| Command::Scratchpad)?,
        "workspace" => {
            let wrap = take_flag(&mut args, "--wrap-around");
            Command::Workspace(workspace_target(&args, name, wrap)?)
        }
        "move-node-to-workspace" => {
            let wrap = take_flag(&mut args, "--wrap-around");
            let focus_follows_window = take_flag(&mut args, "--focus-follows-window");
            Command::MoveNodeToWorkspace { target: workspace_target(&args, name, wrap)?, focus_follows_window }
        }
        "focus-monitor" | "move-node-to-monitor" | "move-workspace-to-monitor" => {
            let wrap = take_flag(&mut args, "--wrap-around");
            let target = monitor_target(&args, name, wrap)?;
            match name {
                "focus-monitor" => Command::FocusMonitor(target),
                "move-node-to-monitor" => Command::MoveNodeToMonitor(target),
                _ => Command::MoveWorkspaceToMonitor(target),
            }
        }
        "mode" => match args[..] {
            [mode] => Command::Mode(mode.to_string()),
            _ => return Err("usage: mode <name>".into()),
        },
        "move-mouse" => match args[..] {
            ["monitor-lazy-center"] => Command::MoveMouse(MouseTarget::MonitorLazyCenter),
            ["window-lazy-center"] => Command::MoveMouse(MouseTarget::WindowLazyCenter),
            _ => return Err("usage: move-mouse monitor-lazy-center|window-lazy-center".into()),
        },
        "volume" => match args[..] {
            ["up"] => Command::Volume(Volume::Up),
            ["down"] => Command::Volume(Volume::Down),
            ["mute-toggle"] => Command::Volume(Volume::MuteToggle),
            ["set", n] => match n.parse::<u8>() {
                Ok(v) if v <= 100 => Command::Volume(Volume::Set(v)),
                _ => return Err(format!("volume set: expected 0 to 100, not {n:?}")),
            },
            _ => return Err("usage: volume up|down|mute-toggle|set <0-100>".into()),
        },
        "exec-and-forget" => return parse(&words.join(" ")),
        other => return Err(format!("unknown command {other:?}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_aerospace_style_commands() {
        assert_eq!(parse("focus left").unwrap(), Command::Focus(Direction::Left));
        assert_eq!(parse("  move   down ").unwrap(), Command::Move(Direction::Down));
        assert_eq!(parse("resize smart -50").unwrap(), Command::Resize(Dimension::Smart, Amount::By(-50.0)));
        assert_eq!(parse("resize width +50").unwrap(), Command::Resize(Dimension::Width, Amount::By(50.0)));
        assert_eq!(parse("resize height 300").unwrap(), Command::Resize(Dimension::Height, Amount::To(300.0)));
        assert_eq!(
            parse("layout accordion horizontal vertical").unwrap(),
            Command::Layout(vec![LayoutArg::Accordion, LayoutArg::Horizontal, LayoutArg::Vertical])
        );
        assert_eq!(parse("fullscreen").unwrap(), Command::Fullscreen(Toggle::Toggle));
        assert_eq!(parse("enable off").unwrap(), Command::Enable(Toggle::Off));
        assert_eq!(parse("workspace A").unwrap(), Command::Workspace(WorkspaceTarget::Name("A".into())));
        assert_eq!(
            parse("workspace next --wrap-around").unwrap(),
            Command::Workspace(WorkspaceTarget::Next { wrap: true })
        );
        assert_eq!(
            parse("move-node-to-workspace 3 --focus-follows-window").unwrap(),
            Command::MoveNodeToWorkspace { target: WorkspaceTarget::Name("3".into()), focus_follows_window: true }
        );
        assert_eq!(
            parse("move-workspace-to-monitor --wrap-around next").unwrap(),
            Command::MoveWorkspaceToMonitor(MonitorTarget::Next { wrap: true })
        );
        assert_eq!(parse("focus-monitor 2").unwrap(), Command::FocusMonitor(MonitorTarget::Index(2)));
        assert_eq!(parse("mode service").unwrap(), Command::Mode("service".into()));
        assert_eq!(parse("volume set 0").unwrap(), Command::Volume(Volume::Set(0)));
        assert_eq!(
            parse("exec-and-forget open -a 'Google Chrome'").unwrap(),
            Command::ExecAndForget("open -a 'Google Chrome'".into())
        );
        assert_eq!(
            parse("move-mouse monitor-lazy-center").unwrap(),
            Command::MoveMouse(MouseTarget::MonitorLazyCenter)
        );
    }

    #[test]
    fn errors_say_what_was_expected() {
        assert!(parse("focus sideways").unwrap_err().contains("left, down, up or right"));
        assert!(parse("resize smart lots").unwrap_err().contains("not a number"));
        assert!(parse("resize smart -inf").unwrap_err().contains("not a number"));
        assert!(parse("close now").unwrap_err().contains("no arguments"));
        assert!(parse("workspace").unwrap_err().contains("usage"));
        assert!(parse("workspace --bogus 1").unwrap_err().contains("usage"));
        assert!(parse("volume set 120").unwrap_err().contains("0 to 100"));
        assert!(parse("exec-and-forget").unwrap_err().contains("usage"));
        assert!(parse("teleport").unwrap_err().contains("unknown command"));
        assert!(parse("").is_err());
    }
}
