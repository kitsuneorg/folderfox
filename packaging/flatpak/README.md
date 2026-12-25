# Flatpak packaging for FolderFox

`org.kitsuneorg.FolderFox.yml` is the Flatpak manifest template. Its internal
`app-id` is **`io.github.kitsuneorg.FolderFox`**, matching
`packaging/folderfox.appdata.xml` and the other Linux packages. Flatpak derives
the exported application ID from the manifest's `app-id`, not the filename;
when submitting to Flathub, rename the manifest to
`io.github.kitsuneorg.FolderFox.yml`.

The manifest installs:
- `folderfox`
- `folderfox-look`
- `folderfox-preview-worker`
- `io.github.kitsuneorg.FolderFox.desktop`
- `folderfox.png` (and the app-id icon alias)
- `io.github.kitsuneorg.FolderFox.appdata.xml`

## Prerequisites

```bash
flatpak remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak install flathub org.freedesktop.Sdk//24.08
flatpak install flathub org.freedesktop.Sdk.Extension.rust-stable//24.08
```

Install `flatpak-builder` from your distribution (for example
`sudo apt install flatpak-builder` or `sudo dnf install flatpak-builder`).

## Local build and run

From the repository root, generate the offline Cargo vendor sources first
(see [Offline and Flathub builds](#offline-and-flathub-builds)):

```bash
python3 flatpak-cargo-generator.py Cargo.lock \
  -o packaging/flatpak/cargo-sources-root.json
python3 flatpak-cargo-generator.py crates/folderfox-preview-worker/Cargo.lock \
  -o packaging/flatpak/cargo-sources-worker.json
```

Then build and install the Flatpak:

```bash
flatpak-builder --user --install --force-clean build-dir \
  packaging/flatpak/org.kitsuneorg.FolderFox.yml

flatpak run io.github.kitsuneorg.FolderFox
```

The generated `cargo-sources-root.json` and `cargo-sources-worker.json` files
must exist next to the manifest before running `flatpak-builder`; they are not
committed to the repository.

For an uninstalled build you can run the exported app directly:

```bash
flatpak-builder --force-clean --repo=repo build-dir \
  packaging/flatpak/org.kitsuneorg.FolderFox.yml
flatpak build-bundle repo folderfox.flatpak io.github.kitsuneorg.FolderFox
```

During development you can point the source at your checked-out tree by
replacing each module's `sources:` git entry with:

```yaml
sources:
  - type: dir
    path: ../../..
  - cargo-sources-root.json   # cargo-sources-worker.json in the worker module
```

## Offline and Flathub builds

Cargo downloads crates from crates.io and the git dependencies pinned in
`Cargo.lock`. Flathub builds run without network access, so the manifest
references two generated vendored source lists:

- `cargo-sources-root.json` for the root workspace (`Cargo.lock`)
- `cargo-sources-worker.json` for the standalone preview worker
  (`crates/folderfox-preview-worker/Cargo.lock`)

Get `flatpak-cargo-generator.py` from
[`flatpak/flatpak-builder-tools`](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo)
and generate both files from the repository root:

```bash
python3 flatpak-cargo-generator.py Cargo.lock \
  -o packaging/flatpak/cargo-sources-root.json
python3 flatpak-cargo-generator.py crates/folderfox-preview-worker/Cargo.lock \
  -o packaging/flatpak/cargo-sources-worker.json
```

The root module and the `folderfox-preview-worker` module each have their own
build directory and `CARGO_HOME`, and both pass `--offline` to Cargo (also
enforced with `CARGO_NET_OFFLINE=true`). Regenerate both JSON files whenever a
`Cargo.lock` changes, and keep `--locked` so the build uses the committed
lockfiles.

## Permissions notes

- `--filesystem=host` plus `/media`, `/mnt`, `/run/media`, and GVfs runtime
  paths give file-manager access to local drives, removable media, and network
  mounts.
- `--share=network` is required for cloud/remote backends (S3, SFTP, FTP,
  WebDAV, Immich, Cloudreve) and LocalSend.
- `--talk-name=org.freedesktop.portal.Desktop` allows dialogs and desktop
  integration through xdg-desktop-portal.
- `--system-talk-name=org.freedesktop.UDisks2` supports USB drive mount/eject
  through udisks2.

Optional runtime tools (`plocate`, `fzf`, `udisks2`, `wl-clipboard`,
`xclip`, `sshfs`, `gvfs`, `xdg-utils`, `libmpv`, `ffmpeg`) are detected when
present on the system; missing ones are simply shown as unavailable in
**Settings → Programs**.
