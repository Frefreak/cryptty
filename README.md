A vibe-coded personal terminal that suits my needs.

Build and run a normal release from the repository root:

```fish
cargo build --release --locked
./target/release/cryptty
```

The installers bundle the SSH helper for Linux x86-64 and ARM64. Prepare
the stable Rust targets once before using the install or app bundle targets.

```fish
rustup target add --toolchain stable aarch64-unknown-linux-musl x86_64-unknown-linux-musl
```

On macOS, build or install an application searchable as **Cryptty**:

```fish
make macos-app       # Build target/macos/Cryptty.app
make install-macos   # Install ~/Applications/Cryptty.app
```

These commands require Rust, uv, and the Xcode Command Line Tools.
The app contains a native launcher and the Cryptty coffin icon, with
an ad-hoc signature for local use. It opens the inherited `$SHELL` as a
login shell in your home directory. Repeat the install command to update.
When `LC_ALL`, `LC_CTYPE`, and `LANG` are empty or unset, the launcher sets
`LANG=en_US.UTF-8` so programs such as tmux recognize Unicode support.
For a custom destination, use `./scripts/build-macos-app --destination PATH`;
add `--install` to register that location with macOS.
The app runs independently of this checkout and of uv.
Installation also creates `~/.local/bin/cimg`, a POSIX shell shortcut to
`cryptty image` in the installed app. Add `~/.local/bin` to `PATH` if needed.

On Linux, install the binary, desktop entry, and Cryptty coffin icon:

```fish
make install-linux
```

This command requires Rust and `desktop-file-utils`.
The default prefix is `~/.local`. The installed launcher records absolute
executable and icon paths. Override with
`make install-linux PREFIX=/your/prefix`.
The installer also adds `cimg` beside `cryptty`: use `cimg --pane FILE` to
preview an image, or pass any other `cryptty image` arguments.
The desktop entry lives in `assets/cryptty.desktop` for distribution packaging.
The Wayland application ID matches `org.cryptty.desktop`, so desktops can
associate running windows with the installed icon. Linux uses the transparent
coffin artwork in `assets/cryptty-linux.png`; macOS retains its rounded icon.
The final SVG sources are separate: `assets/cryptty-dracula.svg` for Linux
and `assets/cryptty-macos.svg` for the dark macOS tile.
Run `make help` for the available targets.

For profile-guided optimization (PGO), train and build with one command:

```fish
./scripts/build-pgo
./target/pgo/cryptty
```

Fresh training collects data in two short-lived windows:
automatic rendering, then forced software rendering. Automatic mode uses
a compatible GPU when available. Run this from an active desktop session.
Install matching LLVM tools first with `rustup component add llvm-tools`.
The workload uses `~/.venv/bin/python` when available, or `uv run --offline
--script` with an installed Python 3.11 or newer. Its dependencies use the
Python standard library.

The script saves the executable and merged profile under `target/pgo/`,
with build artifacts under `target/pgo-build/`. All remain local, ignored
artifacts. Interrupted builds retain a training checkpoint; retrying with
unchanged source and compiler resumes the optimized build. Successful
builds remove the checkpoint. Installation also adds the `cimg` shell
shortcut beside the binary on Linux, or in `~/.local/bin` on macOS.
This shortcut runs `cryptty image` through `PATH`; keep the Cargo install
location and the shortcut directory on `PATH`.
To train and install through Cargo, run:

```fish
make install-pgo
```

