{ pkgs ? import <nixpkgs> { } }:

let
  inherit (pkgs) lib stdenv rustPlatform;

  version = "0.9.0";

  root = ../..;

  # Build from a strict allowlist of repository paths. Local databases, logs,
  # environment files, build output, and catalog templates must never enter
  # /nix/store (which is world-readable).
  allowedSource = lib.fileset.unions [
    (root + "/Cargo.toml")
    (root + "/Cargo.lock")
    (root + "/build.rs")
    (root + "/src")
    (root + "/i18n")
    (root + "/crates")
    (root + "/plugins")
    (lib.fileset.maybeMissing (root + "/assets"))
    (root + "/packaging/folderfox.desktop")
    (root + "/packaging/folderfox.appdata.xml")
    (root + "/packaging/folderfox.png")
    (root + "/packaging/folderfox.portal")
    (root + "/packaging/org.freedesktop.impl.portal.desktop.folderfox.service")
    (lib.fileset.maybeMissing (root + "/packaging/icons"))
  ];

  safeSource = lib.fileset.fromSource (lib.cleanSourceWith {
    src = root;
    filter = path: type:
      let base = baseNameOf (toString path);
      in lib.cleanSourceFilter path type
        && !(lib.elem base [
          "target"
          "graphify-out"
          "node_modules"
          ".dev.vars"
        ])
        && !(lib.hasPrefix ".env" base)
        && !(lib.hasSuffix ".db" base)
        && !(lib.hasInfix ".sqlite" base)
        && !(lib.hasSuffix ".log" base);
  });

  src = lib.fileset.toSource {
    root = root;
    fileset = lib.fileset.intersection safeSource allowedSource;
  };

  # Libraries GPUI loads at compile and run time on Linux.
  runtimeLibs = with pkgs; [
    fontconfig
    freetype
    libGL
    libxkbcommon
    stdenv.cc.cc.lib
    vulkan-loader
    wayland
    xorg.libX11
    xorg.libXcursor
    xorg.libXi
    xorg.libXrandr
    xorg.libxcb
  ];

  buildInputs = with pkgs; [
    fontconfig
    freetype
    libxkbcommon
    vulkan-headers
    vulkan-loader
    wayland
    xorg.libX11
    xorg.libXcursor
    xorg.libXi
    xorg.libXrandr
    xorg.libxcb
  ];

  nativeBuildInputs = with pkgs; [
    makeWrapper
    pkg-config
  ];

  # Main workspace: folderfox and folderfox-look.
  folderfox = rustPlatform.buildRustPackage {
    pname = "folderfox";
    inherit version src buildInputs nativeBuildInputs;

    cargoLock = {
      lockFile = ../../Cargo.lock;
      # Cargo.lock pins git dependencies by revision; let fetchGit resolve
      # them without maintaining per-crate outputHashes here.
      allowBuiltinFetchGit = true;
    };
    cargoBuildFlags = [ "-p" "folderfox" ];

    # UI and integration tests need a display/session; the CI workflows test
    # the source, while this derivation only packages the release binaries.
    doCheck = false;

    postInstall = ''
      install -Dm644 packaging/folderfox.desktop \
        $out/share/applications/io.github.kitsuneorg.FolderFox.desktop
      install -Dm644 packaging/folderfox.png \
        $out/share/icons/hicolor/256x256/apps/folderfox.png
      install -Dm644 packaging/folderfox.png \
        $out/share/icons/hicolor/256x256/apps/io.github.kitsuneorg.FolderFox.png
      install -Dm644 packaging/folderfox.appdata.xml \
        $out/share/metainfo/io.github.kitsuneorg.FolderFox.appdata.xml
      install -Dm644 packaging/folderfox.portal \
        $out/share/xdg-desktop-portal/portals/folderfox.portal
      install -Dm644 packaging/org.freedesktop.impl.portal.desktop.folderfox.service \
        $out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.folderfox.service
    '';

    meta = {
      description = "Fast native file manager for Windows and Linux";
      homepage = "https://github.com/kitsuneorg/folderfox";
      license = lib.licenses.mit;
      platforms = lib.platforms.linux;
    };
  };

  # Isolated preview worker is a standalone Cargo workspace with its own lockfile.
  folderfox-preview-worker = rustPlatform.buildRustPackage {
    pname = "folderfox-preview-worker";
    inherit version src buildInputs nativeBuildInputs;

    cargoRoot = "crates/folderfox-preview-worker";
    cargoLock = {
      lockFile = ../../crates/folderfox-preview-worker/Cargo.lock;
      allowBuiltinFetchGit = true;
    };
    doCheck = false;

    meta = {
      description = "Isolated out-of-process preview worker for FolderFox";
      homepage = "https://github.com/kitsuneorg/folderfox";
      license = lib.licenses.mit;
      platforms = lib.platforms.linux;
    };
  };
in
stdenv.mkDerivation {
  pname = "folderfox";
  inherit version;

  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;

  nativeBuildInputs = [ pkgs.makeWrapper ];

  installPhase = ''
    runHook preInstall

    mkdir -p $out/bin $out/libexec/folderfox $out/share
    cp -r ${folderfox}/share/. $out/share/
    chmod -R u+w $out/share

    # Point the installed launchers at the final wrapped binary in $out/bin
    # (with LD_LIBRARY_PATH and sibling folderfox-preview-worker).
    substituteInPlace $out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.folderfox.service \
      --replace-fail 'Exec=/usr/bin/folderfox --portal' "Exec=$out/bin/folderfox --portal"
    substituteInPlace $out/share/applications/io.github.kitsuneorg.FolderFox.desktop \
      --replace-fail 'Exec=folderfox %F' "Exec=$out/bin/folderfox %F"

    # Keep the real unwrapped binaries together so trusted_worker_path() can
    # resolve folderfox-preview-worker as a trusted sibling of folderfox via
    # std::env::current_exe(). Copy files rather than symlinking across
    # separate store-path derivations.
    install -Dm755 ${folderfox}/bin/folderfox $out/libexec/folderfox/folderfox
    install -Dm755 ${folderfox}/bin/folderfox-look $out/libexec/folderfox/folderfox-look
    install -Dm755 ${folderfox-preview-worker}/bin/folderfox-preview-worker \
      $out/libexec/folderfox/folderfox-preview-worker

    # Wrap the binaries with the GPUI runtime library path (Vulkan, Wayland,
    # X11, xkbcommon, fontconfig/freetype) and expose the installed desktop data.
    makeWrapper $out/libexec/folderfox/folderfox $out/bin/folderfox \
      --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}" \
      --suffix XDG_DATA_DIRS : "$out/share"
    makeWrapper $out/libexec/folderfox/folderfox-look $out/bin/folderfox-look \
      --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}"

    runHook postInstall
  '';

  meta = {
    description = "Fast native file manager for Windows and Linux";
    longDescription = ''
      FolderFox is a GPU-drawn file manager written in Rust with GPUI. It
      includes dual panes, tabs, rich previews, archives, Git tools, a disk
      analyzer, cloud and remote mounts, and verified file operations.
    '';
    homepage = "https://github.com/kitsuneorg/folderfox";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "folderfox";
  };
}
