# Off-site backups for Sketch Linux: any number of restic targets, each one a
# repository restic can reach directly (S3, B2, SFTP, REST server, local disk)
# or through rclone (Proton Drive, Google Drive, OneDrive, Dropbox, WebDAV, …).
#
# Every target becomes `restic-backups-<name>.service` + `.timer` (from
# nixpkgs' services.restic), so `systemctl start restic-backups-<name>` runs it
# now and `restic-<name>` is a wrapper with its repository and secrets preset.
# The Sketch Control Panel reads /etc/sketch/backup.json to draw each target.
#
# With `zfsDatasets`, restic reads a frozen view: a fresh @restic snapshot is
# taken before the run and destroyed afterwards (also after a failure), so a
# backup never mixes files from different moments.
#
# Example:
#
#   services.sketch-backup.targets.proton = {
#     preset = "proton-drive";
#     repository = "rclone:protondrive:backups/restic/${config.networking.hostName}";
#     passwordFile = "/var/lib/secrets/restic-password";
#     rcloneConfigFile = "/var/lib/secrets/rclone.conf";
#     zfsDatasets = [ { name = "rpool/home"; mountpoint = "/home"; } ];
#   };
#   services.sketch-backup.targets.nas = {
#     repository = "sftp:backup@nas.lan:/srv/restic/${config.networking.hostName}";
#     passwordFile = "/var/lib/secrets/restic-password";
#     paths = [ "/home" "/etc" ];
#     schedule = "daily";
#   };
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib)
    concatMapStrings
    filterAttrs
    mapAttrs
    mapAttrs'
    mapAttrsToList
    mkIf
    mkMerge
    mkOption
    nameValuePair
    optionalAttrs
    optionalString
    types
    ;

  cfg = config.services.sketch-backup;
  enabled = filterAttrs (_: t: t.enable) cfg.targets;
  zfs = lib.getExe' config.boot.zfs.package "zfs";
  # Snapshot mounts happen in the host's mount namespace so every process of
  # the unit (which has PrivateTmp) sees them.
  hostMount = "${pkgs.util-linux}/bin/nsenter -t 1 -m --";

  # Remote quirks worth encoding once.
  # Remote quirks worth encoding once. `label` is what the panel shows.
  # Larger packs (64 MiB) mean fewer objects, i.e. fewer calls to APIs that
  # rate-limit per request. rclone options become RCLONE_* variables.
  bigPacks = {
    backupArgs = [ "--pack-size 64" ];
    pruneArgs = [
      "--max-unused 25%%"
      "--pack-size 64"
    ];
  };
  presets = {
    generic = {
      label = null;
      backupArgs = [ ];
      pruneArgs = [ ];
      rcloneOptions = { };
    };
    google-drive = bigPacks // {
      label = "Google Drive";
      rcloneOptions = {
        drive-chunk-size = "64M"; # fewer requests per pack
        tpslimit = "10"; # stay under the per-user query quota
      };
    };
    onedrive = bigPacks // {
      label = "OneDrive";
      rcloneOptions = {
        onedrive-chunk-size = "40M"; # must be a multiple of 320 KiB
        tpslimit = "10";
      };
    };
    dropbox = bigPacks // {
      label = "Dropbox";
      rcloneOptions = {
        dropbox-chunk-size = "48M";
        tpslimit = "12"; # Dropbox's documented sustainable rate
      };
    };
    proton-drive = {
      label = "Proton Drive";
      # Fewer, larger objects: fewer calls to a slow, rate-limited API.
      backupArgs = [ "--pack-size 64" ];
      pruneArgs = [
        "--max-unused 25%%"
        "--pack-size 64"
      ];
      # An upload cut off mid-flight leaves a draft that makes the retry fail
      # with a name conflict.
      rcloneOptions.protondrive-replace-existing-draft = true;
    };
  };

  # A short label for the panel; never the full repository URL.
  remoteLabel =
    repo:
    let
      parts = lib.splitString ":" repo;
    in
    if lib.hasPrefix "/" repo then
      "local disk"
    else if builtins.head parts == "rclone" && builtins.length parts > 1 then
      builtins.elemAt parts 1
    else
      builtins.head parts;

  datasetType = types.submodule {
    options = {
      name = mkOption {
        type = types.str;
        example = "rpool/home";
        description = "ZFS dataset to snapshot.";
      };
      mountpoint = mkOption {
        type = types.str;
        example = "/home";
        description = "Where the dataset is mounted.";
      };
    };
  };

  targetType = types.submodule (
    { config, ... }:
    {
      options = {
        enable = mkOption {
          type = types.bool;
          default = true;
          description = "Whether to back up to this target.";
        };

        repository = mkOption {
          type = types.str;
          example = "rclone:gdrive:backups/restic/myhost";
          description = ''
            restic repository: `rclone:<remote>:<path>`, `s3:…`, `b2:…`,
            `sftp:…`, `rest:…`, or a local path.
          '';
        };

        preset = mkOption {
          type = types.enum (builtins.attrNames presets);
          default = "generic";
          description = ''
            Remote-specific tuning for rclone cloud drives: `google-drive`,
            `onedrive`, `dropbox`, `proton-drive`. Anything else (S3, B2,
            SFTP, REST, local disks, other rclone remotes) uses `generic`.
          '';
        };

        passwordFile = mkOption {
          type = types.str;
          description = "File holding the repository password. Keep a copy outside the backup.";
        };

        rcloneConfigFile = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "rclone.conf for `rclone:` repositories. rclone may rewrite tokens in it, so keep it writable.";
        };

        environmentFile = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "Environment file with credentials, such as `AWS_ACCESS_KEY_ID` for S3 or `B2_ACCOUNT_KEY`.";
        };

        zfsDatasets = mkOption {
          type = types.listOf datasetType;
          default = [ ];
          description = "ZFS datasets to back up through a frozen snapshot. Leave empty to back up `paths` live.";
        };

        mountSnapshots = mkOption {
          type = types.bool;
          default = false;
          description = ''
            Mount the snapshots under /run/restic-snapshot/<target> instead of
            reading `.zfs/snapshot`. Use where the `.zfs` automount fails.
          '';
        };

        paths = mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [
            "/home"
            "/etc"
          ];
          description = "Paths to back up as they are (added to the snapshot paths, if any).";
        };

        exclude = mkOption {
          type = types.listOf types.str;
          default = [
            ".cache"
            ".local/share/Trash"
            ".local/share/Steam"
            ".local/share/containers"
            ".cargo/registry"
            ".cargo/git"
            ".rustup"
            "node_modules"
          ];
          description = "Exclude patterns; patterns without a leading `/` match under every directory.";
        };

        schedule = mkOption {
          type = types.str;
          default = "daily";
          example = "Mon,Thu *-*-* 03:00:00";
          description = "systemd `OnCalendar` expression.";
        };

        keep = mkOption {
          type = types.listOf types.str;
          default = [
            "--keep-within 14d"
            "--keep-weekly 8"
            "--keep-monthly 6"
          ];
          description = "`restic forget` retention flags applied after each run.";
        };

        checkSubset = mkOption {
          type = types.nullOr types.str;
          default = "2%";
          description = "Share of pack data `restic check` reads back after each run; null skips the check.";
        };

        compression = mkOption {
          type = types.enum [
            "auto"
            "max"
            "off"
          ];
          default = "auto";
          description = "restic compression; `max` trades CPU for upload bandwidth.";
        };

        watchdog = mkOption {
          type = types.bool;
          default = lib.hasPrefix "rclone:" config.repository;
          defaultText = lib.literalExpression ''repository starts with "rclone:"'';
          description = "Restart the run when it has moved no network traffic for 15 minutes.";
        };

        serviceConfig = mkOption {
          type = types.attrsOf types.anything;
          default = { };
          example = {
            CPUQuota = "200%";
          };
          description = "Extra systemd service settings for this target.";
        };
      };
    }
  );

  snapshotPath =
    name: t: d:
    if t.mountSnapshots then
      "/run/restic-snapshot/${name}${d.mountpoint}"
    else
      "${d.mountpoint}/.zfs/snapshot/restic";

  watchdogScript = unit: ''
    state=/run/${unit}-watchdog
    mkdir -p "$state"
    if [ "$(systemctl show ${unit} -p SubState --value)" != "start" ]; then
      rm -f "$state/last" "$state/strikes"; exit 0
    fi
    inv=$(systemctl show ${unit} -p InvocationID --value)
    in=$(systemctl show ${unit} -p IPIngressBytes --value)
    out=$(systemctl show ${unit} -p IPEgressBytes --value)
    cur="$inv $((in + out))"
    last=$(cat "$state/last" 2>/dev/null || true)
    strikes=$(cat "$state/strikes" 2>/dev/null || echo 0)
    if [ "$cur" = "$last" ]; then strikes=$((strikes + 1)); else strikes=0; fi
    echo "$cur" > "$state/last"; echo "$strikes" > "$state/strikes"
    if [ "$strikes" -ge 3 ]; then
      echo "no traffic for $((strikes * 5)) min; restarting ${unit}"
      rm -f "$state/last" "$state/strikes"
      systemctl restart --no-block ${unit}
    fi
  '';
