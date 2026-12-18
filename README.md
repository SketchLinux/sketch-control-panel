# Sketch Control Panel

The control panel of [Sketch Linux](https://github.com/SketchLinux), an
opinionated NixOS desktop built on the `niri` compositor. One window, drawn as
an engineering sheet, shows and changes the system: load, backups, the
sched_ext scheduler, power, hardware, NixOS generations, and the computer-use
session of coding agents.

![The Pulse sheet: CPU package with cores hatched by load, memory drawn as a dimensioned module, network trace, sensors and pressure](docs/screenshots/pulse.png)

| | |
| --- | --- |
| ![Backup sheet](docs/screenshots/backup.png) | ![Agent sheet with its pill](docs/screenshots/agent.png) |
| **Backup**: each target's pipeline, runs as a revision table, ZFS snapshots | **Agent**: session states, capabilities, the pill above the sheet |
| ![Scheduler sheet](docs/screenshots/scheduler.png) | ![Power sheet](docs/screenshots/power.png) |
| **Scheduler**: sched_ext schedulers as a terminal strip, mode switch | **Power**: profile, governor, EPP, frequency cap, battery |
| ![Hardware sheet](docs/screenshots/hardware.png) | ![NixOS sheet](docs/screenshots/nixos.png) |
| **Hardware**: block diagram and parts list | **NixOS**: flake input ages, generations |

The agent pill, a layer-shell overlay shown while a computer-use session or
approval is live:

![Agent pill](docs/screenshots/pill.png)

The sheet follows the desktop's light/dark preference; these screenshots use
the dark finish. In tall tiles the tables move under the drawing.

It also contains the computer-use stack itself: a permission-gated Model
Context Protocol (MCP) server (`sketchctl mcp`), a `zwlr_layer_shell_v1` agent
pill, a virtual camera, and a neural voice queue.

## Capabilities

- **Permission-Gated Computer Use (Host or Nested `niri`)**: Every screen, AT-SPI, input, microphone, and virtual camera tool defaults to `Stopped` (denied). Coding agents call `request_computer_use` and wait for the local operator to choose **Nested**, **Host**, or **Deny** on the top pill or Sheet 4.
- **Concurrent Nested `niri` Workspaces**: Approving **Nested** (or running `sketchctl start --nested`) hides the host pill and spawns a temporary `niri` compositor window (`$XDG_RUNTIME_DIR/sketch-control-panel/nested-<N>`) with its own virtual pointer/keyboard seat (never touching host focus or input), private `dbus-daemon` + AT-SPI2 bus, inner control panel daemon and layer-shell pill, PipeWire audio passthrough, and per-workspace browser profile shims. Multiple parallel agents can run separate nested workspaces (`nested-1`, `nested-2`, …) simultaneously.
  - A nested workspace is a separate desktop session, not a sandbox. Its programs run as you, with your files, your network and the environment of your graphical session, so all installed software is available.
  - A workspace closes when you close its window, when you stop it, or 10 minutes after its lease stopped. A new **Nested** approval for the same agent in that time renews the lease and keeps the open programs.
  - A host session cannot send input into the window of a nested workspace. Use the `session_id` of that workspace.
  - Logs and the temporary browser profile of a workspace are in `$XDG_CACHE_HOME/sketch-control-panel/nested/nested-<N>` and are deleted when the workspace closes.
- **`zwlr_layer_shell_v1` Top Control Pill**: An overlay-layer Wayland surface (`namespace = "sketch-control-panel-overlay"`, `keyboard_mode = NONE`, `exclusive_zone = 0`) sits cleanly below top status bars, never appears in `niri`'s window switcher or tiling layout, never steals keyboard focus when clicked, and displays a live countdown timer, granular capability toggles (`CAP`, `A11Y`, `IN`, `CAM`, `MIC`), and **Pause** / **Resume** / **Stop** controls.
- **Standalone Pure-Rust `sketchctl` CLI**: Fast (`<2ms` startup) GTK-free command-line interface and `sketchctl mcp` stdio bridge with aligned ANSI tables, `--json`, `--color`, `sketchctl doctor`, `sketchctl nested`, and shell completions for bash, fish, and zsh.
- **Granular Capability Switches & Window Pinning**:
  - **Screen Capture** (`ext-image-copy-capture-v1` 1:1 logical PNG screenshots)
  - **AT-SPI Accessibility** (`odilia-app/atspi` with P2P direct peer sockets enabled, automatic D-Bus broker fallback, NixOS AppArmor accessibility rules for both host and nested buses, bounded node budget, per-call timeouts, and `ActionProxy`-first invocation)
  - **Input Synthesis** (`zwlr_virtual_pointer_manager_v1`, `zwp_virtual_keyboard_manager_v1` with dynamic Unicode XKB slots, and `$NIRI_SOCKET` window actions, rejecting coordinates inside `sketch-control-panel` windows or the top layer-shell pill plus a 12px margin)
  - **Virtual Camera** (`v4l2loopback` video feed that switches immediately to a Material 3 "SESSION PAUSED" slate when paused)
  - **Microphone Conversation** (`pw-record` 16 kHz mono + adaptive energy VAD gated by `MIC`, off by default)
  - **Window Pinning** (optional `niri` `window_id` filter restricting input, AT-SPI, and window actions to one target window)
- **Aids for Visual Agents**:
  - The pointer glides to its target on a straight line with a minimum-jerk speed profile. It jumps only when its last position is not known.
  - `mouse_action` and `keyboard_action` accept `capture: {}`. The call then returns a screenshot of the same view as the last `capture_screen`, taken after the screen is stable, with a ring at the pointer position.
  - `capture_screen` accepts `settle_ms` (wait until the screen is stable), `region` (capture a part of the output at higher detail), and `marks` (draw numbered rings at given points, to check a target before a click).
  - `coord_space: "image"` always refers to the last image of that output, also when the image shows a `region`.
- **Multi-Harness Live Voice & SoTA STT Queue**:
  - Registers specialized MCP configs for **Claude Code**, **Codex**, **Pi** (`~/.pi/agent/mcp.json` with `exposure: "deferred"`), and **Antigravity** (`--client <claude|codex|pi|antigravity>`).
  - When Antigravity's built-in Voice Mode (Gemini Live) is active, `live_mode: true` (`set_live_mode`) suppresses duplicate local TTS playback so spoken interaction stays inside Gemini Live while desktop actions flow through MCP.
  - For harnesses without built-in Live Voice (`pi`, `codex`, `claude`, or text-mode sessions), `speak` synthesizes tuned `en-US-AriaNeural` (`-5%` rate, FFmpeg EBU R128 `-13 LUFS` / `-0.5 dBTP`), while `listen` and `converse` transcribe spoken operator replies on this machine: a warm `onnx-asr` (`nemo-parakeet-tdt-0.6b-v3`) worker, then local Whisper (`whisper-cli` or `faster-whisper`).
  - The Nix package contains the files of the default model, so the first use needs no download. A different model (`stt_model`) is downloaded by `onnx-asr` at its first use.
  - Microphone audio does not leave the machine by default. The panel does not read `OPENAI_API_KEY`, `GEMINI_API_KEY` or other keys from the environment.
  - To use a remote OpenAI-compatible `/v1/audio/transcriptions` server, set its address in `SKETCH_STT_URL` (and its key in `SKETCH_STT_API_KEY`, if it needs one) and select the `open_ai_compat` backend. Audio then goes to that server only.

## Workspace Layout

- `crates/sketch-core`: Lease state machine, approval queue, audit ring buffer, DankMaterialShell Material You token loader, and Unix socket IPC (`$XDG_RUNTIME_DIR/sketch-control-panel/daemon.sock`).
- `crates/sketch-voice`: Sequential neural TTS synthesis, EBU R128 loudness normalization, PipeWire VAD microphone capture, and persistent SoTA STT workers.
- `crates/sketch-wayland`: `$NIRI_SOCKET` IPC, `ext-image-copy-capture-v1` capture, virtual pointer/keyboard synthesis, `v4l2loopback` controller, and AppArmor-compatible AT-SPI2 client.
- `crates/sketch-daemon`: Async IPC daemon core and multi-instance nested `niri` workspace supervisor orchestrating leases, Wayland subsystems, virtual camera streaming, and voice/STT turns.
- `crates/sketch-mcp`: Harness-specialized `rmcp` stdio server, multi-session nested router, and idempotent installer for Claude Code, Codex, Pi, and Antigravity.
- `crates/sketch-cli`: Standalone pure-Rust `sketchctl` CLI (`status`, `doctor`, `start`, `pause`, `resume`, `stop`, `toggle`, `pin`, `nested`, `windows`, `outputs`, `approve`, `deny`, `speak`, `listen`, `converse`, `mute`, `gui`, `headless`, `mcp`, `completions`).
- `crates/sketch-panel`: `sketch-control-panel`, an iced control panel (hosts the daemon core and the StatusNotifierItem tray) and the agent pill, a `zwlr_layer_shell_v1` overlay it runs as a child process (`--pill`) on the host desktop or inside each nested `niri` workspace.

## Control Panel

`sketch-control-panel` opens one window drawn as an engineering sheet. It uses
a light finish when the desktop prefers light and a dark finish when it prefers
dark (the XDG portal `color-scheme`). Pick a sheet from the column on the left:

| Sheet | What it shows | What you can change |
| --- | --- | --- |
| S1 Index | Every sheet | — |
| S2 Pulse | CPU per thread, memory and ZFS ARC, network, sensors, pressure, load | — |
| S3 Backup | Every backup target: its pipeline, runs from the journal, next run; ZFS snapshots | Pick a target, start it now |
| S4 Agent | Computer-use session, capabilities, voice, camera, approvals, audit log | Start, pause, stop, capabilities, approvals, voice, camera |
| S5 Scheduler | sched_ext schedulers from `scx_loader`, mode, flags per mode | Scheduler, mode, restore default, stop |
| S6 Power | Power profile, governor, EPP, frequency limits, boost, battery | All of these |
| S7 VPN | WireGuard tunnels from NetworkManager: state, endpoint, last handshake, transfer, allowed IPs, DNS, autoconnect; the kill switch | Import a `.conf` (paste or pick a file), connect, disconnect, autoconnect, remove, kill switch |
| S8 Hardware | Block diagram and parts list from sysfs | — |
| S9 NixOS | Flake input ages, generations, reboot pending, failed units | — |

Controls that change the system go through polkit. With the NixOS module,
`services.sketch-control-panel.panel.controlUsers` (default: `mcp.users`) may use
them without a password from an active local session. cpufreq writes run the
`sketch-power` helper, which accepts only `governor`, `epp`, `boost`, and
`max-freq` with values the kernel advertises. Set `panel.flakeLock` if your
configuration's `flake.lock` is not at `/etc/nixos/flake.lock`.

The VPN sheet changes WireGuard profiles through NetworkManager, which asks
polkit. A pasted or picked `.conf` is checked line by line before it is saved;
the private key goes to NetworkManager and the panel does not show it again.
Handshakes and transfer counters come from `sketch-vpn status`, a
socket-activated service with only `CAP_NET_ADMIN` that reports peers without
keys. The kill switch is the NixOS option `sketch.vpn.killSwitch`: the sheet
writes it into `hosts/<hostName>/panel.nix` of the configuration flake (the
directory of `panel.flakeLock`) and keeps the other settings in that file.
`REBUILD TO APPLY` runs `pkexec sketch-vpn rebuild`, which switches to
`<flake>#<hostName>` from `/etc/sketch/vpn.json`; polkit asks for an
administrator password for it, also for `controlUsers`.

## Backups

`nixosModules.default` includes `services.sketch-backup`, which turns a set of
named targets into restic jobs (`restic-backups-<name>.service` and timer).
Each target is any repository restic can reach, directly or through rclone, so
one machine can back up to several accounts at once:

```nix
services.sketch-backup.targets = {
  # ZFS datasets, read through a snapshot taken for the run.
  proton = {
    preset = "proton-drive";
    repository = "rclone:protondrive:backups/restic/${config.networking.hostName}";
    passwordFile = "/var/lib/secrets/restic-password";
    rcloneConfigFile = "/var/lib/secrets/rclone.conf";
    zfsDatasets = [ { name = "rpool/home"; mountpoint = "/home"; } ];
    schedule = "Mon,Thu *-*-* 03:00:00";
  };
  # Plain paths to an SFTP server.
  nas = {
    repository = "sftp:backup@nas.lan:/srv/restic/${config.networking.hostName}";
    passwordFile = "/var/lib/secrets/restic-password";
    paths = [ "/home" "/etc" ];
  };
  # S3-compatible storage; credentials come from the environment file.
  s3 = {
    repository = "s3:https://s3.example.com/bucket/host";
    passwordFile = "/var/lib/secrets/restic-password";
    environmentFile = "/var/lib/secrets/s3.env";
    paths = [ "/home" ];
  };
};
```

Every target gets retention (`keep`), a sampled `restic check`, retries capped
at three runs per six hours, and, for rclone repositories, a watchdog that
restarts a run whose network traffic has stalled for 15 minutes. Presets hold
cloud-drive quirks for rclone remotes: `google-drive`, `onedrive`, `dropbox`
and `proton-drive` set larger packs, upload chunk sizes and request pacing
(and, for Proton Drive, the draft-replace option); the panel shows the
provider by name. Create the rclone remote once with `rclone config` and point
`rcloneConfigFile` at that `rclone.conf`; keep it writable, since rclone
refreshes OAuth tokens in it. The module writes `/etc/sketch/backup.json` (names, remote labels and
sources, no URLs or secrets) for the Backup sheet. `nixosModules.backup`
provides the backup options alone.

## Standalone Nix Flake

Build and inspect:

```sh
nix build .#default
./result/bin/sketchctl doctor
./result/bin/sketchctl gui --minimized
./result/bin/sketchctl start --minutes 15
./result/bin/sketchctl start --nested --label agent-1
./result/bin/sketchctl nested exec --id nested-1 -- chromium
./result/bin/sketchctl status
```

Register with coding agents (`~/.claude.json`, `~/.codex/config.toml`, `~/.pi/agent/mcp.json`, and `~/.gemini/config/mcp_config.json`):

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

The package contains the programs and data that the panel starts: `niri` and
`xwayland-satellite` for nested workspaces, `dbus-daemon`, the AT-SPI programs,
the PipeWire tools, FFmpeg, `edge-tts`, and the default speech-to-text model
(about 670 MB; `package.override { sttModel = null; }` leaves it out).

A nested workspace uses the `niri` of `programs.niri` when that is enabled. If
your `niri` is not the one of nixpkgs, set the `xwayland-satellite` that agrees
with it:

```nix
{
  services.sketch-control-panel.nested.xwaylandSatellite = pkgs.xwayland-satellite-unstable;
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
