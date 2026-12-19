# NixOS module for sketch-control-panel. `self` is this flake.
self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  inherit (lib)
    literalExpression
    mkEnableOption
    mkIf
    mkMerge
    mkOption
    types
    ;

  cfg = config.services.sketch-control-panel;
  flakePackages = self.packages.${pkgs.stdenv.hostPlatform.system};

  mcpInstall = pkgs.writeShellScript "sketch-control-panel-mcp-install" ''
    PATH="/run/wrappers/bin:/etc/profiles/per-user/$USER/bin:$HOME/.nix-profile/bin:/run/current-system/sw/bin:$PATH"
    shell=$(${pkgs.getent}/bin/getent passwd "$USER" | cut -d: -f7)
    if [ -n "$shell" ] && login_path=$("$shell" -l -c 'printf %s "$PATH"' 2>/dev/null); then
      PATH="$login_path:$PATH"
    fi
    exec ${cfg.package}/bin/sketchctl mcp install --client ${cfg.mcp.client} \
      --command /run/current-system/sw/bin/sketchctl
  '';

  recommendedNiriLayerRuleKdl = ''
    // Hide the top-centered layer-shell control pill from screencasts and
    // screen captures while keeping it visible to the local operator.
    layer-rule {
        match namespace="^sketch-control-panel-overlay$"
        block-out-from "screencast"
        shadow { off; }
    }
  '';

  # Lets the listed users use the control panel's system controls without a
  # password prompt, from an active local session only.
  panelPolkitRule = ''
    polkit.addRule(function (action, subject) {
      var users = ${builtins.toJSON cfg.panel.controlUsers};
      if (users.indexOf(subject.user) < 0 || !subject.local || !subject.active) {
        return polkit.Result.NOT_HANDLED;
      }
      if (action.id == "org.scx.loader.manage-schedulers") {
        return polkit.Result.YES;
      }
      if (action.id == "net.hadess.PowerProfiles.switch-profile" ||
          action.id == "org.freedesktop.UPower.PowerProfiles.switch-profile") {
        return polkit.Result.YES;
      }
      if (action.id == "org.freedesktop.policykit.exec" &&
          action.lookup("program") == "${cfg.package}/bin/sketch-power") {
        return polkit.Result.YES;
      }
      // Backup secrets, backup disks and the USB key stick
      // ask for the password once, then not again for five minutes.
      if (action.id == "org.freedesktop.policykit.exec" &&
          action.lookup("program") == "${cfg.package}/bin/sketch-backup-helper") {
        return polkit.Result.AUTH_ADMIN_KEEP;
      }
      if (action.id == "org.freedesktop.systemd1.manage-units" &&
          action.lookup("verb") == "start" &&
          /^restic-backups-[A-Za-z0-9_.-]+\.service$/.test(action.lookup("unit") || "")) {
        return polkit.Result.YES;
      }
      return polkit.Result.NOT_HANDLED;
    });
  '';

  # The configuration flake the NixOS sheet and `sketch-vpn rebuild` use.
  configFlake = if cfg.panel.flakeLock != null then dirOf cfg.panel.flakeLock else "/etc/nixos";

  recommendedNiriLayerRule = {
    matches = [ { namespace = "^sketch-control-panel-overlay$"; } ];
    block-out-from = "screencast";
  };
