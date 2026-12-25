# Nix packaging for FolderFox (Linux)

`default.nix` packages FolderFox from a strict allowlist of repository source
paths (excluding `target/`, databases, logs, environment files, and catalog
templates). It builds:
- the main workspace binaries (`folderfox`, `folderfox-look`)
- the standalone preview worker (`crates/folderfox-preview-worker`, which has its
  own Cargo workspace and `Cargo.lock`)
- desktop file, icons, AppStream metadata, portal file, and D-Bus service

The real unwrapped binaries are copied into `$out/libexec/folderfox/` together
so `folderfox` can find `folderfox-preview-worker` as a trusted sibling.
`$out/bin/folderfox` and `$out/bin/folderfox-look` are small wrappers that exec
those binaries with `LD_LIBRARY_PATH` entries for the libraries GPUI needs at
runtime: Vulkan loader, Wayland, X11/xcb, xkbcommon, fontconfig/freetype,
libGL, and libstdc++.

## Build with nix-build

From the repository root:

```bash
nix-build packaging/nix
./result/bin/folderfox
```

Or explicitly with nixpkgs:

```bash
nix-build -E 'with import <nixpkgs> {}; callPackage ./packaging/nix {}'
```

The resulting store path contains `bin/folderfox` and `bin/folderfox-look`
wrappers, `libexec/folderfox/` with the unwrapped `folderfox`,
`folderfox-look`, and `folderfox-preview-worker` binaries, the `.desktop` file,
icons, AppStream metadata, and portal/D-Bus helper files.

## Flake usage

This repository does not ship a root `flake.nix`; consume it as a
non-flake input (`flake = false`):

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    folderfox = {
      url = "github:kitsuneorg/folderfox";
      flake = false;
    };
  };

  outputs = { self, nixpkgs, folderfox, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      folderfoxPkg = pkgs.callPackage "${folderfox}/packaging/nix" { };
    in {
      packages.${system}.default = folderfoxPkg;

      nixosModules.default = { pkgs, ... }: {
        environment.systemPackages = [
          (pkgs.callPackage "${folderfox}/packaging/nix" { })
        ];
      };
    };
}
```

In a NixOS configuration (flakes or channels), install it with:

```nix
{ pkgs, ... }:
{
  environment.systemPackages = [
    (pkgs.callPackage /path/to/folderfox/packaging/nix { })
  ];

  # Required for Vulkan/GL rendering on NixOS.
  hardware.graphics.enable = true;
}
```

## Notes

- The derivation uses `cargoLock` with `allowBuiltinFetchGit = true` for the
  pinned git dependencies from `Cargo.toml`/`Cargo.lock`. For a fully fixed
  output build in a controlled cache, add `outputHashes` entries for those git
  crates or generate a `cargoHash` with `nix-prefetch` and remove
  `allowBuiltinFetchGit`.
- `doCheck = false` keeps packaging fast and headless; run the test suites with
  `cargo nextest`/`cargo test` as described in the repository CI.
- On non-NixOS distributions using Nix, make sure a Vulkan driver (Mesa/RADV or
  the proprietary driver) is available to the system; the wrapper supplies the
  loader and client libraries, not GPU drivers.
