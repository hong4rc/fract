# Moving from AeroSpace to Fract

Fract reads AeroSpace's config syntax for everything the two share. To start from an existing AeroSpace config:

```sh
fract import-aerospace > ~/.config/fract/fract.toml
```

The command prints the converted config to standard output, and each setting it left out, with the reason, to
standard error. The converted file always loads; the importer checks that before printing.

The result is in Fract's short form: only what differs from the built-in config, `alt-<key>` and `alt-shift-<key>`
workspace bindings as one `[workspaces] keys = "1-9 a-z"` line, and one `[apps]` line per app instead of a rule block
(see the [README](../README.md#configure)). An AeroSpace config of about 340 lines becomes about 35. The importer
loads the short form and compares it with the long one: the settings and key bindings must come out the same. Where
the window rules differ, a note says which window goes elsewhere. The usual case is an app with a title rule and a
workspace rule: AeroSpace stops at the first rule that matches, so a sign-in popup that floats stays on the current
workspace. The parts of an `[apps]` entry add up, so the popup floats on the app's workspace. When rules cannot be
written as `[apps]` lines (a rule that matches no app, or matches apps by a pattern), they stay as
`[[on-window-detected]]` blocks.

A config already in AeroSpace's syntax shortens the same way: `fract tidy-config` prints the short form, and
`fract tidy-config --write` replaces the file, keeping the old one as `fract.toml.bak`. Comments are not carried
over.

You rarely need to run it: when Fract starts with no config file of its own and finds `~/.aerospace.toml` (or
`~/.config/aerospace/aerospace.toml`), it writes the converted config to `~/.config/fract/fract.toml` itself, with
the left-out settings as comments at the top. A changed config reaches open windows too: when a reload changes
whether a rule floats or tiles a window, that window follows, without changing workspace.

The importer drops what Fract cannot read one piece at a time, never the whole file, and writes a note for each piece:

- Top-level settings Fract does not have, for example `[exec]` and its `env-vars`, or `on-mode-changed`.
- Bindings whose key name Fract does not know (for example `pageUp`, `home`, `keypad1` or `f13`), bindings whose
  command Fract does not know, bindings that would clash with another one on the same keys, main-mode bindings with no
  `alt`, `ctrl`, `cmd` or function key, and bindings that switch to a mode that does not exist.
- Gap values that are a list per monitor, such as `outer.top = [{ monitor.main = 16 }, 24]`. Fract has one value for
  all monitors, so the importer keeps the last entry (24, the value AeroSpace uses for monitors not listed). A list
  with no plain number at the end is dropped.
- Whole rules that use a condition Fract does not have, such as `if.workspace`, rules that run anything other than
  `layout floating`, `layout tiling` or `move-node-to-workspace <name>`, and rules with an invalid regular expression.
- Commands in `on-focused-monitor-changed` (only `move-mouse` can run there), `on-focus-changed` and
  `after-startup-command` that cannot run in those places.
- `enable-normalization-*` set to `false`, which Fract does not allow.

When `start-at-login = true`, the note suggests `start-enabled = true` in the new file together with
`fract service install`; the importer does not set it for you.

## What carries over unchanged

- `[mode.<name>.binding]` tables, including binding modes such as `service`, and lists of commands per key.
- `key-mapping.preset` (`qwerty` or `colemak`), also written `keyboard = "colemak"`. With neither, Fract follows the
  keyboard layout macOS uses; the importer writes `keyboard = "qwerty"` when the AeroSpace config has no preset, as
  AeroSpace reads binding names as US key positions.
- `[gaps]` with `inner.horizontal`, `inner.vertical` and `outer.left`, `outer.right`, `outer.top`, `outer.bottom`
  (single numbers only; for a per-monitor list the importer keeps the last entry).
- `accordion-padding`, `default-root-container-layout`, `default-root-container-orientation`.
- `[[on-window-detected]]` rules that run `layout floating`, `layout tiling` or `move-node-to-workspace <name>`.
- `[workspace-to-monitor-force-assignment]`.
- `on-focused-monitor-changed = ['move-mouse monitor-lazy-center']`, `on-focus-changed` (move-mouse and
  exec-and-forget), `after-startup-command` (run each time tiling starts), and `exec-on-workspace-change`, which gets
  `AEROSPACE_FOCUSED_WORKSPACE` and `AEROSPACE_PREV_WORKSPACE` as AeroSpace sets them (plus `FRACT_*` copies), so
  sketchybar scripts keep working.
- `persistent-workspaces`.
- Commands: `focus`, `move`, `swap`, `join-with`, `resize`, `layout`, `fullscreen`, `close`,
  `close-all-windows-but-current`, `balance-sizes`, `flatten-workspace-tree`, `workspace`,
  `workspace-back-and-forth`, `move-node-to-workspace`, `focus-monitor`, `move-node-to-monitor`,
  `move-workspace-to-monitor`, `summon-workspace`, `focus-back-and-forth`, `macos-native-fullscreen`,
  `macos-native-minimize`, `mode`, `reload-config`, `enable`, `volume`, `exec-and-forget`, `move-mouse`, with
  `--window-id <id>` from the command line, and `workspace --auto-back-and-forth`.
- `list-windows --workspace <name>|focused --format '%{window-id}%{tab}%{app-name}'` and
  `list-workspaces --focused|--visible|--empty yes|no --format '%{workspace}'`, with the placeholders AeroSpace uses.

## What is different

| AeroSpace | Fract |
|---|---|
| `config-version = 2` | `config-version = 1` (Fract's own numbering; the importer sets it) |
| `start-at-login = true` | `fract service install`: a launchd agent that also restarts Fract after a crash. Add `start-enabled = true` to tile from the start |
| `automatically-unhide-macos-hidden-apps` | Not supported; hidden apps stay hidden |
| Rules that run `exec-and-forget` scripts | Not allowed in rules. Fract's rules can do what those scripts usually work around, see below |
| `move-workspace-to-monitor`, `summon-workspace` from another monitor | The two monitors swap workspaces |
| `after-login-command` | Use `after-startup-command` |
| The menu bar shows the workspace | The same, as plain text that updates only on a change, followed by `⊞` when the focused window is tiled or `❐` when it floats; `menu-bar = false` hides it. A `!` after the name means a problem the menu lists (a config that did not load, key bindings macOS refused, tiling stopped because AeroSpace started or the Accessibility permission was switched off, windows an app has not moved back yet) |
| `exec-and-forget` from the command line | Off unless `exec-from-command-line = true`: any program that can reach Fract's socket could otherwise start programs as a child of Fract. Key bindings and callbacks can always use it |
| `enable-normalization-*` | Always on; `false` is refused |

Fract additions:

- `lalt`, `ralt` and the other left or right modifiers in binding names.
- The short form: `keyboard`, `gaps = <n>`, `[workspaces]`, `[apps]` and `[keys]` (see the
  [README](../README.md#configure)), and `fract tidy-config`.
- Built-in window rules: small Apple utilities float, and browsers' sign-in, sign-up and consent windows float.
- New windows open on the focused workspace, and an app you launch opens on the workspace where you last used it,
  with every window it reopens in its first 20 seconds, even if you are on another workspace by then (Fract remembers
  each app's workspace in its hints file; floating apps such as Finder open where you are). A rule that sends an app to
  a workspace counts only the first time Fract sees the app; a rule that picks windows by title still places them. AeroSpace moves every new
  window by its rules, so Cmd-N in a terminal you moved elsewhere opened the new window on the rule's workspace.
- A Colemak keyboard (set in macOS, or `keyboard = "colemak"`) also moves the built-in direction keys to `h n e i`,
  as long as the config has no `[mode]` tables of its own.
- Built-in `alt-period` and `alt-shift-period` focus the next monitor and send the window there.
- Opening Fract.app from the Finder or Launchpad starts the daemon; `fract` typed in a terminal prints its help.
- `sticky` and `scratchpad` commands; `resize width 50%` and `resize smart +10%`.
- `exclude-bindings-for-apps = ['bundle.id']`: every key reaches those apps while they are in front.
- `if.app-has-other-windows` in rules, and rules that wait for late window titles (below).
- Closing the focused window or quitting its app keeps you on the workspace (the next window there gets focus), or,
  if the workspace is now empty, returns you to the workspace you came from; the app macOS brings forward on its own is
  ignored. AeroSpace follows macOS and can land on any workspace.
- Dragging a tiled window's edge resizes it in the layout; dropping a tiled window onto another swaps them. This works
  only for the window that has focus when the mouse button goes down; dragging any other tiled window snaps it back
  to its place when you let go, with no message. Click the window first, then drag it.
- After a restart of the Mac, windows go back to their workspaces by app and title when tiling starts.
- Locking the screen or watching a video in macOS fullscreen keeps every window on its workspace. macOS lists only
  the windows of the Space on screen, so the other windows seem to close; Fract keeps them, and a window that comes
  back as a new one afterwards returns to the workspace it was on. For 2 seconds after you unlock or leave fullscreen,
  while macOS still changes Space, a window you close leaves its place empty until those 2 seconds are over.
- `command-line-titles = false` keeps window titles out of `list-windows`, `tree`, `subscribe` and `debug-window`
  (macOS shows titles only to apps it trusts; by default Fract passes them on to any program of yours that asks).
- Logging out, restarting or shutting down brings parked windows back first, and at the next start Fract brings back
  any window left exactly where it parks windows, even with tiling off.
- `fract doctor`, `fract recover`, `fract list-monitors`, `fract service install`.

## Rules that waited for a window title

AeroSpace runs `on-window-detected` the moment a window appears. Browsers name a new window "Untitled" at that moment
and set the real title a few hundred milliseconds later, so a title rule never matches, and AeroSpace users float every
browser window and tile it back from a script once the title arrives.

Fract waits instead. When an app has a title rule (an `[apps]` entry with `float-title` or `tile-title`, or a
`[[on-window-detected]]` rule with both `if.app-id` and `if.window-title-regex-substring`), a new window of that app
whose title is empty or starts with "Untitled" waits up to 1.5 seconds for its title before the rules run. It joins no
layout while it waits, so the workspace never splits and closes up again.

Browsers' sign-in popups float without any rule: the built-in config has one for Safari, Chrome, Edge, Firefox,
Brave, Arc and Vivaldi. Replacements for the other script rules in the owner's AeroSpace config:

```toml
[apps]
# Thunderbird: the first window (mail) tiles; event, reminder, compose and
# settings windows, which open while it is there, float.
"org.mozilla.thunderbirdbeta" = { float-extra-windows = true }
# Zoom: the main window and the meeting tile; toolbars, chat, settings float.
"us.zoom.xos" = { float = true, tile-title = "^(Zoom Workplace|Zoom Meeting|Zoom Webinar)$" }
```

The same in AeroSpace's syntax, where rules are checked in order and the first match wins:

```toml
[[on-window-detected]]
if.app-id = 'org.mozilla.thunderbirdbeta'
if.app-has-other-windows = true
run = 'layout floating'

[[on-window-detected]]
if.app-id = 'us.zoom.xos'
if.window-title-regex-substring = '^(Zoom Workplace|Zoom Meeting|Zoom Webinar)$'
run = 'layout tiling'

[[on-window-detected]]
if.app-id = 'us.zoom.xos'
run = 'layout floating'
```
