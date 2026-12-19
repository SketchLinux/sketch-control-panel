# Packages and workspace checks built with nixpkgs' rustPlatform.
{
  lib,
  callPackage,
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
  python3,
  python3Packages,
  ffmpeg-headless,
  pipewire,
  dbus,
  at-spi2-core,
  systemd,
  # Nested workspaces. The workspace uses the `niri` of the session when there
  # is one; these copies make the package complete without it.
  niri,
  xwayland-satellite,
  # Files of the default speech-to-text model; `null` leaves them out, and
  # `onnx-asr` then downloads the model at the first use.
  sttModel ? callPackage ./stt-model.nix { },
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

  sttPython = python3.withPackages (ps: [
    ps.onnx-asr
    ps.huggingface-hub
  ]);

  runtimeTools = [
    python3Packages.edge-tts
    sttPython
    ffmpeg-headless
    pipewire
    dbus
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
        SKETCH_COMPILED_STT_PYTHON = "${sttPython}/bin/python3";
        SKETCH_COMPILED_FFMPEG = "${ffmpeg-headless}/bin/ffmpeg";
        SKETCH_COMPILED_PW_PLAY = "${pipewire}/bin/pw-play";
        SKETCH_COMPILED_PW_RECORD = "${pipewire}/bin/pw-record";
        SKETCH_COMPILED_CURL = "${curl}/bin/curl";
        SKETCH_COMPILED_DBUS_DAEMON = "${dbus}/bin/dbus-daemon";
        SKETCH_COMPILED_BUSCTL = "${systemd}/bin/busctl";
        SKETCH_COMPILED_NIRI = "${niri}/bin/niri";
        SKETCH_COMPILED_XWAYLAND_SATELLITE = "${xwayland-satellite}/bin/xwayland-satellite";
        SKETCH_COMPILED_ATSPI_LAUNCHER = "${at-spi2-core}/libexec/at-spi-bus-launcher";
        SKETCH_COMPILED_ATSPI_REGISTRYD = "${at-spi2-core}/libexec/at-spi2-registryd";
        SKETCH_PCI_IDS = "${hwdata}/share/hwdata/pci.ids";
        # sketch-backup-helper runs under pkexec with a minimal PATH.
        SKETCH_TOOL_UTIL_LINUX = "${lib.getBin util-linux}";
        SKETCH_TOOL_DOSFSTOOLS = "${lib.getBin dosfstools}";
        SKETCH_TOOL_E2FSPROGS = "${lib.getBin e2fsprogs}";
      }
      // lib.optionalAttrs (sttModel != null) {
        SKETCH_COMPILED_ONNX_ASR_MODEL_DIR = "${sttModel}";
      };

      passthru = { inherit sttModel; };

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
        # The two SKETCH_WRAPPER_* variables record what is added here for the
        # panel itself, so that programs in a nested workspace do not get it.
        wrapProgram "$out/bin/sketch-control-panel" \
          --prefix PATH : "${lib.makeBinPath runtimeTools}" \
          --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}" \
          --set SKETCH_WRAPPER_PATH "${lib.makeBinPath runtimeTools}" \
          --set SKETCH_WRAPPER_LD_LIBRARY_PATH "${lib.makeLibraryPath runtimeLibs}"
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
