# Moving from AeroSpace to Fract

Fract reads AeroSpace's config syntax for everything the two share. To start from an existing AeroSpace config:

```sh
fract import-aerospace > ~/.config/fract/fract.toml
```

The command prints the converted config to standard output, and each setting it left out, with the reason, to
standard error. The converted file always loads; the importer checks that before printing.

## What carries over unchanged

- `[mode.<name>.binding]` tables, including binding modes such as `service`, and lists of commands per key.
- `key-mapping.preset` (`qwerty` or `colemak`).
- `[gaps]` with `inner.horizontal`, `inner.vertical` and `outer.left`, `outer.right`, `outer.top`, `outer.bottom`
  (single numbers only; per-monitor lists are not supported).
- `accordion-padding`, `default-root-container-layout`, `default-root-container-orientation`.
- `[[on-window-detected]]` rules that run `layout floating`, `layout tiling` or `move-node-to-workspace <name>`.
- `[workspace-to-monitor-force-assignment]`.
- `on-focused-monitor-changed = ['move-mouse monitor-lazy-center']`.
- Commands: `focus`, `move`, `swap`, `join-with`, `resize`, `layout`, `fullscreen`, `close`,
  `close-all-windows-but-current`, `balance-sizes`, `flatten-workspace-tree`, `workspace`,
  `workspace-back-and-forth`, `move-node-to-workspace`, `focus-monitor`, `move-node-to-monitor`,
  `move-workspace-to-monitor`, `mode`, `reload-config`, `enable`, `volume`, `exec-and-forget`, `move-mouse`.

## What is different

| AeroSpace | Fract |
|---|---|
| `config-version = 2` | `config-version = 1` (Fract's own numbering; the importer sets it) |
| `start-at-login = true` | `fract service install`: a launchd agent that also restarts Fract after a crash |
| `after-startup-command`, `exec-on-workspace-change`, `on-focus-changed` | Not supported yet |
| `automatically-unhide-macos-hidden-apps` | Not supported; hidden apps stay hidden |
| Rules that run `exec-and-forget` scripts | Not allowed in rules. Fract's rules can do what those scripts usually work around, see below |
| `move-workspace-to-monitor` | The two monitors swap workspaces |
| `enable-normalization-*` | Always on; `false` is refused |

Fract additions: `lalt`, `ralt` and the other left or right modifiers in binding names; `sticky` and `scratchpad`
commands; `exclude-bindings-for-apps = ['bundle.id']` (every key reaches those apps while they are in front);
`if.app-has-other-windows` in rules; `fract doctor`, `fract recover`, `fract list-workspaces`, `fract list-monitors`.

## Rules that waited for a window title

AeroSpace runs `on-window-detected` the moment a window appears. Browsers name a new window "Untitled" at that moment
and set the real title a few hundred milliseconds later, so a title rule never matches, and AeroSpace users float every
browser window and tile it back from a script once the title arrives.

Fract waits instead. When an app has a rule with both `if.app-id` and `if.window-title-regex-substring`, a new window of
that app whose title is empty or starts with "Untitled" waits up to 1.5 seconds for its title before the rules run. It
joins no layout while it waits, so the workspace never splits and closes up again.

Replacements for the four script rules in the owner's AeroSpace config:

```toml
# Browser sign-in popups float; every other browser window tiles.
[[on-window-detected]]
if.app-id = 'com.microsoft.edgemac'
if.window-title-regex-substring = '(?i)sign ?in|sign ?up|log ?in|authori[sz]|authenticat|oauth|consent'
run = 'layout floating'

[[on-window-detected]]
if.app-id = 'com.google.Chrome'
if.window-title-regex-substring = '(?i)sign ?in|sign ?up|log ?in|authori[sz]|authenticat|oauth|consent'
run = 'layout floating'

# Thunderbird: the first window (mail) tiles; event, reminder, compose and
# settings windows, which open while it is there, float.
[[on-window-detected]]
if.app-id = 'org.mozilla.thunderbirdbeta'
if.app-has-other-windows = true
run = 'layout floating'

# Zoom: the main window and the meeting tile; toolbars, chat, settings float.
# Rules are checked in order and the first match wins.
[[on-window-detected]]
if.app-id = 'us.zoom.xos'
if.window-title-regex-substring = '^(Zoom Workplace|Zoom Meeting|Zoom Webinar)$'
run = 'layout tiling'

[[on-window-detected]]
if.app-id = 'us.zoom.xos'
run = 'layout floating'
```