in
{
  imports = [ ./backup.nix ];

  options.services.sketch-control-panel = {
    enable = mkEnableOption "sketch-control-panel daemon, control center, voice queue, and computer-use guard";

    package = mkOption {
      type = types.package;
      default = flakePackages.default;
      defaultText = literalExpression "sketch-control-panel.packages.\${system}.default";
      description = "Package providing `sketchctl`, `sketch-control-panel`, and `sketch-control-panel`.";
    };

    autostart = mkOption {
      type = types.bool;
      default = true;
      description = "Start `sketch-control-panel --minimized` automatically in graphical user sessions.";
    };

    atspi = {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = "Enable `at-spi2-core` (`org.a11y.Bus`) and Qt/GTK accessibility bridges for `niri` sessions.";
      };

      apparmor = mkOption {
        type = types.bool;
        default = true;
        description = "Extend AppArmor accessibility rules to allow AT-SPI2 P2P stream sockets when AppArmor is active.";
      };
    };

    virtualCamera = {
      enable = mkEnableOption "the v4l2loopback virtual camera device for sketch-control-panel";

      videoNr = mkOption {
        type = types.ints.unsigned;
        default = 10;
        description = "Kernel `/dev/videoN` index reserved for the virtual camera.";
      };

      cardLabel = mkOption {
        type = types.str;
        default = "Sketch Control Panel Camera";
        description = "V4L2 card name shown to browsers and video apps.";
      };

      addMcpUsersToVideoGroup = mkOption {
        type = types.bool;
        default = true;
        description = "Add `services.sketch-control-panel.mcp.users` to the `video` group.";
      };
    };

    mcp = {
      users = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "alice" ];
        description = "Users for whom `sketchctl mcp install` runs at login.";
      };

      client = mkOption {
        type = types.enum [
          "claude"
          "codex"
          "pi"
          "antigravity"
          "all"
        ];
        default = "all";
        description = "Coding agents to register the `sketch-control-panel` MCP server with.";
      };
    };

    nested = {
      niri = mkOption {
        type = types.nullOr types.package;
        default = if config.programs.niri.enable or false then config.programs.niri.package else null;
        defaultText = lib.literalMD "`programs.niri.package` when `programs.niri` is enabled, else `null`";
        description = ''
          The `niri` that runs a nested workspace. With `null`, the panel uses
          the `niri` of the session `PATH`, then the one in its package.
        '';
      };

      xwaylandSatellite = mkOption {
        type = types.nullOr types.package;
        default = null;
        example = literalExpression "pkgs.xwayland-satellite";
        description = ''
          The `xwayland-satellite` that gives X11 programs a display in a
          nested workspace. Set it to the one that agrees with `nested.niri`.
          With `null`, the panel uses the one of the session `PATH`, then the
          one in its package.
        '';
      };
    };

    panel = {
      controlUsers = mkOption {
        type = types.listOf types.str;
        default = cfg.mcp.users;
        defaultText = literalExpression "config.services.sketch-control-panel.mcp.users";
        description = ''
          Users who may use the control panel's system controls without a
          password: switching the sched_ext scheduler, setting the power
          profile, writing cpufreq settings through `sketch-power`, and starting
          `restic-backups-*.service`. Applies only to active local sessions.
          Other users still get a polkit prompt. `sketch-backup-helper`
          (backup secrets, backup disks, the USB key stick) always
          asks for the password, then keeps the answer for five minutes.
        '';
      };

      flakeLock = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "/srv/nixos-config/flake.lock";
        description = ''
          flake.lock the NixOS sheet reads input ages from (default `/etc/nixos/flake.lock`).
          Its directory is the configuration flake: the VPN sheet writes the kill
          switch into `hosts/<hostName>/panel.nix` there, and `sketch-vpn rebuild`
          switches to `<flake>#<hostName>`.
        '';
      };
    };

    niri = {
      layerRuleKdl = mkOption {
        type = types.str;
        default = recommendedNiriLayerRuleKdl;
        readOnly = true;
        description = "Recommended KDL `layer-rule` snippet for `niri` with `block-out-from \"screencast\"`.";
      };

      layerRuleSetting = mkOption {
        type = types.attrs;
        default = recommendedNiriLayerRule;
        readOnly = true;
        description = "Recommended `niri-flake` `programs.niri.settings.layer-rules` entry.";
      };
    };
  };

  config = mkMerge [
    (mkIf (cfg.enable || cfg.mcp.users != [ ]) {
      environment.systemPackages = [ cfg.package ];
    })

    (mkIf (cfg.enable && cfg.atspi.enable) {
      services.gnome.at-spi2-core.enable = lib.mkDefault true;
      environment.sessionVariables = {
        QT_LINUX_ACCESSIBILITY_ALWAYS_ON = lib.mkDefault "1";
        ACCESSIBILITY_ENABLED = lib.mkDefault "1";
      };
    })

    (mkIf (cfg.enable && cfg.atspi.enable && cfg.atspi.apparmor && config.security.apparmor.enable) {
      security.apparmor.includes."abstractions/dbus-accessibility-strict.d/sketch-control-panel" = ''
        dbus (send, receive) bus=accessibility path=/org/a11y/atspi/** interface=org.a11y.atspi.*,
        dbus (send, receive) bus=accessibility path=/org/a11y/atspi/** interface=org.freedesktop.DBus.Properties,
        dbus (send, receive) bus=accessibility path=/org/a11y/atspi/** interface=org.freedesktop.DBus.Introspectable,
        unix (connect, receive, send, accept) type=stream peer=(addr="@/tmp/dbus-*"),
        unix (connect, receive, send, accept) type=stream peer=(addr="@/run/user/*/at-spi/*"),
        unix (connect, receive, send, accept) type=stream peer=(addr="@/run/user/*/sketch-control-panel/nested-*/at-spi/*"),
      '';
    })

    (mkIf (cfg.enable && cfg.autostart) {
      systemd.user.services.sketch-control-panel = {
        description = "Sketch Control Panel control daemon and layer-shell pill";
        wantedBy = [ "graphical-session.target" ];
        partOf = [ "graphical-session.target" ];
        after = [
          "graphical-session.target"
          "pipewire.service"
        ];
        environment =
          lib.optionalAttrs (cfg.panel.flakeLock != null) {
            SKETCH_FLAKE_LOCK = cfg.panel.flakeLock;
          }
          // lib.optionalAttrs (cfg.nested.niri != null) {
            SKETCH_NIRI_BIN = "${cfg.nested.niri}/bin/niri";
          }
          // lib.optionalAttrs (cfg.nested.xwaylandSatellite != null) {
            SKETCH_XWAYLAND_SATELLITE_BIN = "${cfg.nested.xwaylandSatellite}/bin/xwayland-satellite";
          };
        serviceConfig = {
          ExecStart = "${cfg.package}/bin/sketch-control-panel --minimized";
          Restart = "on-failure";
          RestartSec = 2;
        };
      };
    })

    (mkIf cfg.enable {
      # Read by the VPN sheet and by `sketch-vpn rebuild` (run as root through pkexec).
      environment.etc."sketch/vpn.json".text = builtins.toJSON {
        flake = configFlake;
        host = config.networking.hostName;
        killSwitch = lib.attrByPath [ "sketch" "vpn" "killSwitch" ] null config;
      };

      # Live WireGuard peer state (endpoint, last handshake, transfer counters)
      # for the VPN sheet, without keys. Started on the first connection.
      systemd.sockets.sketch-vpn-status = {
        description = "WireGuard peer state for the Sketch Control Panel";
        wantedBy = [ "sockets.target" ];
        socketConfig = {
          ListenStream = "/run/sketch-control-panel/wireguard.sock";
          SocketMode = "0666";
          DirectoryMode = "0755";
        };
      };
      systemd.services.sketch-vpn-status = {
        description = "WireGuard peer state for the Sketch Control Panel";
        path = [ pkgs.wireguard-tools ];
        serviceConfig = {
          ExecStart = "${cfg.package}/bin/sketch-vpn status";
          DynamicUser = true;
          AmbientCapabilities = [ "CAP_NET_ADMIN" ];
          CapabilityBoundingSet = [ "CAP_NET_ADMIN" ];
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateDevices = true;
          ProtectKernelModules = true;
          ProtectKernelLogs = true;
          ProtectControlGroups = true;
          ProtectClock = true;
          ProtectHostname = true;
          RestrictAddressFamilies = [
            "AF_UNIX"
            "AF_NETLINK"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          SystemCallArchitectures = "native";
        };
      };

      # What the Backup sheet needs to know about the host; no secrets.
      environment.etc."sketch/panel.json".text = builtins.toJSON {
        usbUnlock = config.sketch.storage.usbUnlock.enable or false;
      };
    })

    (mkIf (cfg.enable && cfg.panel.controlUsers != [ ]) {
      security.polkit.enable = true;
      security.polkit.extraConfig = panelPolkitRule;
    })

    (mkIf cfg.virtualCamera.enable {
      boot.extraModulePackages = [ config.boot.kernelPackages.v4l2loopback ];
      boot.kernelModules = [ "v4l2loopback" ];
      boot.extraModprobeConfig = ''
        options v4l2loopback devices=1 video_nr=${toString cfg.virtualCamera.videoNr} exclusive_caps=1 card_label="${cfg.virtualCamera.cardLabel}"
      '';
      users.groups.video.members = mkIf cfg.virtualCamera.addMcpUsersToVideoGroup cfg.mcp.users;
    })

    (mkIf (cfg.mcp.users != [ ]) {
      systemd.user.services.sketch-control-panel-mcp-install = {
        description = "Register the sketch-control-panel MCP server with coding agents";
        wantedBy = [ "default.target" ];
        unitConfig.ConditionUser = map (name: "|${name}") cfg.mcp.users;
        serviceConfig = {
          Type = "oneshot";
          ExecStart = mcpInstall;
        };
      };
    })
  ];
}
