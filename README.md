# Fract

A tiling window manager for macOS, written in Rust. Fract reads [AeroSpace](https://github.com/nikitabobko/AeroSpace)
configs, so an AeroSpace user can switch without rewriting anything.

- **Tiling with workspaces.** Windows sit side by side; workspaces 1, 2, 3… hold different sets of windows, and
  switching workspace hides the others. Everything is driven from the keyboard.
- **Your AeroSpace setup, at once.** On its first start, with no config of its own, Fract converts
  `~/.aerospace.toml`: key bindings, binding modes, Colemak, gaps and window rules.
- **Layouts that survive.** Quitting or upgrading Fract keeps every window on its workspace and in its place. After
  a restart of the Mac, windows find their workspace again by app and title. A crash, a logout or a shutdown never
  leaves a window hidden: the next start brings it back.
- **Rules that wait for the title.** Browsers name a new window "Untitled" and set the real title later; Fract waits
  up to 1.5 seconds, so a rule such as "sign-in popups float" works without a helper script.
- **Light.** A plain text menu bar item that changes only when the workspace does, and a single private macOS
  function (the one AeroSpace also uses, to name a window).
- Also: sticky windows, a scratchpad, per-app key binding exclusion, left and right modifier keys, and mouse resizing
  and swapping of tiles.

## Install

### Homebrew (from the first release)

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
| `alt-period`, `alt-shift-period` | Focus the next monitor, or send the window there |
| `alt-slash`, `alt-comma` | Tiles or accordion layout, horizontal or vertical |
| `alt-minus`, `alt-equal` | Shrink or grow the focused window |
| `alt-shift-space` | Float the window, or tile it again |
| `alt-shift-semicolon` | Service mode: reload config, reset layout, join windows |

With `key-mapping.preset = "colemak"`, the direction keys are `h n e i` instead.

## Configure

The config is `~/.config/fract/fract.toml`, in AeroSpace's syntax. Settings you leave out keep the values in
[config/default-config.toml](config/default-config.toml), and the file reloads by itself when saved.

```toml
config-version = 1
key-mapping.preset = "colemak"

[gaps]
inner.horizontal = 8
inner.vertical = 8

# Finder floats; Slack always opens on workspace 3.
[[on-window-detected]]
if.app-id = "com.apple.finder"
run = "layout floating"

[[on-window-detected]]
if.app-id = "com.tinyspeck.slackmacgap"
run = "move-node-to-workspace 3"
```

`fract list-apps` shows each app's id. To convert an AeroSpace config by hand:
`fract import-aerospace > ~/.config/fract/fract.toml`.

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
