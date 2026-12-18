{
  description = "Permission-gated Wayland screen capture, AT-SPI accessibility, input synthesis, virtual camera, and tuned neural voice for niri over MCP";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          built = pkgs.callPackage ./nix/package.nix { };
        in
        {
          inherit (built) sketch-control-panel;
          sketchctl = built.sketch-control-panel;
          default = built.sketch-control-panel;
          stt-model = built.sketch-control-panel.sttModel;
        }
      );

      apps = forAllSystems (
        pkgs:
        let
          pkg = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        in
        {
          default = {
            type = "app";
            program = "${pkg}/bin/sketchctl";
            meta.description = "Pure-Rust sketchctl CLI and stdio MCP server for sketch-control-panel";
          };
          gui = {
            type = "app";
            program = "${pkg}/bin/sketch-control-panel";
            meta.description = "iced control panel and layer-shell agent pill";
          };
        }
      );

      checks = forAllSystems (
        pkgs:
        let
          built = pkgs.callPackage ./nix/package.nix { };
        in
        built.checks
        // {
          package = built.sketch-control-panel;
          # Evaluates two backup targets (ZFS snapshot over rclone, plain paths
          # over SFTP) and renders their units and the panel manifest.
          backup-module =
            let
              sys = nixpkgs.lib.nixosSystem {
                inherit (pkgs.stdenv.hostPlatform) system;
                modules = [
                  ./nix/backup.nix
                  {
                    boot.isContainer = true;
                    system.stateVersion = nixpkgs.lib.trivial.release;
                    services.sketch-backup.targets = {
                      cloud = {
                        preset = "proton-drive";
                        repository = "rclone:protondrive:backups/restic/test";
                        passwordFile = "/run/secrets/restic";
                        rcloneConfigFile = "/run/secrets/rclone.conf";
                        zfsDatasets = [
                          {
                            name = "tank/home";
                            mountpoint = "/home";
                          }
                        ];
                      };
                      drive = {
                        preset = "google-drive";
                        repository = "rclone:gdrive:backups/restic/test";
                        passwordFile = "/run/secrets/restic";
                        rcloneConfigFile = "/run/secrets/rclone.conf";
                        zfsDatasets = [
                          {
                            name = "tank/data";
                            mountpoint = "/data";
                          }
                        ];
                      };
                      nas = {
                        repository = "sftp:backup@nas:/srv/restic/test";
                        passwordFile = "/run/secrets/restic";
                        paths = [ "/etc" ];
                      };
                    };
                  }
                ];
              };
              units = sys.config.systemd.units;
            in
            pkgs.writeText "sketch-backup-module" (
              builtins.concatStringsSep "\n" [
                units."restic-backups-cloud.service".text
                units."restic-backups-cloud-watchdog.timer".text
                units."restic-backups-nas.service".text
                units."restic-backups-drive.service".text
                sys.config.environment.etc."sketch/backup.json".text
              ]
            );
          fmt =
            pkgs.runCommand "sketchctl-fmt"
              {
                nativeBuildInputs = [ pkgs.rustfmt ];
              }
              ''
                cd ${./.}
                find crates -name '*.rs' -print0 | xargs -0 rustfmt --check --edition 2024
                touch $out
              '';
        }
      );

      devShells = forAllSystems (
        pkgs:
        let
          built = pkgs.callPackage ./nix/package.nix { };
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ built.sketch-control-panel ];
            packages = with pkgs; [
              rustc
              cargo
              clippy
              rustfmt
              rust-analyzer
              pkg-config
              python3Packages.edge-tts
              (python3.withPackages (ps: [
                ps.onnx-asr
                ps.huggingface-hub
              ]))
              ffmpeg-headless
              pipewire
              dbus
              wayland-utils
              libxkbcommon
            ];
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [
              pkgs.wayland
              pkgs.libxkbcommon
              pkgs.vulkan-loader
              pkgs.libGL
            ];
          };
        }
      );

      nixosModules = {
        sketch-control-panel = import ./nix/module.nix self;
        # Backup targets alone, for systems that do not run the panel.
        backup = ./nix/backup.nix;
        default = self.nixosModules.sketch-control-panel;
      };

      homeManagerModules = {
        sketch-control-panel = import ./nix/hm-module.nix self;
        default = self.homeManagerModules.sketch-control-panel;
      };
    };
}