This invokes `cargo install --path .` with the trained profile and the same
build cache. On Linux, installation defaults to `~/.local/bin/cryptty`;
use `make install-pgo PREFIX=/your/prefix` to override it. Other platforms
use Cargo's normal installation directory.
See [the PGO workflow](docs/performance.md#one-command-pgo-build).

Rendering uses wgpu with Metal on macOS and Vulkan or OpenGL ES on Linux.
OpenGL ES supports virtual graphics devices without a Vulkan driver. Automatic
selection prefers an integrated GPU, then discrete and virtual GPUs.
If initialization or rendering fails, automatic mode switches to the
software renderer. CPU-only graphics adapters are skipped in automatic
selection. Software mode skips GPU initialization, for VMs and drivers
without suitable GPU support.

```sh
cryptty                         # Automatic GPU selection with fallback
cryptty --renderer software     # Force CPU rendering
cryptty --renderer gpu          # Require a compatible GPU
cryptty --list-gpus             # List adapter indices, names, and types
cryptty --gpu 0 -- fish          # Require the listed adapter
```

Explicit GPU requests report errors instead of falling back. Adapter
indices refer to the current enumeration; check the list again after
hardware or driver changes. Selection uses one adapter per process.
Font rasterization remains on the CPU; the GPU caches glyph images and
draws text, backgrounds, underlines, preedit, and the cursor.

For heavier text on Linux, adjust outline thickness in physical pixels:

```yaml
font:
  embolden: 0.15
```

The default is `0.0`; values from `0.0` to `1.0` are accepted.
Press Ctrl+Shift+R to reload. Cell spacing stays unchanged. This affects
outline text on Linux; macOS, bitmap emoji, and generated box glyphs retain
their existing rendering.

The offscreen rendering comparison requires a working GPU:

```sh
cargo test gpu_pixels_match_software -- --ignored
```

Terminal compatibility covers alternate screens, bracketed paste,
focus/mouse reporting, richer text styles, and common OSC commands.
See [supported sequences and checks](docs/terminal-compatibility.md).
Output and resize redraws use a 2 ms quiet period, capped at 5 ms from the
first pending update, to combine closely spaced changes. PTY processing
and input delivery remain immediate; visible updates can share this delay.
On macOS, pending GPU redraws also wait for the next refresh interval to
keep the event loop available between frames.
Left Option acts as Alt on macOS, including Alt+h/j/k/l for configured
tmux/Vim navigation. Other Option keys use macOS character mapping;
ordinary Alt-modified key events retain the terminal's Escape prefix.
Set `window.option_as_alt` to `none`, `only_left` (default), `only_right`,
or `both` to change this; Ctrl+Shift+R applies it to the current window.
Linux ignores this setting.
Beam cursors scale to 15% of one cell's width, with a one-pixel minimum.
Drag to select and copy to the system clipboard. Paste with Ctrl-Shift-V,
Shift-Insert, or middle-click on both platforms. During application mouse
capture, use Shift-middle-click to paste from the system clipboard.
Ctrl-Shift-O copies the last completed shell command's output. The default
limits are 100 logical lines and 16,384 UTF-8 bytes. Exceeding either
limit shows a copy error and preserves the clipboard. Configure them in
`cryptty.yaml` and reload with Ctrl-Shift-R:

```yaml
command_output:
  max_lines: 100
  max_bytes: 16384
```

The keyboard binding action is `CopyCommandOutput`. Direct shells use
OSC 133 command boundaries. Inside a local tmux server, the
shortcut reads the rendered output in the active fish pane on demand
(tmux 3.8). Progress displays therefore reflect their final text. Soft wraps
count as part of the same line. When Cryptty cannot verify the complete
output, it shows an error.

Double-click selects a word; triple-click selects a logical line, including
soft-wrapped rows.
Dragging after either click extends the selection by words or lines.
Words contain Unicode letters and digits plus configurable punctuation:

```yaml
selection:
  word_characters: '/\._-~:@%+=,#?'
```

Other characters, including tmux pane separators, form word boundaries.
Reload with Ctrl+Shift+R after changing this setting.
Selection survives unrelated output and follows scrolling while its text
remains visible. Overwriting the selected text, switching screens, resizing,
starting a new selection, or pasting clears it. Copying retains plain text.
Ctrl+Shift+J enters **Vim mode** on a frozen view and starts Leap.
Jump with two characters and, when needed, a target label; continue with
Vim motions, counts, and character, line, or block selection. `y` copies
and returns to the live display. See [Vim mode](docs/vim-mode.md) for the
personal key mappings and visible-pane scope.

OpenGL transparency uses a high-precision intermediate image by default.
For lower graphics-memory bandwidth, select compact 8-bit sRGB storage:

```yaml
window:
  opengl_color_format: rgba8
```

Use `rgba16f` (the default) for 16-bit floating-point color and alpha.
The `rgba8` mode reduces precision, especially for translucent layers.
Reopen the window after changing this setting. Metal, Vulkan, software,
and fully opaque rendering retain their existing formats.
A launch option overrides the configuration file:

```fish
cryptty --opengl-color-format rgba16f
```

Ctrl-Shift-N opens a fresh shell in a new window with the same renderer
options. The shell starts in the local directory reported via OSC 7,
or in its usual home directory if that directory is unavailable.
Ctrl-click opens HTTP, HTTPS, and `file://` links, including OSC 8 targets
and plain URLs across terminal soft wraps. Hovering underlines the detected
link. Holding Ctrl shows its target beside the pointer; releasing Ctrl
hides the tooltip. Long targets wrap within a bounded tooltip and end with
an ellipsis when truncated.
Hold Shift to select or Ctrl-Shift-click links during mouse capture.
Trailing echoed `^C` is excluded from plain URLs and their word selection.

While hovering or opening links, Cryptty queries a matching local
client by terminal device. Cryptty reads the foreground tmux client's
`-L` name or `-S` path and uses the default server when neither is given.
On macOS, use absolute socket paths without spaces.
Pane snapshots preserve tmux's soft wraps, so URLs spanning pane rows open
in full. During application mouse capture,
hold Ctrl-Shift as usual. Queries run asynchronously and stop when the
interaction ends; an accepted click may finish after Ctrl is released.
The idle connection closes after five seconds. No plugin or setting is
required. Copy-mode snapshots use the currently visible scrolled content.
Remote servers, pane titles, and cropped viewports
retain the original screen-based detection.
Applications can copy text through OSC 52 to the system clipboard.

### tmux agent picker

Press **Ctrl+Shift+A** in a focused Cryptty window attached to a local
tmux server. Type to filter by task title, project, program, or
location. Use ↑ and ↓ or Ctrl+P and Ctrl+N to select a pane. Navigation
wraps at both ends of the filtered list. Enter switches
the current client to that pane, including across sessions. Esc dismisses
the picker. Ctrl+U clears the filter. The binding action is `AgentPicker`.

```yaml
agents:
  programs: [codex, claude, agy]
```

`programs` lists the foreground programs to show in the picker. Cryptty
monitors those programs for OSC 7501 in the attached session. It recognizes
`agentdeck codex` and scripts launched through Node or Bun. An empty list
disables monitoring and leaves the picker empty. Remove `agents.monitor`
from older configurations before reloading with Ctrl+Shift+R.

The control client starts with `no-output`. While any monitored job runs,
Cryptty requests output for those panes and mutes the others. A new pane
can briefly send output before detection. Cryptty discards unrecognized
output and retains only partial status messages. The picker leaves the
status blank until it receives an event. tmux passthrough is unnecessary.

For a status line, use the pane option `@cryptty_alert`. Unread values are
`blocked`, `error`, or `done`. The companion `@cryptty_alert_pid` records the
foreground job so a replacement process can retire an old alert. Switching
to a window acknowledges all its panes and preserves their picker status. Other bell events
keep the existing tmux style. This example colors a window if any pane is
waiting for input.

```tmux
set -g window-status-format "\
#{?#{P:#{?#{==:#{@cryptty_alert},blocked},1,}},#[bg=colour210],} #I:#P #W "
```

### SSH images

The Linux and macOS installers include a private `ssh` wrapper. Cryptty
prepends its directory to PATH for new shells. Existing shells and tmux
servers keep their environment. Check `command -v ssh` if a login profile
resets PATH. On Linux the default path ends in `lib/cryptty/bin/ssh`.
Use `/usr/bin/ssh` to bypass the wrapper for a single connection.

Run `ssh dev` as usual. Interactive logins use system OpenSSH and a private
multiplexed connection. Commands, file transfers, explicit forwards and
unrecognized options go straight to OpenSSH. The wrapper uses an ordinary
command channel for each media request. Servers must permit concurrent
sessions and remote commands. The Linux helper needs `sh`, `tar`, `/bin/ps`
and procfs. Each enhanced login prepends its private wrapper to PATH for
further hops. No system service or shell configuration changes are needed.

Set `ssh_install` in `cryptty.yaml` and start a new window.

- `ask` (default) prompts before installing or upgrading. The wrapper saves
  each answer under `~/.local/state/cryptty/hosts/` on the machine starting
  that hop. Delete the matching user, hostname and port entry to ask again.
- `auto` installs and updates without prompting, including subsequent hops.
- `never` skips discovery and invokes system SSH directly.

The remote files live in `~/.local/lib/cryptty/`. Both Linux binaries travel
together so a second hop may use a different architecture. A declined
installation leaves the destination unchanged.

In an enhanced SSH session, press Ctrl+V with an image on the clipboard.
Cryptty shows its dimensions and asks before uploading it as a PNG.
Press Enter to upload and paste the absolute remote path, Esc to cancel,
or Ctrl+V again to send the keystroke to the application. Changing SSH
targets before upload cancels the transfer. With no clipboard image,
Ctrl+V goes to the application as usual.

After confirmation, an upload notice stays visible until the path is
queued for the terminal. Cryptty discards new keystrokes, input method
text, clicks and scrolling during the upload. Esc or loss of focus
cancels the paste. A file already in transit may still reach the host.
Input resumes on success, cancellation or failure.

Ctrl+Shift+V, Shift+Insert and middle-click prefer clipboard text. When
they paste an image, they show the same confirmation prompt.
Uploaded files belong to the login and are deleted on normal shell exit.
Save a copy before disconnecting if a background job needs it later.

Press Ctrl+Shift+L to preview a standalone `@media(path)` line. Relative
paths use the remote foreground process's working directory. Transfers
are limited to 64 MiB per file. The helper follows the active tmux pane
and nested SSH connections. If the remote file cannot be read, the
reference stays as text. Ctrl+Shift+E remains a local file opener.

On Linux, run `./scripts/test-ssh` as an unprivileged user for the loopback
test. It uses temporary OpenSSH servers and keys, Bash, tmux and Python
3.11 or newer. The checkout must allow sshd's normal ownership checks.

### Read-only previews

Press Ctrl+Shift+L for a read-only preview of the visible pane.
A small RENDER label marks the preview. On crowded rows it shrinks to an
accent line. Press `q`, Esc or Ctrl+Shift+L to return to the live terminal.
Output continues in the background. Resizing closes the preview.
With no renderable content the shortcut leaves the terminal live.

Use `\( … \)` or `$x + y$` within prose. With single dollars, keep the
expression on one logical line with no space just inside either dollar
sign. Terminal soft wraps are fine. Use `\$` for a literal dollar.
To avoid matching prices and shell expansions, Cryptty treats a dollar
before an ASCII letter, digit, `_`, `{` or `(` as a possible opener only.

For display math, put `\[` at the end of a line and `\]` at the start of a
later line, or put `$$` on its own line above and below the formula.
Indentation and trailing spaces are fine. Math stays inside its original
cells.

Put each image or video on its own logical line. Use `@media(path)`
in clients such as Codex that hide Markdown image paths. Markdown image
syntax also works when the terminal receives the full reference.

~~~markdown
@media(/tmp/diagram.png)
@media(/tmp/demo (2).mp4)
![Diagram](/tmp/diagram.png)
~~~

Whitespace around the reference and terminal soft wraps are fine.
PNG and JPEG files fit the pane width without upscaling. Use an
absolute path, ~/ or a path relative to the known pane working directory.
Unavailable files retain their source text. Plain paths still work with
Ctrl+Shift+E.

Local MP4, MOV, M4V, WebM, MKV, AVI and MPEG videos use the optional
libmpv 2 runtime. Videos start paused with audio disabled. Click a video
or press Space or `p` to toggle playback. Hover and click the bottom bar
to seek. The keys control the last selected visible clip, defaulting to
the most visible one. Playing another clip or scrolling a video entirely
out of view pauses it. Leaving the preview stops playback.

When content overflows, a slim thumb shows your position and chevrons
point toward more content. Scroll locally with the wheel, trackpad, j/k,
PageUp/PageDown or gg/G. The preview starts at the top and leaves tmux
scrollback untouched.

The shortcut uses the focused pane on a local tmux server and
the visible terminal grid in a plain Cryptty window. Math fonts ship with
Cryptty. For Chinese labels, previews prefer an installed Simplified Chinese
font such as Noto Sans CJK SC. Set `RATEX_UNICODE_FONT` to a font file path
to override this choice. For a collection, append `#` and the family name.
To rebind the shortcut, use the keyboard action `ToggleRenderedText`.
The default format list is `rendered_text: {enabled: [latex, image, video]}`.
Set `enabled: []` to disable previews.

Resizing reflows primary-screen text and retains up to 10,000 history rows
for resize recovery. Alternate-screen applications retain a fixed grid and
receive the new size to redraw. Scrollback navigation remains with tmux.

`cryptty image FILE...` displays PNG/JPEG images inline, including through
tmux, enabling passthrough for the current pane automatically.
See [image usage and protocol scope](docs/images.md).
Add `--pane` to open a right-side tmux preview; press Enter to close it.

Configuration lives in `$XDG_CONFIG_HOME/cryptty/cryptty.yaml`, or
`~/.config/cryptty/cryptty.yaml` when `XDG_CONFIG_HOME` is unset.
Cryptty creates a missing file with plain commented YAML defaults.
Omitted settings follow the current built-in defaults. To override a
setting, add normal nested YAML. If its parent key already exists, place
the setting under that key:

```yaml
font:
  family: FantasqueSansM Nerd Font Mono
  size: 19
```

Font size uses points. On startup and reload, Cryptty appends comments for
missing fields. A matching comment under the same keys prevents a
repeat notice. Existing values and comments stay intact. No block markers
or version metadata are required.

For machine-specific settings, place an optional `cryptty.local.yaml` beside
`cryptty.yaml`. For example:

```yaml
font:
  size: 17
```

Nested mappings merge recursively, with local values taking precedence.
Lists replace the entire shared list; `[]` clears a list. A missing, empty,
or comment-only local file keeps the shared settings. Both files must contain
valid configuration. Cryptty leaves the local file unchanged and appends
default comments to the shared file only. To keep the local file out of
chezmoi, add `.config/cryptty/cryptty.local.yaml` to `.chezmoiignore`.

Press **Ctrl+Shift+R** to reload the configuration in the current window.
Reload reads both the shared and local files, including local file removal.
Font settings, padding, opacity, blur, colors, and bindings apply immediately;
the shell and terminal contents stay in place. Reload reapplies the color
palette and OSC color reset defaults. A failed reload retains the active
settings, adds `config reload failed` to the window title, and reports the
error in a ten-second in-window toast and on stderr. A successful retry
clears the toast and title message. Explicit
text bindings retain precedence over built-in shortcuts.

For a translucent background, add these settings under `window`:

```yaml
window:
  opacity: 0.8
  blur: true
```

Opacity accepts values from `0.0` to `1.0` and affects the default background.
Explicit cell backgrounds, selections, cursors, and images retain their own
opacity. Transparent mode uses grayscale text coverage and blends in linear
light to avoid dark glyph edges. On the GPU it adds an intermediate texture
and a full-window encoding pass. `opacity: 1.0` restores the opaque RGB path and
disables blur. Defaults remain `opacity: 1.0` and `blur: false`.

Transparency works with GPU rendering on compatible alpha surfaces and with
software rendering on Linux/Wayland. Software rendering supplies premultiplied
pixels to the compositor through softbuffer's alpha-buffer API, pinned to an
upstream commit until that API is released. Unsupported surfaces retain an
opaque background and log a notice. The GPU renderer selects an 8-bit-alpha
format to preserve smooth glyph edges. Metal uses premultiplied pixels with the
surface mode advertised by wgpu. macOS blur uses the native window effect.
On Linux, the compositor performs blur for both rendering backends; its
strength follows desktop settings, without a per-window pixel radius.
The standard `ext-background-effect-v1` protocol supports niri 26.04 and KWin;
the legacy KDE protocol remains a fallback. Other Wayland compositors may
ignore the blur hint.
Ctrl+Shift+R applies both settings to the current window.

The GPU renderer caches unchanged rows' background and text geometry and
uploads the changed span of its geometry buffer. Cursor and other overlays
are rebuilt independently. Presentation still draws the full frame; the
cache reduces CPU scene-building work and GPU uploads during small updates.

On macOS, fonts use CoreText through crossfont and follow the system's
font-smoothing setting. On Linux, fonts use Swash; `font.hinting` applies
to that renderer.

Choose fonts for one or more separate Unicode ranges with `codepoint_map`:

```yaml
font:
  codepoint_map:
    - ranges: ["U+23CE", "U+25B2", "U+25BC", "U+2580-U+259F"]
      family: DejaVu Sans Mono
```

The built-in defaults use FantasqueSansM Nerd Font Mono at 19 pt, with
LXGW WenKai Mono Screen as the first fallback family. Install both families
to obtain this appearance. Omitting `codepoint_map` or setting it to `[]`
leaves all characters to the primary font and normal fallback selection.
Only explicit mappings override font selection for Unicode ranges.

The renderer generates U+2500–U+259F directly from cell geometry, taking
priority over font mappings. Existing mappings for these ranges may remain
in the config. Shades fill the whole cell with uniform 25%, 50%, or 75%
coverage; ordinary symbols such as `⏎ ▲ ▼` still use font mappings.

Add multiple entries for different families; later entries take priority
where ranges overlap. Ranges accept Unicode scalar values in `U+HEX` or
`U+HEX-U+HEX` form. Bold and italic select matching faces when available.
An unavailable family warns and falls back to the primary family. A missing
glyph follows the normal fallback path.

The primary family and size define the grid, with one bottom pixel
reserved for rasterized descenders. Block and beam cursors cover the cell
height. All font families and styles start at the configured point size.
Primary-font glyphs retain their original pixels, size, and bearings in
every style. Drawing clips overflow to the allocated cells. Fallback glyphs
that fit retain their original pixels and baseline-relative placement.
Oversized fallback spacing glyphs are rendered smaller, preserving aspect
ratio, using their rasterized width and height to fit their allocated cells.
If the rasterizer still returns an oversized bitmap, it is downsampled to
fit. Bearings that place a bitmap outside its cells are shifted just enough
to bring it inside. Combining marks retain their attachment placement;
generated box drawing and block elements already follow cell geometry.

## Keyboard bindings

Bindings send text directly to the application, ahead of built-in shortcuts
and negotiated keyboard encoding. For Shift+Enter to send legacy Alt+Enter:

```yaml
keyboard:
  bindings:
    - key: Enter
      modifiers: [Shift]
      text: "\u001b\r"
```

Keys accept names such as `Enter`, `Tab`, `Escape`, `ArrowUp`, and `F1`, or
one character from the unmodified keyboard layout, such as `v`. Modifiers
accept `Shift`, `Control`, `Alt`, and `Super` (Command on macOS). Matching
requires exactly the listed modifiers; an omitted list means none. Later
bindings take priority. Empty text consumes the key without sending bytes.
YAML double-quoted strings support escapes such as `\u001b`, `\r`, and `\n`.
Text bindings repeat while held and retain their initial match until release.
Text composition takes priority. Press Ctrl+Shift+R after changing bindings.
The example sends `ESC` plus Return and works through tmux with
`extended-keys off`; the isolated PTY test verifies the emitted bytes.
To change the Vim mode entry shortcut, add a `VimMode` action:

```yaml
keyboard:
  bindings:
    - {key: j, modifiers: [Control, Shift], action: VimMode}
```

Each binding requires exactly one of `text` or `action`. `VimMode` enters
Vim mode and starts Leap; pressing it again starts another Leap. In
navigation and selection mode, `q` behaves like `Esc`; Leap and `f`/`t`
searches still accept `q` as input. The action
runs once per press. Text composition takes precedence. Any configured
`VimMode` binding replaces the default Ctrl+Shift+J shortcut. Multiple entry
bindings are allowed. Later bindings win, including text bindings on the
same key. Empty text on Ctrl+Shift+J disables the default shortcut.
Ctrl+Shift+R reloads these bindings. Automatic file watching remains outside
this implementation.

See [performance experiments and measurements](docs/performance.md).
See [deferred work and follow-up notes](docs/roadmap.md).

### Media hints

Press Ctrl+Shift+E (External) to label local image and video paths in
the visible pane. Type a label to open the file in the default application.
Labels use the home row (a s d f g h j k l), with longer sequences for
more than nine paths. Backspace removes a letter and Esc cancels.
The keyboard action is `MediaHints`.

Use absolute paths or ~/ paths. Relative paths use the focused tmux
pane's current directory or the terminal's known working directory.
Quote paths containing spaces or escape spaces with a backslash.
Labels follow file extensions. Cryptty checks the selected file on open.

### Marker copy

Press `Ctrl+Shift+M` to freeze the visible viewport and show copy labels.
Type a label to copy its target and leave the mode; `Esc` cancels and
`Backspace` removes the last label character. With no label prefix entered,
`s` starts Leap on the same frozen viewport, followed by the usual Vim
navigation and selection. Clear a partial label with `Backspace` before
using `s` to start Leap. Existing Vim/Leap shortcuts remain available
through `Ctrl+Shift+J`.

Labels never start with `s`; later letters may include it. Their ordering
favors easy QWERTY keys and alternating hands (`f` before `a`, `fh` before
`fr`). Labels have equal lengths so completing one copies immediately.
While a label prefix is entered, matching targets retain their original
colors and surrounding text fades gently. Clearing the prefix restores
the original colors.

Recognition uses a frozen viewport and runs independently for each pane.
Soft-wrapped rows form one logical line; hard newlines end it. Candidates
come from commands, machine tokens, and styled phrases. Candidates touching
hidden text are discarded before overlap resolution. Recognition performs
no command execution, executable lookup, or filesystem access.

**Whole commands**

Every command must pass shell-word splitting, including balanced quotes.
Its first word, up to a shell operator, must resemble an executable: the
basename starts with an ASCII lowercase letter and contains only ASCII
letters, digits, `_`, `-`, or `.`. Paths must start with `/`, `./`, or `~/`.
This heuristic does not fully parse shell grammar.

At the start of a trimmed logical line, any one of these qualifies:

- A `$ ` prompt, which is omitted from the copied text.
- An argument beginning with `-` or `--`, followed by an ASCII letter or
  digit, such as `-S` or `--versions`.
- An argument containing `*`, at least one ASCII letter or digit, and no
  whitespace, such as `*.log`. Quoted patterns also qualify after splitting.
- An unquoted, unescaped `|`, `<`, `>`, `;`, or `&&` with nonempty text on
  both sides. This is a structural hint, not a shell-syntax validator.
- A highlighted executable: every glyph up to the first whitespace or
  shell-operator character has a non-default foreground color. Colors may
  vary within that token; the next non-whitespace character must differ
  from its final glyph's color. Bold or underline alone does not qualify.
  This color boundary check operates on raw text without quote awareness.

For color-only recognition, unknown bare executable names must fit within
`command_name_max_length` (default `16`). Executable paths and names found
in the predefined vocabulary, `known_commands`, or learned history are
exempt from that length limit. Known names still require color evidence.
Prompt, option, glob, and shell-operator recognition remain independent of
the vocabulary, so unfamiliar commands can still qualify.

If line-start recognition fails, the scan tries whitespace boundaries that
begin a new non-default foreground color, comparing non-whitespace glyphs.
These later starts require a highlighted executable; options or operators
alone do not qualify. Prefixes such as `Ran `, `❯ `, or `➜ ` have no special
meaning. A prefix sharing the executable's color can prevent this match.
Color comparisons use the frozen display palette.

The first accepted command extends to the trimmed end of its logical line,
preserving arguments, quotes, operators, and internal spaces across colors
and soft wraps. Plain `git status` lacks the required evidence; `$ git
status` and a distinctly colored `git` followed by `status` qualify. Prose
with similar structure can also match.

**Command history hints**

```yaml
markers:
  command_name_max_length: 16
  known_commands: [my-company-deploy-tool]
  command_history:
    enabled: true
    shell: fish
    path: null
    refresh_interval_seconds: 600
```

History refresh runs in a background worker at window startup and every
10 minutes by default. The interval accepts positive seconds. Unchanged
files are skipped; marker recognition uses an in-memory snapshot and never
reads history or launches a shell. Config reload restarts the worker when
history settings change. Existing marker sessions keep their frozen targets.

`shell` selects the history format; fish is currently supported. With a
null `path`, the worker uses `$XDG_DATA_HOME/fish/fish_history`, falling back
to `~/.local/share/fish/fish_history`. An exported `fish_history` session
name selects `<session>_history`; an empty name disables discovery. Supply
an explicit file path for another session or location. Paths are literal;
use an absolute path rather than `~` or shell-variable expansion.

The worker reads at most the last 4 MiB and retains at most 8,192 distinct
names. It decodes fish's history escaping and extracts the first executable
basename from each parseable entry. It does not learn commands nested behind
wrappers such as `sudo`, later pipeline stages, or shell control flow.
History supplies hints, including aliases and functions; successful command
execution is not verified.

The cache contains command names only, excluding arguments and timestamps.
It resides under `$XDG_CACHE_HOME/cryptty` (normally `~/.cache/cryptty`),
separated by history source path. Missing or unreadable history leaves the
last available names usable. `enabled: false` disables history learning and
cached history hints; predefined and configured names remain available.

**Machine tokens and styled phrases**

- URLs: case-insensitive `http`, `https`, `ftp`, `file`, and `ssh` schemes
  followed by `://`; whitespace, quotes, and angle brackets end the match.
- Paths: slash-containing tokens, including relative, Unix, and Windows
  drive paths; whitespace, quotes, angle brackets, and `|` end the match.
  Trailing `:line` or `:line:column` is omitted when copied.
- IP addresses: valid IPv4 or IPv6 values, excluding fragments of longer
  identifiers. An IPv4 port may follow but is excluded from the target.
- UUIDs: hexadecimal groups in the `8-4-4-4-12` form.
- Hashes: hexadecimal words of at least `hash_min_length` characters
  (default `7`), including at least one hexadecimal letter.
- Styled phrases: consecutive glyphs with identical full styles, using
  bold or a non-default foreground color. Trimmed phrases need at least
  `styled_min_length` Unicode characters (default `5`, counting spaces).

Automatic links and URL markers allow Unicode in paths, queries and
fragments. A URL such as `https://ci.example/job/服务端/616/console` stays
intact. Chinese punctuation such as `，` and `。` ends the URL. The host and
standalone file paths still stop at the first non-ASCII character.
Explicit OSC 8 links retain their original URI.

URLs and paths discard trailing punctuation and unmatched closing brackets;
balanced brackets remain part of the target.

**Overlap resolution and badges**

At an identical start, the longest candidate wins; equal lengths use the
priority order: command, URL, path, IP address, UUID, hash, styled phrase.
Remaining candidates are considered in that same priority order.
Commands suppress contained styled fragments. URLs suppress all contained
candidates. Other machine tokens suppress contained machine tokens but
allow styled phrases. Styled phrases suppress no contained candidates.
Each position permits at most `overlap_max` targets (default `2`). Selected
targets receive labels in text order.

Badge positions alternate above and below the target's start by overlap
lane, with each additional pair farther out. Collision handling first tries
a horizontal shift of at most one badge width, then a nearby vertical
position. Layout uses the full target set, keeping positions stable during
label filtering. Screen edges constrain placement; crowded layouts may
still overlap when no position fits within the horizontal limit.

The `markers` configuration accepts `styled_min_length` (default `5`,
including internal spaces), `hash_min_length` (default `7`, with at least
one hexadecimal letter), and `overlap_max` (default `2`). Each must be
positive. A styled phrase and an embedded path may have separate labels;
machine-token components inside recognized URLs or other tokens are
suppressed according to the rules above.
Badges use their own small font and pixel layout. A custom keyboard binding
can use `action: MarkerMode` to replace the default shortcut.

Marker label weight, background color, and opacity can be adjusted:

```yaml
markers:
  label_background: '#e8dca0'
  accent_colors: ['#70c9ff', '#ff9fce', '#a6e89a']
  label_embolden: 0.3
  label_opacity: 0.8
  indicator_opacity: 0.85
```

Colors accept quoted `#RRGGBB` or `0xRRGGBB` values. The base color defaults
to `#fef991`; overlapping targets use `accent_colors` in order, cycling
when needed. The defaults appear above. An empty accent list uses the base
color for every target. Each badge and range indicator shares
one color; label text switches between dark and white for contrast.
`label_embolden` expands label strokes by `0.0` to `1.0`
physical pixels on Linux and macOS (default `0.3`). Fractional values such
as `0.2` give a subtle increase; larger values give thicker strokes.
Thickening applies to glyph outlines before rasterization.
Label background opacity defaults to `0.8`, and indicator opacity to `0.85`.
Both opacity values accept `0.0` (transparent) to `1.0`
(opaque). Label text retains full opacity. Press `Ctrl+Shift+R` to reload,
then reopen marker mode. Color changes require no rebuild.

### Local marker samples

Press `Ctrl+Shift+F12` (action `CaptureSample`) to freeze the visible grid,
including all visible panes. Review it before saving. Up and Down select a
row, Space toggles its mask, and Tab hides or shows the instructions.
Some credential assignments and private key blocks are masked automatically.
Check the whole screen for anything else you want to exclude.

Enter saves a plaintext JSON file under
`~/.local/share/cryptty/marker-samples/`. Esc or resizing cancels the preview.
The directory and files are private to the user. Identical samples are
deduplicated. No sample is uploaded.

Each row stores styled text runs with zero-based column offsets, cell widths,
RGB colors, bold, italic, underline and link flags. The wrapped field gives
the soft wrap column or null. Masked rows are null. Hidden text, hyperlink
destinations, images and scrollback are omitted.
