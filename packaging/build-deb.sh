#!/usr/bin/env bash
# Builds a Debian package for FolderFox.
# Usage: packaging/build-deb.sh <version> <bin_dir> <out_dir> [arch]
set -euo pipefail
umask 022

if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
    echo "usage: $0 <version> <bin_dir> <out_dir> [arch]" >&2
    exit 2
fi

version=$1
bin_dir=$2
out_dir=$3
arch=${4:-amd64}
case "$arch" in
    amd64 | x86_64 | x64) deb_arch=amd64 ;;
    arm64 | aarch64) deb_arch=arm64 ;;
    *)
        echo "unsupported Debian architecture: $arch" >&2
        exit 2
        ;;
esac
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

for file in folderfox folderfox-preview-worker; do
    if [ ! -f "$bin_dir/$file" ]; then
        echo "missing binary: $bin_dir/$file" >&2
        exit 1
    fi
done

mkdir -p "$out_dir"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

root="$work/root"
id=io.github.kitsuneorg.FolderFox
mkdir -p \
    "$root/DEBIAN" \
    "$root/usr/bin" \
    "$root/usr/share/applications" \
    "$root/usr/share/icons/hicolor/256x256/apps" \
    "$root/usr/share/metainfo" \
    "$root/usr/share/xdg-desktop-portal/portals" \
    "$root/usr/share/dbus-1/services"

install -m 755 "$bin_dir/folderfox" "$root/usr/bin/folderfox"
install -m 755 "$bin_dir/folderfox-preview-worker" "$root/usr/bin/folderfox-preview-worker"
if [ -f "$bin_dir/folderfox-look" ]; then
    install -m 755 "$bin_dir/folderfox-look" "$root/usr/bin/folderfox-look"
fi

install -m 644 "$script_dir/folderfox.desktop" "$root/usr/share/applications/$id.desktop"
install -m 644 "$script_dir/folderfox.png" "$root/usr/share/icons/hicolor/256x256/apps/folderfox.png"
release_date=$(date -u +%F)
sed "0,/<release version=/s|<release version=\"[^\"]*\" date=\"[^\"]*\"/>|<release version=\"$version\" date=\"$release_date\"/>|" \
    "$script_dir/folderfox.appdata.xml" > "$root/usr/share/metainfo/$id.appdata.xml"
chmod 644 "$root/usr/share/metainfo/$id.appdata.xml"
install -m 644 "$script_dir/folderfox.portal" "$root/usr/share/xdg-desktop-portal/portals/folderfox.portal"
install -m 644 "$script_dir/org.freedesktop.impl.portal.desktop.folderfox.service" \
    "$root/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.folderfox.service"

installed_size=$(du -sk "$root" | cut -f1)
cat > "$root/DEBIAN/control" <<EOF
Package: folderfox
Version: $version
Architecture: $deb_arch
Section: utils
Priority: optional
Maintainer: FolderFox developers <kitsuneorg@users.noreply.github.com>
Installed-Size: $installed_size
Homepage: https://github.com/kitsuneorg/folderfox
Depends: libc6, libxkbcommon0, libxkbcommon-x11-0, libfontconfig1, libfreetype6, libwayland-client0, libxcb1, libvulkan1 | libgl1
Description: Fast native file manager
 FolderFox is a GPU-drawn file manager written in Rust with GPUI.
EOF

out="$out_dir/folderfox_${version}_${deb_arch}.deb"
dpkg-deb --build --root-owner-group "$root" "$out"
printf '%s\n' "$out"