in
{
  options.services.sketch-backup.targets = mkOption {
    type = types.attrsOf targetType;
    default = { };
    description = "Backup targets, by name. Each becomes `restic-backups-<name>.service`.";
  };

  config = mkIf (enabled != { }) {
    assertions = mapAttrsToList (name: t: {
      assertion = t.zfsDatasets != [ ] || t.paths != [ ];
      message = "services.sketch-backup.targets.${name}: set zfsDatasets or paths.";
    }) enabled;

    services.restic.backups = mapAttrs (
      name: t:
      let
        p = presets.${t.preset};
      in
      {
        inherit (t) repository passwordFile exclude;
        initialize = true;
        inhibitsSleep = true;
        progressFps = 1.0 / 30;
        paths = map (snapshotPath name t) t.zfsDatasets ++ t.paths;
        extraBackupArgs = [
          "--exclude-caches"
          "--compression ${t.compression}"
        ]
        ++ p.backupArgs;
        timerConfig = {
          OnCalendar = t.schedule;
          Persistent = true;
          RandomizedDelaySec = "30m";
        };
        pruneOpts = t.keep ++ p.pruneArgs;
        runCheck = t.checkSubset != null;
        checkOpts = lib.optional (t.checkSubset != null) "--read-data-subset=${
          lib.replaceStrings [ "%" ] [ "%%" ] t.checkSubset
        }";
        rcloneOptions = p.rcloneOptions;
      }
      // optionalAttrs (t.rcloneConfigFile != null) { inherit (t) rcloneConfigFile; }
      // optionalAttrs (t.environmentFile != null) { inherit (t) environmentFile; }
      // optionalAttrs (t.zfsDatasets != [ ]) {
        backupPrepareCommand = ''
          #!${pkgs.runtimeShell}
          set -eu
        ''
        + concatMapStrings (
          d:
          ''
            ${zfs} destroy ${d.name}@restic 2>/dev/null || true
            ${zfs} snapshot ${d.name}@restic
          ''
          + optionalString t.mountSnapshots ''
            ${hostMount} ${pkgs.coreutils}/bin/mkdir -p ${snapshotPath name t d}
            ${hostMount} ${pkgs.util-linux}/bin/mount -t zfs -o ro ${d.name}@restic ${snapshotPath name t d}
          ''
        ) t.zfsDatasets;
        backupCleanupCommand = ''
          #!${pkgs.runtimeShell}
        ''
        + concatMapStrings (d: ''
          ${optionalString t.mountSnapshots hostMount} ${pkgs.util-linux}/bin/umount ${snapshotPath name t d} 2>/dev/null || true
          for i in 1 2 3 4 5; do
            ${zfs} destroy ${d.name}@restic 2>/dev/null && break
            sleep 2
          done
        '') t.zfsDatasets;
      }
    ) enabled;

    systemd.services = mkMerge [
      (mapAttrs' (
        name: t:
        nameValuePair "restic-backups-${name}" {
          path = lib.optional (lib.hasPrefix "rclone:" t.repository) pkgs.rclone;
          # The start plus two retries per 6 h; then the unit stays failed until
          # the next timer, so a permanent error cannot loop all night.
          startLimitIntervalSec = 6 * 3600;
          startLimitBurst = 3;
          serviceConfig = {
            Restart = "on-failure";
            RestartSec = "15min";
            Nice = 10;
            IOSchedulingClass = "best-effort";
            IOSchedulingPriority = 7;
          }
          // t.serviceConfig;
        }
      ) enabled)
      (mapAttrs' (
        name: _:
        nameValuePair "restic-backups-${name}-watchdog" {
          description = "Restart restic-backups-${name} when its traffic stalls";
          serviceConfig.Type = "oneshot";
          path = [
            pkgs.systemd
            pkgs.coreutils
          ];
          script = watchdogScript "restic-backups-${name}";
        }
      ) (filterAttrs (_: t: t.watchdog) enabled))
    ];

    systemd.timers = mapAttrs' (
      name: _:
      nameValuePair "restic-backups-${name}-watchdog" {
        wantedBy = [ "timers.target" ];
        timerConfig = {
          OnBootSec = "5min";
          OnUnitActiveSec = "5min";
          AccuracySec = "30s";
        };
      }
    ) (filterAttrs (_: t: t.watchdog) enabled);

    # What the control panel needs to draw each target; no secrets, no URLs.
    environment.etc."sketch/backup.json".text = builtins.toJSON {
      targets = mapAttrsToList (name: t: {
        inherit name;
        inherit (t) preset schedule keep;
        unit = "restic-backups-${name}.service";
        remote =
          if presets.${t.preset}.label != null then presets.${t.preset}.label else remoteLabel t.repository;
        source = if t.zfsDatasets != [ ] then "zfs" else "paths";
        mountpoints = map (d: d.mountpoint) t.zfsDatasets ++ t.paths;
      }) enabled;
    };
  };
}
