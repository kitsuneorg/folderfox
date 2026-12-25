# Winget manifests for FolderFox

These templates publish FolderFox in [`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs):
- `KitsuneOrg.FolderFox.yaml` — version manifest
- `KitsuneOrg.FolderFox.locale.en-US.yaml` — default en-US locale metadata
- `KitsuneOrg.FolderFox.installer.yaml` — Windows x64 and ARM64 installer manifest

The current version is `0.8.0`, matching `Cargo.toml`. Winget package identifiers are
case-insensitive; the CI winget job in `.github/workflows/build.yml` uses
`kitsuneorg.FolderFox` (and `kitsuneorg.FolderFox.Preview` for pre-releases).

## Release asset names and URLs

The release workflow creates these setup executables:

- x64: `folderfox-v<version>-windows-x64-setup.exe`
- ARM64: `folderfox-v<version>-windows-arm64-setup.exe`

For tag `v<version>`, both live under:

```text
https://github.com/kitsuneorg/folderfox/releases/download/v<version>/
```

The installer is FolderFox's own per-user installer (`folderfox-setup.exe`). It supports
`--silent`; the manifest uses `InstallerType: exe` with `Silent: --silent`.

## Updating for a new release

1. Bump `PackageVersion` in all three YAML files (and `DisplayVersion` under
   `AppsAndFeaturesEntries`).
2. Update the tag and version in both `InstallerUrl` values.
3. Update `ReleaseNotesUrl` in the locale manifest.
4. Wait for the GitHub release assets to exist, then compute their SHA-256 digests:

   ```bash
   sha256sum folderfox-v0.8.0-windows-x64-setup.exe
   sha256sum folderfox-v0.8.0-windows-arm64-setup.exe
   ```

   On Windows PowerShell:

   ```powershell
   Get-FileHash .\folderfox-v0.8.0-windows-x64-setup.exe -Algorithm SHA256
   Get-FileHash .\folderfox-v0.8.0-windows-arm64-setup.exe -Algorithm SHA256
   ```

5. Replace the 64-zero placeholders in `KitsuneOrg.FolderFox.installer.yaml` with the
   lowercase hex digests. **Never submit a manifest with zero hashes.**

## Validate and submit

On Windows with `winget` and [`wingetcreate`](https://github.com/microsoft/winget-create/releases)
installed:

```powershell
winget validate --manifest .\packaging\winget
winget install --manifest .\packaging\winget
wingetcreate submit .\packaging\winget
```

`wingetcreate submit` forks `microsoft/winget-pkgs`, copies the manifests into
`manifests/k/KitsuneOrg/FolderFox/<version>/`, and opens a pull request. The PR needs
the usual winget validation checks to pass.

The first version of a package must be submitted by hand. Subsequent releases can be
handled by the `winget` job in `.github/workflows/build.yml` once the `WINGET_TOKEN`
repository secret is configured; that job uses `winget-releaser` with identifier
`kitsuneorg.FolderFox` (or `kitsuneorg.FolderFox.Preview` for hyphenated pre-release
tags) and the `-windows-x64-setup.exe` asset. Keep this directory in sync with any
manual release edits.
