# Fract

A tiling window manager for macOS, written in Rust. Fract understands the config syntax of
[AeroSpace](https://github.com/nikitabobko/AeroSpace), and on its first start it converts your AeroSpace config into
its own, so most AeroSpace setups work at once. What it cannot convert is listed in
[Moving from AeroSpace](docs/aerospace-migration.md).

- **Tiling with workspaces.** Windows sit side by side; workspaces 1, 2, 3… hold different sets of windows, and
  switching workspace hides the others. Everything is driven from the keyboard.
- **Your AeroSpace setup, at once.** On its first start, with no config of its own, Fract converts
  `~/.aerospace.toml` (or `~/.config/aerospace/aerospace.toml`) once: key bindings, binding modes, Colemak, gaps and
  window rules. Later changes to the AeroSpace file are not read.
- **A short config.** Only what differs from the built-in settings: a workspace per key is one line, and a window
  rule is one line per app. `fract tidy-config --write` shortens a long config and checks it still binds the same keys.
- **Layouts that survive.** An app you launch opens on the workspace where you last used it, with no config.
  Quitting or upgrading Fract keeps every window on its workspace and in its place. After
  a restart of the Mac, windows find their workspace again by app and title. A crash, a logout or a shutdown never
  leaves a window hidden: the next start brings it back.
- **Rules that wait for the title.** Browsers name a new window "Untitled" and set the real title later; Fract waits
  up to 1.5 seconds, so a rule such as "sign-in popups float" works without a helper script.
- **Light.** A plain text menu bar item that changes only when the workspace or the focused window's placement does
  (`⊞` tiled, `❐` floating), and a single private macOS
  function (the one AeroSpace also uses, to name a window).
- Also: sticky windows, a scratchpad, per-app key binding exclusion, left and right modifier keys, and mouse resizing
  and swapping of tiles.

## Install

### Homebrew (not released yet)

There is no release yet, so for now build from source (below). From the first release:

```sh
brew install --cask hong4rc/tap/fract
xattr -dr com.apple.quarantine /Applications/Fract.app
```

Fract is signed with its own certificate, not notarized by Apple, so the second line is needed once. Apple Silicon and
macOS 14 or later.

### From source

```sh
git clone https://github.com/hong4rc/fract && cd fract
scripts/make-signing-identity.sh       # once: a local code-signing certificate
cargo build --release
scripts/bundle.sh target/release/fract # writes dist/Fract.app
```

A stable signature keeps the Accessibility permission across rebuilds.

## Start

1. Quit AeroSpace: two window managers would fight over the windows. If AeroSpace starts while Fract runs, Fract
   stops tiling by itself and says so in the menu bar.
2. Open Fract.app. The first time, allow it in **System Settings → Privacy & Security → Accessibility**.
3. Turn tiling on: pick **Manage windows** in the menu bar, or run `fract enable on`. To tile from every start, put
   `start-enabled = true` in the config and run `fract service install`, which also starts Fract at login.

`fract doctor` checks the macOS settings that matter to Fract. `fract enable off` or **Quit Fract** brings every
hidden window back on screen.

## Default keys

`alt` is the Option key.

| Keys | Action |
|---|---|
| `alt-h` `alt-j` `alt-k` `alt-l` | Focus the window to the left, below, above or to the right |
| `alt-shift-h` … `alt-shift-l` | Move the focused window that way |
| `alt-1` … `alt-9` | Go to workspace 1 … 9 |
| `alt-shift-1` … `alt-shift-9` | Send the focused window to that workspace |
| `alt-tab` | Back to the previous workspace |
| `alt-shift-tab` | Move the whole workspace to the next monitor |
| `alt-period`, `alt-shift-period` | Focus the next monitor, or send the window there |
| `alt-slash`, `alt-comma` | Tiles or accordion layout, horizontal or vertical |
| `alt-minus`, `alt-equal` | Shrink or grow the focused window |
| `alt-shift-space` | Float the window, or tile it again |
| `alt-shift-semicolon` | Service mode: reload config, reset layout, join windows |

On a Mac set to the Colemak layout, the direction keys are `h n e i` instead: Fract reads the keyboard layout macOS
uses (`keyboard = "auto"`, the default), and `keyboard = "colemak"` or `"qwerty"` fixes it.

## Configure

The config is `~/.config/fract/fract.toml`. It holds only what you change: settings you leave out keep the values in
[config/default-config.toml](config/default-config.toml), and the file reloads by itself when saved.

```toml
gaps = 8

[workspaces]
keys = "1-9 a-z"            # alt-<key> goes to the workspace, alt-shift-<key> sends the window there

[apps]                      # bundle id or app name = workspace, "float", "tile", or a table
Ghostty = 1
"com.tinyspeck.slackmacgap" = 3
"com.apple.finder" = "float"
"us.zoom.xos" = { float = true, tile-title = "^Zoom Meeting$" }   # Zoom: the meeting tiles, the rest floats

[keys]                      # added to the built-in bindings; [] removes one
alt-enter = "exec-and-forget open -na Ghostty"
alt-comma = []
```

- `[workspaces]` skips keys bound to something else already, so `a-z` leaves the direction keys alone. Letters name
  workspaces in capitals (`alt-a` goes to `A`).
- An `[apps]` table takes `workspace`, `float` (true or false), `float-title` and `tile-title` (a regular expression
  matched against the window title), and `float-extra-windows` (windows that open while the app has another one).
  The title parts win over `float`.
- New windows open on the workspace you are on (Cmd-N in a terminal opens beside it). An app you launch goes back to
  the workspace where you last used it, which Fract remembers by itself, so most setups need no `workspace` at all: an
  `[apps]` workspace only counts the first time Fract sees the app. A rule that picks windows by title still places
  them. Floating apps (Finder, System Settings) open where you are, unless their `[apps]` entry names a workspace.
- Built in: small Apple utilities (Calculator, System Settings, FaceTime and a few more) float, and browsers' sign-in,
  sign-up and consent windows float. An entry of your own for the same app overrides it.
- `[keys.service]` adds to the service mode the same way.
- AeroSpace's syntax (`[mode.main.binding]`, `[[on-window-detected]]`, `key-mapping.preset`) works too, and both can
  be mixed. A `[mode]` table replaces all the built-in bindings of that mode; `[[on-window-detected]]` rules apply
  after the `[apps]` entries.

`fract list-apps` shows each app's bundle id. To convert an AeroSpace config by hand:
`fract import-aerospace > ~/.config/fract/fract.toml`; the result is in the short form. To shorten a config in
AeroSpace's syntax, run `fract tidy-config` to see the result, then `fract tidy-config --write` to replace the file
(the old one stays as `fract.toml.bak`). It checks that the new file binds the same keys and has the same settings,
and lists any window the new rules would place differently.

## Command line

Every command a key can run also works from a terminal, for example `fract workspace 2` or `fract layout floating`.
Other useful commands:

| Command | What it does |
|---|---|
| `fract ping` | Is Fract running, and is anything wrong |
| `fract list-windows`, `fract list-workspaces`, `fract list-monitors` | What Fract manages and where |
| `fract recover` | Bring back every window left off screen |
| `fract help` | Every command |

The command line accepts AeroSpace's `--format` placeholders and sets AeroSpace's environment variables for
`exec-on-workspace-change`, so sketchybar scripts keep working.

## Documentation

- [Moving from AeroSpace](docs/aerospace-migration.md): what carries over, what differs, and what Fract adds.
- [Hướng dẫn sử dụng](docs/huong-dan-su-dung.md): a step-by-step guide in Vietnamese.

## License

MIT or Apache 2.0, at your choice: [LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE).
