#!/usr/bin/env bash
# Builds an RPM package for FolderFox.
# Usage: packaging/build-rpm.sh <version> <bin_dir> <out_dir> [arch]
set -euo pipefail
umask 022

if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
    echo "usage: $0 <version> <bin_dir> <out_dir> [arch]" >&2
    exit 2
fi

version=$1
bin_dir=$2
out_dir=$3
arch=${4:-x86_64}
case "$arch" in
    x86_64 | amd64 | x64) rpm_arch=x86_64 ;;
    aarch64 | arm64) rpm_arch=aarch64 ;;
    *)
        echo "unsupported RPM architecture: $arch" >&2
        exit 2
        ;;
esac
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# RPM Version tags cannot contain hyphens (pre-release versions use dots).
rpm_version=${version//-/.}

for file in folderfox folderfox-preview-worker; do
    if [ ! -f "$bin_dir/$file" ]; then
        echo "missing binary: $bin_dir/$file" >&2
        exit 1
    fi
done

mkdir -p "$out_dir"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

topdir="$work/rpmbuild"
mkdir -p \
    "$topdir/BUILD" \
    "$topdir/BUILDROOT" \
    "$topdir/RPMS" \
    "$topdir/SOURCES" \
    "$topdir/SPECS" \
    "$topdir/SRPMS"

root="$topdir/SOURCES/root"
id=io.github.kitsuneorg.FolderFox
mkdir -p \
    "$root/usr/bin" \
    "$root/usr/share/applications" \
    "$root/usr/share/icons/hicolor/256x256/apps" \
    "$root/usr/share/metainfo" \
    "$root/usr/share/xdg-desktop-portal/portals" \
    "$root/usr/share/dbus-1/services"

install -m 755 "$bin_dir/folderfox" "$root/usr/bin/folderfox"
install -m 755 "$bin_dir/folderfox-preview-worker" "$root/usr/bin/folderfox-preview-worker"
look_file=""
if [ -f "$bin_dir/folderfox-look" ]; then
    install -m 755 "$bin_dir/folderfox-look" "$root/usr/bin/folderfox-look"
    look_file="/usr/bin/folderfox-look"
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

cat > "$topdir/SPECS/folderfox.spec" <<EOF
Name: folderfox
Version: $rpm_version
Release: 1
Summary: Fast native file manager
License: MIT
URL: https://github.com/kitsuneorg/folderfox
BuildArch: $rpm_arch
AutoReqProv: no
Requires: libxkbcommon, libxkbcommon-x11, fontconfig, freetype, libwayland-client, libxcb, vulkan-loader
%global debug_package %{nil}
%define __os_install_post %{nil}

%description
FolderFox is a GPU-drawn file manager written in Rust with GPUI.

%install
mkdir -p %{buildroot}
cp -a %{_sourcedir}/root/. %{buildroot}/

%files
/usr/bin/folderfox
$look_file
/usr/bin/folderfox-preview-worker
/usr/share/applications/$id.desktop
/usr/share/icons/hicolor/256x256/apps/folderfox.png
/usr/share/metainfo/$id.appdata.xml
/usr/share/xdg-desktop-portal/portals/folderfox.portal
/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.folderfox.service
EOF

rpmbuild -bb --define "_topdir $topdir" "$topdir/SPECS/folderfox.spec"
built="$topdir/RPMS/${rpm_arch}/folderfox-${rpm_version}-1.${rpm_arch}.rpm"
if [ ! -f "$built" ]; then
    echo "rpmbuild did not produce $built" >&2
    exit 1
fi

out="$out_dir/folderfox-${version}-1.${rpm_arch}.rpm"
cp "$built" "$out"
printf '%s\n' "$out"
