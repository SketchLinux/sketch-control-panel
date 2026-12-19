# Home Manager module for sketch-control-panel. `self` is this flake.
self:
{
  config,
  lib,
  pkgs,
  options,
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

  niriLayerRule = {
    matches = [ { namespace = "^sketch-control-panel-overlay$"; } ];
    block-out-from = "screencast";
  };

  hasNiriFlakeSettings =
    options ? programs && options.programs ? niri && options.programs.niri ? settings;
in
{
  options.services.sketch-control-panel = {
    enable = mkEnableOption "Sketch Control Panel desktop daemon and layer-shell pill";

    package = mkOption {
      type = types.package;
      default = flakePackages.default;
      defaultText = literalExpression "sketch-control-panel.packages.\${system}.default";
      description = "Package providing `sketchctl`, `sketch-control-panel`, and `sketch-control-panel`.";
    };

    autostart = mkOption {
      type = types.bool;
      default = true;
      description = "Start `sketch-control-panel --minimized` in the graphical session.";
    };

    configureNiriLayerRules = mkOption {
      type = types.bool;
      default = true;
      description = "Append screencast-exclusion `layer-rules` for `sketch-control-panel-overlay` when `niri-flake` is active.";
    };

    nested = {
      niri = mkOption {
        type = types.nullOr types.package;
        default = null;
        defaultText = literalExpression "null";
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

    mcp = {
      enable = mkEnableOption "automatic registration of `sketch-control-panel` with coding agents at login";

      client = mkOption {
        type = types.enum [
          "claude"
          "codex"
          "pi"
          "antigravity"
          "all"
        ];
        default = "all";
        description = "Coding agents to register the MCP server with.";
      };
    };

    niriLayerRule = mkOption {
      type = types.attrs;
      default = niriLayerRule;
      readOnly = true;
      description = "Exported `niri-flake` `layer-rules` entry for `sketch-control-panel-overlay`.";
    };
  };

  config = mkMerge (
    [
      (mkIf cfg.enable {
        home.packages = [ cfg.package ];
      })

      (mkIf (cfg.enable && cfg.autostart) {
        systemd.user.services.sketch-control-panel = {
          Unit = {
            Description = "Sketch Control Panel control daemon and layer-shell pill";
            PartOf = [ "graphical-session.target" ];
            After = [
              "graphical-session.target"
              "pipewire.service"
            ];
          };
          Service = {
            ExecStart = "${cfg.package}/bin/sketch-control-panel --minimized";
            Restart = "on-failure";
            RestartSec = 2;
            Environment =
              lib.optional (cfg.nested.niri != null) "SKETCH_NIRI_BIN=${cfg.nested.niri}/bin/niri"
              ++ lib.optional (
                cfg.nested.xwaylandSatellite != null
              ) "SKETCH_XWAYLAND_SATELLITE_BIN=${cfg.nested.xwaylandSatellite}/bin/xwayland-satellite";
          };
          Install = {
            WantedBy = [ "graphical-session.target" ];
          };
        };
      })

      (mkIf (cfg.enable && cfg.mcp.enable) {
        systemd.user.services.sketch-control-panel-mcp-install = {
          Unit = {
            Description = "Register sketch-control-panel MCP server with coding agents";
          };
          Service = {
            Type = "oneshot";
            ExecStart = "${cfg.package}/bin/sketchctl mcp install --client ${cfg.mcp.client} --command ${cfg.package}/bin/sketchctl";
          };
          Install = {
            WantedBy = [ "default.target" ];
          };
        };
      })
    ]
    ++ lib.optional hasNiriFlakeSettings (
      mkIf (cfg.enable && cfg.configureNiriLayerRules) {
        programs.niri.settings.layer-rules = [ niriLayerRule ];
      }
    )
  );
}
