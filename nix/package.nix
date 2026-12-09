# Packages and workspace checks built with nixpkgs' rustPlatform.
{
  lib,
  rustPlatform,
  pkg-config,
  makeWrapper,
  installShellFiles,
  clippy,
  cacert,
  libxkbcommon,
  wayland,
  vulkan-loader,
  libGL,
  hwdata,
  python3Packages,
  ffmpeg-headless,
  pipewire,
  util-linux,
  dosfstools,
  e2fsprogs,
  rclone,
  curl,
  wrapGAppsHook4,
  gtk4,
  webkitgtk_6_0,
  glib-networking,
}:

let
  workspace = lib.importTOML ../Cargo.toml;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };

  runtimeTools = [
    python3Packages.edge-tts
    ffmpeg-headless
    pipewire
    # Backup sheet: cloud sign-in and remote checks.
    rclone
    curl
  ];

  # Loaded with dlopen by winit / wgpu at run time.
  runtimeLibs = [
    wayland
    libxkbcommon
    vulkan-loader
    libGL
  ];

  common = {
    inherit src;
    inherit (workspace.workspace.package) version;
    cargoLock.lockFile = ../Cargo.lock;
    nativeBuildInputs = [
      pkg-config
    ];
    buildInputs = [
      libxkbcommon
      wayland
      # sketch-signin
      gtk4
      webkitgtk_6_0
    ];
    doCheck = false;
    meta = {
      homepage = workspace.workspace.package.repository;
      license = with lib.licenses; [
        asl20
        mit
      ];
      platforms = lib.platforms.linux;
    };
  };

  sketch-control-panel = rustPlatform.buildRustPackage (
    common
    // {
      pname = "sketch-control-panel";
      cargoBuildFlags = [
        "-p"
        "sketch-cli"
        "-p"
        "sketch-panel"
        "-p"
        "sketch-signin"
      ];
      nativeBuildInputs = common.nativeBuildInputs ++ [
        makeWrapper
        installShellFiles
        wrapGAppsHook4
      ];
      # HTTPS in the sign-in window.
      buildInputs = common.buildInputs ++ [ glib-networking ];
      # Only sketch-signin is a GTK program; it is wrapped below.
      dontWrapGApps = true;

      env = {
        SKETCH_COMPILED_EDGE_TTS = "${python3Packages.edge-tts}/bin/edge-tts";
        SKETCH_COMPILED_FFMPEG = "${ffmpeg-headless}/bin/ffmpeg";
        SKETCH_COMPILED_PW_PLAY = "${pipewire}/bin/pw-play";
        SKETCH_PCI_IDS = "${hwdata}/share/hwdata/pci.ids";
        # sketch-backup-helper runs under pkexec with a minimal PATH.
        SKETCH_TOOL_UTIL_LINUX = "${lib.getBin util-linux}";
        SKETCH_TOOL_DOSFSTOOLS = "${lib.getBin dosfstools}";
        SKETCH_TOOL_E2FSPROGS = "${lib.getBin e2fsprogs}";
      };

      postInstall = ''
        installShellCompletion --cmd sketchctl \
          --bash <($out/bin/sketchctl completions bash) \
          --fish <($out/bin/sketchctl completions fish) \
          --zsh <($out/bin/sketchctl completions zsh)


        install -Dm644 ${../crates/sketch-panel/assets/sketch-control-panel.svg} \
          $out/share/icons/hicolor/scalable/apps/sketch-control-panel.svg

        mkdir -p $out/share/applications
        cat > $out/share/applications/sketch-control-panel.desktop <<EOF
        [Desktop Entry]
        Type=Application
        Name=Sketch Control Panel
        Comment=Permission-gated computer use, AT-SPI inspection, virtual camera, and neural voice over MCP
        Exec=sketch-control-panel
        Icon=sketch-control-panel
        Terminal=false
        Categories=Utility;AudioVideo;Development;
        StartupWMClass=sketch-control-panel
        EOF
      '';

      postFixup = ''
        wrapProgram "$out/bin/sketch-control-panel" \
          --prefix PATH : "${lib.makeBinPath runtimeTools}" \
          --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}"
        wrapProgram "$out/bin/sketch-signin" \
          "''${gappsWrapperArgs[@]}" \
          --prefix PATH : "${lib.makeBinPath [ rclone ]}"
      '';

      meta = common.meta // {
        description = "Permission-gated Wayland computer use, AT-SPI inspection, virtual camera, and neural voice for niri over MCP";
        mainProgram = "sketchctl";
      };
    }
  );

  cargoCheck =
    name: tools: command:
    rustPlatform.buildRustPackage (
      common
      // {
        pname = "sketch-control-panel-${name}";
        nativeBuildInputs = common.nativeBuildInputs ++ tools;
        auditable = false;
        buildPhase = ''
          runHook preBuild
          ${command}
          runHook postBuild
        '';
        installPhase = "touch $out";
      }
    );
in
{
  inherit sketch-control-panel;
  checks = {
    clippy = cargoCheck "clippy" [ clippy ] ''
      cargo clippy --offline --workspace --all-targets -- -D warnings
    '';
    tests = cargoCheck "tests" [ cacert ] ''
      cargo test --offline --workspace
    '';
  };
}
