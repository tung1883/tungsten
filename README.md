<p align="center"><img src="design/tungsten.master.png" alt="Tungsten" width="200"></p>

# Tungsten

A terminal for Windows, forked from [WezTerm](https://github.com/wezterm/wezterm). It adds the things I wanted while working in PowerShell next to coding agents: a gutter that shows which command failed, a command line for jumping around the output, drawing on screen, and faster handling of large output.

Everything WezTerm does still works. Its documentation is at [wezterm.org](https://wezterm.org/).

## What it adds

| Feature | How to use it |
|---|---|
| Line numbers, with ✓ or ✗ beside each command and its run time | `Alt+N` shows or hides |
| Command line at the bottom | `:` at an empty prompt, or `Alt+G` |
| Command marks on the scroll bar, failed ones in red | automatic |
| Sticky header: the command stays on screen while you read its output | automatic |
| Draw over the window: shapes, text, five brush widths, box select to move or delete several items, copy and paste, clear all, pan and zoom | `Alt+D` or `:draw`; the `?` button lists the keys, `Esc` exits |
| Pin selected lines to the top | select, then `Alt+K`; again to release |
| Mask things that look like tokens and passwords | `Alt+M`, off by default |
| Copy mode with `Shift`+arrow selection | `Alt+V` |
| Button listing the launch menu, beside `+` | click |
| Smooth scrolling | automatic |

### The `:` line

| Type | Result |
|---|---|
| `42`, `$` | jump to a line |
| `12,30` | highlight those lines |
| `12,30y` | copy them |
| `v`, `42v`, `12,30v` | enter copy mode there |
| `::` at an empty prompt | send a plain `:` to the shell |

### From the bundled config

These come from the Lua and PowerShell files in [`tungsten/`](tungsten): jump between commands (`Alt+Up`/`Down`), copy the last command's output (`Alt+C`), a command list (`Alt+T`), ask an agent (`Alt+A`, Claude or Codex), project switcher (`Alt+P`), notifications for long commands, and a settings screen (`Ctrl+,`).

## Performance

Benchmark of the terminal core alone (`cargo run --release -p wezterm-term --example bench`, 64 KiB chunks, one machine), in MB/s:

| Output | Before | Now |
|---|---|---|
| plain ASCII | 175 | 490 |
| coloured (SGR) | 65 | 141 |
| unicode / CJK / box drawing | 28 | 49 |
| full-screen app (cursor moves + colour) | 48 | 98 |

What changed: fat LTO and one codegen unit; runs of plain and non-ASCII text are written to a line in one step; plain `ESC [ params final` sequences skip the state machine; text runs reach the terminal without a heap allocation each; lines leaving scrollback are reused instead of freed and reallocated.

Also: typed-key echo is shown without the 3 ms coalescing wait; the frame limit follows the monitor's refresh rate (`max_fps = 0`, was 60); and the message loop no longer spins while a paint is throttled, which halved GUI CPU during sustained output (70 s to 37 s of CPU for a 32 MB flood). That flood itself takes the same ~39 s: through ConPTY the limit is `OpenConsole`, not the terminal.

To profile one scenario: build with `--profile profiling`, run the example with `PROFILE=1 <scenario>`, then `python term/examples/bench/resolve.py <exe> samples.txt` (Windows, GNU toolchain).

## Build (Windows)

You need Rust with the MSVC toolchain, Visual Studio C++ build tools and [Strawberry Perl](https://strawberryperl.com).

```powershell
git clone --recursive https://github.com/tung1883/tungsten
cd tungsten
cargo build --release -p wezterm-gui -p wezterm -p wezterm-mux-server
```

The program is `target\release\wezterm-gui.exe`. To install it, copy these from `target\release` into one folder, and rename `wezterm-gui.exe` to `tungsten.exe` if you like:

    wezterm.exe  wezterm-gui.exe  wezterm-mux-server.exe
    conpty.dll  OpenConsole.exe  libEGL.dll  libGLESv2.dll

Then install the config. It needs PowerShell 7, and Neovim for some features. An existing `.wezterm.lua` and profile are backed up. Put settings for one machine in `~/.wezterm.local.lua`, which the installer leaves alone; it returns a function: `return function(config, wezterm) config.font_size = 13 end`.

```powershell
pwsh -File tungsten\install.ps1
```

## Limits

- Developed and tried only on Windows 10.
- With splits shown through the background server or a remote domain, the gutter can push the right-hand panes out of line.
- A wrapped line takes more than one line number.
- Line numbers, ✓/✗ and `:` at the prompt depend on the shell marks installed by the config. They do not work for shells kept by the background server.
- Masking hides only patterns it knows, and copying still gives the real text.
- This is a young personal fork. Some features have had little hands-on testing.

## Credits and licence

Built on [WezTerm](https://github.com/wezterm/wezterm) by Wez Furlong and contributors. MIT licensed, see [LICENSE.md](LICENSE.md).
