#!/bin/sh
# Installs FolderFox for the current user: binary and menu entry.
# With --portal also registers FolderFox as an xdg-desktop-portal file chooser backend.
set -e
dir=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin/folderfox"
# Escape for the sed replacement (delimiter |, & and backslash).
esc() { printf '%s' "$1" | sed 's/[\\&|]/\\&/g'; }
# Desktop Exec: quote the path when it has spaces.
case "$bin" in
    *[[:space:]]*) exec_sed=$(esc "\"$bin\"") ;;
    *) exec_sed=$(esc "$bin") ;;
esac
bin_sed=$(esc "$bin")
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/256x256/apps"
install -m 755 "$dir/folderfox" "$bin"
if [ -f "$dir/folderfox-look" ]; then
    install -m 755 "$dir/folderfox-look" "$HOME/.local/bin/folderfox-look"
fi
if [ -f "$dir/folderfox-preview-worker" ]; then
    install -m 755 "$dir/folderfox-preview-worker" "$HOME/.local/bin/folderfox-preview-worker"
fi
install -m 644 "$dir/folderfox.png" "$HOME/.local/share/icons/hicolor/256x256/apps/folderfox.png"
desktop="$HOME/.local/share/applications/io.github.kitsuneorg.FolderFox.desktop"
sed -e "s|^Exec=folderfox|Exec=$exec_sed|" -e "s|^Icon=.*|Icon=folderfox|" "$dir/folderfox.desktop" > "$desktop"
# Migrate the legacy desktop id installed by older FolderFox versions only if
# it actually belongs to FolderFox and we can safely verify/migrate its default
# file-manager association.
legacy_desktop="$HOME/.local/share/applications/folderfox.desktop"
if [ -f "$legacy_desktop" ] \
    && grep -qE '^Name=FolderFox$' "$legacy_desktop" \
    && grep -qE '^Exec=("([^"]*/)?folderfox"|([^"[:space:]]*/)?folderfox)([[:space:]]|$)' "$legacy_desktop"; then
    if command -v xdg-mime >/dev/null && cur_default=$(xdg-mime query default inode/directory 2>/dev/null); then
        if [ "$cur_default" = "folderfox.desktop" ]; then
            if xdg-mime default io.github.kitsuneorg.FolderFox.desktop inode/directory 2>/dev/null; then
                rm -f "$legacy_desktop"
            fi
        else
            rm -f "$legacy_desktop"
        fi
    fi
fi
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
command -v update-desktop-database >/dev/null && update-desktop-database "$HOME/.local/share/applications" || true
echo "FolderFox установлен: ~/.local/bin/folderfox и пункт в меню приложений"

if [ "$1" = "--portal" ]; then
    portals="$HOME/.local/share/xdg-desktop-portal/portals"
    services="$HOME/.local/share/dbus-1/services"
    case "$bin" in
        *[[:space:]]*)
            echo "Ошибка: путь $bin содержит пробелы; D-Bus .service не поддерживает такие пути (портал не установлен)." >&2
            exit 1 ;;
    esac
    mkdir -p "$portals" "$services"
    install -m 644 "$dir/folderfox.portal" "$portals/folderfox.portal"
    sed "s|^Exec=/usr/bin/folderfox|Exec=$bin_sed|" \
        "$dir/org.freedesktop.impl.portal.desktop.folderfox.service" \
        > "$services/org.freedesktop.impl.portal.desktop.folderfox.service"
    echo "Портал установлен. Включите его в ~/.config/xdg-desktop-portal/portals.conf"
    echo "(см. README: «FolderFox как системный диалог выбора файлов»), затем:"
    echo "  systemctl --user restart xdg-desktop-portal"
fi
