# sketch-control-panel

`sketch-control-panel` (`sketchctl`) is a permission-gated Model Context Protocol (MCP) server, `zwlr_layer_shell_v1` top control pill, iced control panel drawn as an engineering sheet, and tuned neural voice engine for Wayland desktops running `niri`.

## Capabilities

- **Permission-Gated Computer Use**: Every screen, AT-SPI, input, and virtual camera tool defaults to `Stopped` (denied). Coding agents call `request_computer_use` and wait for the local operator to click **Allow** or **Deny**.
- **`zwlr_layer_shell_v1` Top Control Pill**: An overlay-layer Wayland surface (`namespace = "sketch-control-panel-overlay"`, `keyboard_mode = NONE`, `exclusive_zone = 0`) sits cleanly below top status bars, never appears in `niri`'s window switcher or tiling layout, never steals keyboard focus when clicked, and displays a live countdown timer, granular capability toggles, and **Pause** / **Resume** / **Stop** controls.
- **Standalone Pure-Rust `sketchctl` CLI**: Fast (`<2ms` startup) GTK-free command-line interface and `sketchctl mcp` stdio bridge with aligned ANSI tables, `--json`, `--color`, `sketchctl doctor`, and shell completions for bash, fish, and zsh.
- **Granular Capability Switches & Window Pinning**:
  - **Screen Capture** (`zwlr_screencopy_manager_v1` 1:1 logical PNG screenshots)
  - **AT-SPI Accessibility** (`odilia-app/atspi` with P2P direct peer sockets enabled, automatic D-Bus broker fallback, NixOS AppArmor accessibility rules, bounded node budget, per-call timeouts, and `ActionProxy`-first invocation)
  - **Input Synthesis** (`zwlr_virtual_pointer_manager_v1`, `zwp_virtual_keyboard_manager_v1` with dynamic Unicode XKB slots, and `$NIRI_SOCKET` window actions, rejecting coordinates inside `sketch-control-panel` windows or the top layer-shell pill plus a 12px margin)
  - **Virtual Camera** (`v4l2loopback` video feed that switches immediately to a Material 3 "SESSION PAUSED" slate when paused)
  - **Window Pinning** (optional `niri` `window_id` filter restricting input, AT-SPI, and window actions to one target window)
- **Aids for Visual Agents**:
  - The pointer glides to its target on a straight line with a minimum-jerk speed profile. It jumps only when its last position is not known.
  - `mouse_action` and `keyboard_action` accept `capture: {}`. The call then returns a screenshot of the same view as the last `capture_screen`, taken after the screen is stable, with a ring at the pointer position.
  - `capture_screen` accepts `settle_ms` (wait until the screen is stable), `region` (capture a part of the output at higher detail), and `marks` (draw numbered rings at given points, to check a target before a click).
  - `coord_space: "image"` always refers to the last image of that output, also when the image shows a `region`.
- **Tuned Neural Voice Queue**: Synthesizes speech with `en-US-AriaNeural` at `-5%` rate, normalizes loudness with FFmpeg EBU R128 (`I=-13 LUFS`, `TP=-0.5 dBTP`, `LRA=7`), and plays sequentially over PipeWire (`pw-play`).

## Workspace Layout

- `crates/sketch-core`: Lease state machine, approval queue, audit ring buffer, DankMaterialShell Material You token loader, and Unix socket IPC (`$XDG_RUNTIME_DIR/sketch-control-panel/daemon.sock`).
- `crates/sketch-voice`: Sequential neural TTS synthesis, loudness normalization, and PipeWire playback queue.
- `crates/sketch-wayland`: `$NIRI_SOCKET` IPC, `zwlr_screencopy_manager_v1` capture, virtual pointer/keyboard synthesis, `v4l2loopback` controller, and AppArmor-compatible AT-SPI2 client.
- `crates/sketch-daemon`: Async IPC daemon core orchestrating leases, Wayland subsystems, virtual camera streaming, and voice playback.
- `crates/sketch-mcp`: `rmcp` stdio server and idempotent installer for Claude Code, Codex, and Antigravity.
- `crates/sketch-cli`: Standalone pure-Rust `sketchctl` CLI (`status`, `doctor`, `start`, `pause`, `resume`, `stop`, `toggle`, `pin`, `windows`, `outputs`, `approve`, `deny`, `speak`, `mute`, `gui`, `headless`, `mcp`, `completions`).
- `crates/sketch-panel`: `sketch-control-panel`, an iced control panel (hosts the daemon core and the StatusNotifierItem tray) and the agent pill, a `zwlr_layer_shell_v1` overlay it runs as a child process (`--pill`) while a session or approval is live.

## Control Panel

`sketch-control-panel` opens one window drawn as an engineering sheet. It uses
a light finish when the desktop prefers light and a dark finish when it prefers
dark (the XDG portal `color-scheme`). Pick a sheet from the column on the left:

| Sheet | What it shows | What you can change |
| --- | --- | --- |
| S1 Index | Every sheet | — |
| S2 Pulse | CPU per thread, memory and ZFS ARC, network, sensors, pressure, load | — |
| S3 Backup | `restic-backups-*` runs from the journal, next timer, ZFS snapshots | Start a backup now |
| S4 Agent | Computer-use session, capabilities, voice, camera, approvals, audit log | Everything the old control center did |
| S5 Scheduler | sched_ext schedulers from `scx_loader`, mode, flags per mode | Scheduler, mode, restore default, stop |
| S6 Power | Power profile, governor, EPP, frequency limits, boost, battery | All of these |
| S7 Hardware | Block diagram and parts list from sysfs | — |
| S8 NixOS | Flake input ages, generations, reboot pending, failed units | — |

Controls that change the system go through polkit. With the NixOS module,
`services.sketch-control-panel.panel.controlUsers` (default: `mcp.users`) may use
them without a password from an active local session. cpufreq writes run the
`sketch-power` helper, which accepts only `governor`, `epp`, `boost`, and
`max-freq` with values the kernel advertises. Set `panel.flakeLock` if your
configuration's `flake.lock` is not at `/etc/nixos/flake.lock`.

## Standalone Nix Flake

Build and inspect:

```sh
nix build .#default
./result/bin/sketchctl doctor
./result/bin/sketchctl gui --minimized
./result/bin/sketchctl start --minutes 15
./result/bin/sketchctl status
```

Register with coding agents (`~/.claude.json`, `~/.codex/config.toml`, and `~/.gemini/config/mcp_config.json`):

```sh
sketchctl mcp install --client all
```

### NixOS Module (`nixosModules.default`)

```nix
{
  imports = [ inputs.sketch-control-panel.nixosModules.default ];

  services.sketch-control-panel = {
    enable = true;
    virtualCamera.enable = true;
    mcp = {
      users = [ "alice" ];
      client = "all";
    };
  };
}
```

### Home Manager Module (`homeManagerModules.default`)

```nix
{
  imports = [ inputs.sketch-control-panel.homeManagerModules.default ];

  services.sketch-control-panel = {
    enable = true;
    configureNiriLayerRules = true;
  };
}
```

## License

Dual-licensed under Apache-2.0 or MIT (`LICENSE-APACHE` and `LICENSE-MIT`).
