<p align="center"><img src="docs/brand/folderfox-512.png" width="96" alt="Логотип FolderFox"></p>

<h1 align="center">FolderFox</h1>

<p align="center"><b>Нативный файловый менеджер для Windows, Linux и macOS (превью).</b><br>
Написан на Rust с <a href="https://www.gpui.rs/">GPUI</a> — дерево панелей, изолированный предпросмотр, встроенный Git, анализ диска и облака.</p>

<p align="center">
  <a href="https://github.com/kitsuneorg/folderfox/releases/latest"><img src="https://img.shields.io/github/v/release/kitsuneorg/folderfox?label=version&color=e5714a" alt="Последний релиз"></a>
  <a href="https://github.com/kitsuneorg/folderfox/stargazers"><img src="https://img.shields.io/github/stars/kitsuneorg/folderfox?style=flat&label=stars&color=e5714a" alt="Звёзды GitHub"></a>
  <a href="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml"><img src="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml/badge.svg" alt="Сборка"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20(x64%20%7C%20ARM64)-e5714a" alt="Windows 10 и 11 x64 и ARM64">
  <img src="https://img.shields.io/badge/Linux-x86__64%20%7C%20ARM64-e5714a" alt="Linux x86_64 и ARM64">
  <img src="https://img.shields.io/badge/macOS-Apple%20Silicon%20(preview)-e5714a" alt="macOS Apple Silicon превью">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-e5714a" alt="Лицензия MIT"></a>
  <a href="https://rustyard.store/apps/folderfox/"><img src="https://rustyard.store/badge.svg" alt="Listed on Rustyard"></a>
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Русский</b> ·
  <a href="#скачать">Скачать</a> ·
  <a href="#возможности">Возможности</a> ·
  <a href="#клавиши">Клавиши</a> ·
  <a href="#сборка">Сборка</a>
</p>

<p align="center">
  <img src="docs/screenshots/dual-ru.png" alt="Две панели FolderFox с живым предпросмотром Markdown">
</p>

<div align="center" id="скачать">

### Скачать

| Система | Пакет | Артефакты |
| --- | --- | --- |
| **Windows** | Установщик (x64, ARM64) | [Последний релиз](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64-setup.exe`, `*-windows-arm64-setup.exe`) |
| **Windows** | Портативный ZIP (x64, ARM64) | [Последний релиз](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64.zip`, `*-windows-arm64.zip`) |
| **Linux** | Архив / установщик | [Последний релиз](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-linux-x64.tar.gz`, `*-linux-arm64.tar.gz`) |
| **Linux** | DEB / RPM | [Последний релиз](https://github.com/kitsuneorg/folderfox/releases/latest) (`*.deb`, `*.rpm` для x64 и arm64) |
| **Linux** | AppImage | [Последний релиз](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-x86_64.AppImage`, `*-aarch64.AppImage`) |
| **macOS** | Apple Silicon (превью) | [Последний релиз](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-macos-arm64-adhoc.dmg`, `*-macos-arm64-adhoc.zip`) |

[Все релизы и контрольные суммы](https://github.com/kitsuneorg/folderfox/releases) · [Подробности установки](#установка) · [Rustyard](https://rustyard.store/apps/folderfox/)

</div>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>GPU</h3>Rust + GPUI рендеринг<br><sub>фоновые I/O, поиск и Git</sub></td>
    <td align="center" width="25%"><h3>213+</h3>языков кода, PDF, Office,<br>RAW, 3D, STEP и видео</td>
    <td align="center" width="25%"><h3>6</h3>облачных протоколов<br><sub>S3, SFTP, FTP, WebDAV, Immich, Cloudreve</sub></td>
    <td align="center" width="25%"><h3>0</h3>телеметрии, аккаунтов и рекламы<br><sub>MIT · minisign + SHA-256 + аттестации</sub></td>
  </tr>
</table>

**В FolderFox 0.11.0** добавлены светлая и тёмная темы WinUI (с Mica на Windows 11 22H2+ и значками Fluent System Icons), опциональный быстрый индекс поиска с размерами и датами (сортировка всех совпадений до ограничения списка), прямое чтение NTFS MFT и фоновое обновление индекса, системное ускорение копирования (`CopyFile2` на Windows, `clonefile` на macOS APFS) и единая рамка окон CSD на Linux.

## Зачем FolderFox

- **Неблокирующий UI.** Чтение папок, сортировка, иконки, миниатюры, индексация, Git и перенос файлов работают вне UI-потока.
- **Работа в нескольких панелях.** Дерево панелей (`Ctrl+\`), общие или свои вкладки у каждой панели, разделение перетаскиванием вкладки, рабочие пространства, Полка, перенос F5/F6, пакетное переименование, сравнение папок/файлов и очередь операций с паузой, диалогом конфликтов и Undo/Redo по окнам.
- **Надёжность и изоляция.** Атомарная запись через временные файлы, проверка при междисковом переносе, проверка неизменности при отмене копирования, зануление паролей архивов в памяти и отдельный процесс-воркер (`folderfox-preview-worker`) для декодеров документов, фото, SVG, 3D, тегов аудио и подсветки синтаксиса.
- **Интеграция с ОС.** Контекстное меню Проводника, Корзина, OLE drag-out, MTP, опциональный COM-диалог «Открыть/Сохранить» и статусы CFAPI на Windows; корзина freedesktop, буфер обмена, `udisksctl` и портал `xdg-desktop-portal` на Linux; Корзина Finder, `diskutil`, Spotlight и сочетания `Cmd` на macOS (превью).

## Главное в деле

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/dual-ru.png" alt="Две панели с предпросмотром Markdown"><br>
      <b>Разделённые панели и предпросмотр</b><br>
      Работайте с несколькими папками рядом: F5/F6, сравнение папок и предпросмотр Markdown, кода, PDF, Office и 3D.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/tiles-ru.png" alt="Плитка и значки с предпросмотром фото"><br>
      <b>Режимы просмотра и медиа</b><br>
      Таблица, Список, Плитка, Сетка, Колонки и Лента фото с масштабом, RAW/JXL/AVIF/HEIC/PSD/Figma, лупой и плеером mpv.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/git-ru.png" alt="Окно Git: история с графом веток и diff коммита"><br>
      <b>Встроенный Git и Машина времени</b><br>
      Статусы в списке, граф веток, двухколоночный diff, индексация по файлам и фрагментам, blame, stash, теги, worktree, конфликты и просмотр прошлых коммитов (`Ctrl+Shift+H`).
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/disk-ru.png" alt="Анализ диска: интерактивная карта занятого места"><br>
      <b>Анализ диска</b><br>
      Карта treemap и кольцевая диаграмма (`Ctrl+Alt+U`), фильтры, поиск дубликатов, очистка мусора и отменяемое удаление.
    </td>
  </tr>
</table>

## Возможности

### Навигация и рабочее пространство
- **Вкладки и дерево панелей:** `Ctrl+\` переключает разделение с поддержкой 3+ панелей, перетаскиваемых разделителей, закреплённой цели F5/F6 при 3+ панелях, общих или **своих вкладок у каждой панели**, вертикальных вкладок, **перетаскивания вкладки к краю для разделения** или выноса в новое окно, `Ctrl+Enter`, `Ctrl+U`, `Alt+O` / `Ctrl+Alt+Enter` и полного сохранения дерева/истории сессии.
- **QuickJump, адресная строка и палитра:** `Ctrl+P` ищет среди недавних, закреплённых и проиндексированных папок с группировкой по папкам (удержание `Space` — предпросмотр); `/` / `Ctrl+L` переводит фокус в адресную строку с Tab-дополнением, раскрытием `%VAR%`, историей `↑`/`↓` и масками (`*.jpg`); `Ctrl+Shift+P` / `Ctrl+K` открывает палитру команд.
- **Боковая панель, рабочие пространства и теги:** быстрый доступ или дерево папок, полоса сохранённых **рабочих пространств**, сворачиваемые группы закладок (`Ctrl+D`), логические фильтры по тегам (`tag:` / `тег:` с `AND`/`OR`/`NOT`) и подсветка при наведении, диски со свободным местом и скрытием, индикатор непустой Корзины с очисткой, USB (`udisksctl` / `diskutil`), MTP, сетевые папки и док инструментов.
- **Оформление и темы:** светлая и тёмная темы **WinUI** (контролы 4 px, диалоги 8 px, строки 32 px, плотность Spacious, выделение Indicator, **Mica** на Windows 11 22H2+, Fluent System Icons), Appearance Studio (схема v2), экспериментальное **Wallpaper Glass** (акцент с обоев), импорт тем Zed и Telegram, настраиваемая панель инструментов и отдельные раскладки на папку (`layouts.json`).
- **Языки и каталоги сообщества:** встроенные русский, английский, немецкий и китайский (упрощённый), а также опциональные каталоги с сортировкой и лайками без аккаунта для [Тем](docs/THEMES.md), [Наборов иконок](docs/ICONS.md) (включая отдельные UI-иконки), [Языков](docs/LANGUAGES.md) и [Плагинов](docs/PLUGINS.md).
- **Трей и память:** один экземпляр, восстановление сессии и очистка при сворачивании в трей (остановка простаивающих воркеров превью и сброс кэшей GPU/миниатюр).

### Файлы и операции
- **Очередь операций:** SSD-адаптивное параллельное копирование мелких файлов, системное ускорение копирования (`CopyFile2` на Windows от 1 МБ, `clonefile` на macOS APFS, `FICLONE` на Linux btrfs/XFS), скорость/время/ETA, пауза/отмена, диалог конфликтов (*Заменить / Пропустить / Оставить оба* + *для всех*), атомарная запись `.part`, предпросмотр сброса без записи (удержание `Alt` при перетаскивании), повышение прав (UAC) и смена владельца одного объекта на Windows.
- **Отмена и повтор (`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y`):** независимые FIFO-стеки по окнам; отмена копирования сверяет неизменность файла до отправки в корзину.
- **Выделение, создание и Полка:** мультивыделение, быстрый набор имени, инверсия (`Ctrl+Shift+I`), то же расширение (`Ctrl+Shift+E`), копирование пути (`Ctrl+Shift+C`), дубликат, новая папка из выделенного, немедленное переименование при создании, вложенные пути (`a/b/c.txt`), массовое снятие MOTW на Windows и **Полка** (`Ctrl+Shift+A` / `Ctrl+Alt+S`) для сбора файлов из разных папок.
- **Архивы и образы дисков:** просмотр `zip`, `7z`, `rar`, `iso/udf`, `tar` (`.gz/.zst/.xz/.bz2`) и многотомных `.001` с колонкой сжатого размера, коэффициента и метки шифрования; перетаскивание файлов прямо из архивов во внешние программы; создание и изменение `zip`, `7z` и `tar` (`Alt+F5`, несжимаемые файлы в `7z` сохраняются без сжатия), распаковка (`Alt+F9`) с диалогом конфликтов и переносом `Zone.Identifier`; монтирование и размонтирование **ISO/VHD/VHDX только для чтения** на Windows.
- **Пакетное переименование (`Ctrl+Shift+R`) и Быстрая конвертация (`Ctrl+Alt+Q`):** шаблоны (`{name}`, `{ext}`, `{n:3}`, `{date}`, `{parent}`), regex-замена и смена регистра с предпросмотром; радиальный оверлей **Быстрая конвертация** и полный конвертер для документов, таблиц, изображений и аудио/видео (Craft + FFmpeg).
- **Встроенные инструменты во вкладках:** **Сравнение панелей** (`Ctrl+Shift+D`), **Сравнение файлов** (`Shift+F2`, двухколоночный/единый diff с подсветкой и копированием фрагментов), **Быстрое сравнение** (рекурсивное размер/дата + SHA-256), **Поиск дубликатов**, **Автоорганизатор**, **Анализ диска** (`Ctrl+Alt+U`), **Git** (`Ctrl+Alt+G`), **Загрузки** (`Ctrl+J`) и **LocalSend**.

### Предпросмотр (`Alt+P`) и DirectLook (`Space`)
- **Изолированное декодирование:** декодеры документов, SVG/SVGZ, современных фото, 3D/STEP, метаданных аудио, PE и подсветки кода работают в `folderfox-preview-worker` с лимитами размера/памяти и таймаутами. В DirectLook есть блокировка зума/панорамы (`L`) и листание страниц PDF (`PgUp`/`PgDn`).
- **Изображения:** PNG, JPEG, анимированные GIF и WebP (лимит 64 МБ / 200 кадров), JPEG XL, AVIF, HEIC, JPEG 2000, EXR, HDR, DDS, TGA, SVG/SVGZ, PSD/PSB, RAW с камер и Figma/FigCraft с лупой.
- **Документы, почта, торренты и код:** PDF (`.ai`), Word/PowerPoint/Excel/OpenDocument, Markdown, просмотрщик писем `.eml`, просмотрщик `.torrent` (с копированием magnet-ссылки), Hex-режим, 213+ языков с подсветкой и потоковое чтение больших текстовых файлов и логов.
- **Видео, аудио, 3D и метаданные:** встроенный плеер **libmpv** (перемотка, громкость, теги и обложки из воркера), интерактивный просмотр **STL, OBJ, PLY, 3MF, glTF/GLB, STEP**, образцы шрифтов, метаданные EXE/DLL и подсчёт размера папок.

### Поиск, Git, облака и плагины
- **Единый поиск (`Ctrl+F` / `Ctrl+E`):** режимы **Файлы**, **Содержимое** (параллельно в 2–6 потоков: текст, Office и отменяемый PDF до 2 МБ текста), **Диск**, **Теги** и **Умный**. Бэкенды диска: встроенный триграммный индекс, опциональный **быстрый индекс с размерами и датами** (*Настройки → Поиск*), опциональное фоновое обновление (Windows и Linux вне Flatpak), прямое чтение **NTFS MFT / журнала USN** на Windows, [Everything](https://www.voidtools.com/) (Windows), `plocate` (Linux), Spotlight `mdfind` (macOS) и `fzf`.
- **Встроенный Git (`git:///`, `Ctrl+Alt+G`):** статусы в списке, граф веток, поиск по сообщению/автору/файлу/diff, двухколоночный diff, индексация файлов и фрагментов, blame, история файла, stash, теги, worktree, разрешение конфликтов, **Машина времени** (`Ctrl+Shift+H`, просмотр коммитов и сравнение с рабочей копией без checkout), запрос учётных данных и проверка хуков/фильтров недоверенных репозиториев.
- **Облака и сетевые папки:** **S3**, **SFTP** (алиасы, ключи и `ProxyJump` из `~/.ssh/config`, keyboard-interactive), **FTP/FTPS**, **WebDAV / Nextcloud**, **Immich** и **Cloudreve** (редактирование и проверка подключения), SMB/NFS/GVfs/sshfs и **статусы облачной синхронизации Windows (CFAPI)** для OneDrive / Google Drive / iCloud / Dropbox (*Оставить на этом устройстве* / *Освободить место*).
- **Плагины (*Настройки → Плагины*):** подписанные изолированные дополнения с проверкой подписи при каждом запуске (плюс режим разработчика для локальных неподписанных плагинов предпросмотра, колонок и VFS). Доступны **Загрузчик** (HTTP, yt-dlp, gallery-dl, торренты aria2 с последовательным стримингом, расширение для браузера, `Ctrl+J`) и **Умный поиск** (локальный мультимодальный поиск по смыслу на EmbeddingGemma 2 + `llama.cpp`, WAL с CRC32, встроен в `Ctrl+P`).

### Поддержка платформ

| Возможность | Windows | Linux | macOS (превью) |
| --- | :---: | :---: | :---: |
| Разделённые панели, вкладки, режимы, фильтры, группировка | ✅ | ✅ | ✅ |
| Очередь операций, архивы, сравнение, пакетное переименование, Git, анализ диска | ✅ | ✅ | ✅ |
| Системное ускорение копирования | `CopyFile2` (≥ 1 МБ) | `FICLONE` (btrfs/XFS) | `clonefile` (APFS) |
| Предпросмотр (фото, PDF, Office, код, 3D, видео, аудио) | ✅ | ✅ | ✅ |
| Системные иконки и миниатюры | ✅ | freedesktop thumbnailers | Иконки приложений + `qlmanage` |
| Контекстное меню | Проводник + FolderFox | FolderFox | FolderFox |
| Системный буфер обмена файлов | ✅ | Помощник / `wl-clipboard` / `xclip` | Pasteboard |
| Перетаскивание наружу в другие программы | OLE | Wayland | — |
| Корзина (`trash:///`) | Корзина Windows | freedesktop | `~/.Trash` (без восстановления) |
| Поиск по диску | Индекс (MFT/USN), Everything, `fzf` | Индекс, `plocate`, `fzf` | Индекс, Spotlight (`mdfind`), `fzf` |
| Съёмные диски и MTP | Нативные диски и MTP | `udisksctl` и GVfs | `diskutil` (извлечение) |
| Системный диалог «Открыть / Сохранить» | Опциональный COM (`folderfox_dialog.dll`) | `xdg-desktop-portal` | — |
| Статус облачной синхронизации (CFAPI) | OneDrive / GDrive / iCloud / Dropbox | — | — |
| Монтирование ISO / VHD / VHDX | Только для чтения | — | — |

## Установка

Манифесты пакетов поддерживаются в [`packaging/winget/`](packaging/winget/) (`KitsuneOrg.FolderFox`), [`packaging/flatpak/`](packaging/flatpak/) (`io.github.kitsuneorg.FolderFox`) и [`packaging/nix/`](packaging/nix/). FolderFox также размещён на [Rustyard](https://rustyard.store/apps/folderfox/).

### Windows
Из [релизов GitHub](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`folderfox-vX.Y.Z-windows-x64-setup.exe` / `*-arm64-setup.exe`** — установщик (для текущего пользователя без прав администратора или для всех), опциональный ярлык, пункт *«Открыть в FolderFox»*, замена Проводника (возвращается при удалении) и `libmpv` на x64.
- **`folderfox-vX.Y.Z-windows-x64.zip` / `*-arm64.zip`** — портативный архив; распакуйте и запустите `folderfox.exe`.
- **Диалоги «Открыть / Сохранить»:** опциональная per-user COM-интеграция (`folderfox_dialog.dll`) переключается в *Настройки → Система и интеграция*.

### Linux
Из [релизов GitHub](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`folderfox-vX.Y.Z-linux-x64.tar.gz` / `*-arm64.tar.gz`** — распакуйте и запустите `./folderfox`, либо `./install.sh` для установки в `~/.local` с ярлыком.
- **`folderfox_X.Y.Z_amd64.deb` / `*_arm64.deb` и `*.rpm`** — пакеты дистрибутивов.
- **`folderfox-vX.Y.Z-x86_64.AppImage` / `*-aarch64.AppImage`** — `chmod +x` и запуск (использует системный `libmpv2`, если установлен).

**Зависимости на Linux:** драйвер Vulkan (`mesa-vulkan-drivers` или драйвер GPU), `libxkbcommon-x11-0`, `libwayland-client0` и `fontconfig`. Опциональные утилиты (видны в *Настройки → Программы*): `plocate`/`fzf`, `udisks2`, `wl-clipboard`/`xclip`, `sshfs`, `gvfs`, `xdg-utils`, `libmpv2`, `ffmpeg`.

<details>
<summary>FolderFox как системный диалог выбора файлов на Linux (xdg-desktop-portal)</summary>

FolderFox реализует `org.freedesktop.impl.portal.FileChooser` для диалогов «Открыть / Сохранить» в браузерах, Electron и GTK/Qt-приложениях:

1. Выполните `./install.sh --portal` (установит `folderfox.portal` в `~/.local/share/xdg-desktop-portal/portals` и D-Bus-сервис в `~/.local/share/dbus-1/services`).
2. Добавьте в `~/.config/xdg-desktop-portal/portals.conf` (или `hyprland-portals.conf`, `sway-portals.conf` и т. д.):
   ```ini
   [preferred]
   default=hyprland;gtk
   org.freedesktop.impl.portal.FileChooser=folderfox
   ```
3. Перезапустите службу: `systemctl --user restart xdg-desktop-portal`.

Проверка: запустите `folderfox --portal` в одном терминале, а в другом выполните:
```sh
gdbus call --session --dest org.freedesktop.portal.Desktop \
  --object-path /org/freedesktop/portal/desktop \
  --method org.freedesktop.portal.FileChooser.OpenFile "" "Тест" "{}"
```
Убедитесь, что `WAYLAND_DISPLAY` / `DISPLAY` переданы в пользовательскую шину D-Bus (например, `dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`).

</details>

### macOS (Apple Silicon, превью)
Из [релизов GitHub](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`FolderFox-X.Y.Z-macos-arm64-adhoc.dmg`** или **`FolderFox-X.Y.Z-macos-arm64-adhoc.zip`** — экспериментальные сборки для Apple Silicon (ad-hoc подпись, без нотаризации Developer ID).
- После копирования `FolderFox.app` в `/Applications` снимите флаг карантина, если Gatekeeper блокирует запуск:
  ```sh
  xattr -dr com.apple.quarantine /Applications/FolderFox.app
  ```
- Опциональные утилиты из Homebrew (`libmpv`, `ffmpeg`, `fzf`) определяются автоматически в *Настройки → Программы* (`/opt/homebrew/lib` и `/usr/local/lib`). Статус порта: [docs/macos-port.md](docs/macos-port.md).

## Клавиши

Сочетания можно переназначить в **Настройках (`Ctrl+,`)**. На macOS стандартные действия привязаны к `Cmd` (`Cmd+C/V/X/A/Z/W/T/F/E/L/N/,`, `Cmd+Backspace`).

| Клавиши | Действие |
| --- | --- |
| **Enter** / двойной клик | Открыть |
| **Ctrl+Enter** | Открыть папку в новой вкладке |
| **Backspace** / **Alt+↑** | Папка выше |
| **Alt+← / Alt+→** | Назад / вперёд |
| **Ctrl+\\** · **Tab** · **Ctrl+U** | Разделить панели · другая панель · поменять местами |
| **Alt+O** · **Ctrl+Alt+Enter** | Синхронизировать другую панель · открыть папку в другой |
| **F5 / F6** | Копировать / переместить в другую панель |
| **F2** · **Ctrl+Shift+R** | Переименовать · пакетное переименование |
| **Ctrl+A** · **Ctrl+Shift+I** · **Ctrl+Shift+E** | Выделить всё · инвертировать · то же расширение |
| **Ctrl+F** · **Ctrl+E** · **Ctrl+P** | Поиск / фильтр · поиск по диску · QuickJump |
| **Ctrl+Shift+P** / **Ctrl+K** | Палитра команд |
| **Alt+P** · **Space** | Панель предпросмотра · DirectLook |
| **Ctrl+Alt+Q** | Быстрая конвертация (радиальное меню) |
| **Ctrl+Alt+G** · **Ctrl+Shift+H** | Вкладка Git · Машина времени |
| **Ctrl+Alt+U** · **Ctrl+Shift+A** | Анализ диска · добавить на Полку |
| **Ctrl+Z** / **Ctrl+Shift+Z** (`Ctrl+Y`) | Отменить / повторить |

<details>
<summary>Все сочетания по умолчанию</summary>

| Клавиши | Действие |
| --- | --- |
| Enter / двойной клик | Открыть |
| Клик, Ctrl+клик, Shift+клик | Выделить, добавить, диапазон |
| Shift+стрелки / Home / End / PgUp / PgDn | Расширить выделение |
| Ctrl+A / Ctrl+Shift+I / Ctrl+Shift+E / Esc | Выделить всё / инвертировать / то же расширение / снять |
| Правый клик, Shift+F10, Menu | Контекстное меню |
| Backspace, Alt+↑ | Папка выше |
| Alt+← / Alt+→ | Назад / вперёд |
| F2 / Ctrl+Shift+R | Переименовать / пакетное переименование |
| Ctrl+Shift+N | Новая папка |
| Alt+F5 / Alt+F9 | Создать архив / распаковать в папку |
| Ctrl+Alt+Q | Быстрая конвертация (радиальное меню) |
| Alt+Enter | Свойства |
| Del / Shift+Del | В корзину / удалить навсегда |
| Ctrl+C / Ctrl+X / Ctrl+V | Копировать / вырезать / вставить |
| Ctrl+Shift+C | Копировать путь |
| Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y | Отменить / повторить |
| Ctrl+H | Скрытые файлы |
| F5, Ctrl+R | Обновить (в разделённых панелях F5 копирует в другую панель) |
| F6 | Переместить в другую панель |
| Ctrl+\\ / Tab / Ctrl+U / Alt+O / Ctrl+Alt+Enter | Разделить / другая панель / поменять местами / синхронизировать / открыть в другой |
| Ctrl+Shift+D / Shift+F2 | Сравнить панели / сравнить файлы |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T | Новая вкладка / закрыть / вернуть закрытую |
| Ctrl+Enter / Ctrl+Shift+Enter | Открыть в новой вкладке / в новом окне |
| Ctrl+Tab / Ctrl+Shift+Tab | Следующая / предыдущая вкладка |
| Ctrl+L, Alt+D, / | Адресная строка |
| Ctrl+P / Ctrl+Shift+P / Ctrl+K | QuickJump / палитра команд |
| Ctrl+D | Закрепить папку |
| Ctrl+F / Ctrl+Shift+F | Фильтр и поиск / фильтры и группировка |
| Ctrl+E | Поиск по диску |
| Ctrl+J | Вкладка «Загрузки» |
| Alt+P / Space | Предпросмотр / DirectLook |
| Ctrl+Shift+S | Размеры папок |
| Ctrl+Shift+A / Ctrl+Alt+S | Добавить на Полку / открыть Полку |
| Ctrl+Alt+G / Ctrl+Shift+H / Ctrl+Alt+U / Ctrl+Alt+K | Git / Машина времени / Анализ диска / Облака |
| F4, Ctrl+` | Терминал здесь |
| Ctrl+колесо | Масштаб вида |
| Ctrl+= / Ctrl+- / Ctrl+0 | Масштаб интерфейса |
| Ctrl+F6 / Ctrl+Shift+F6 | Следующая / предыдущая область фокуса |
| Ctrl+, | Настройки |

</details>

## Настройки и хранение данных

Файлы конфигурации хранятся в:
- Windows: `%APPDATA%\FolderFox\`
- Linux: `~/.config/FolderFox/`
- macOS: `~/Library/Application Support/FolderFox/`

Основные файлы: `session.json`, `layouts.json`, `keymap.json`, `appearance.json`, `preview.json`, `general.json`, `clouds.json`, `downloads.json`, `catalog-likes.json`, `themes/*.json`, `i18n/*.json`. В Настройках доступны экспорт/импорт и портативный режим.

## Сборка

```sh
cargo build --release --locked
cargo build --release --locked --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target
```

- **Windows:** Rust MSVC (`x86_64-pc-windows-msvc` или `aarch64-pc-windows-msvc`) → `target/release/folderfox.exe`.
- **Linux:** пакеты `pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libx11-xcb-dev libxcb1-dev`.
- **Тесты:** `cargo test --workspace --locked` и `cargo test --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target --locked`.
- **Инструменты разработчика** (тестовые данные, Tracy, dhat, valgrind): [docs/DEVELOPING.md](docs/DEVELOPING.md).

<details>
<summary>Устройство кода и выпуск релизов</summary>

- **Крейты workspace (`crates/`):** `folderfox-core`, `folderfox-index`, `folderfox-engine`, `folderfox-git`, `folderfox-media`, `folderfox-convert`, `folderfox-services`, `folderfox-shell`, `folderfox-ui`, `folderfox-theme`, `folderfox-panels`, `folderfox-archive`, `folderfox-cloud`, `folderfox-localsend`, `folderfox-plugin`, `folderfox-preview-protocol`, `folderfox-win`, `folderfox-dialog`, `folderfox-setup`.
- **Отдельный workspace:** `crates/folderfox-preview-worker` (свой `Cargo.lock`, так как `deckcraft -> craft-i18n` закрепляет `icu_locale_core ~2.3`, а `gpui-kit` требует `^2.4`).
- **Встроенные плагины (`plugins/`):** `downloader`, `semantic`.
- **Упаковка (`packaging/`):** скрипты DEB/RPM, `folderfox.appdata.xml`, `winget/`, `flatpak/`, `nix/`, `macos/`.
- **Релизы:** поднять `version` в корневом `Cargo.toml`, крейтах workspace и `crates/folderfox-preview-worker/Cargo.toml`, обновить манифесты `packaging/` и `CHANGELOG.md` / `CHANGELOG.ru.md`, затем отправить тег `vX.Y.Z`. CI проверяет `tag == version`, подписывает пакеты minisign и добавляет контрольные суммы SHA-256 и аттестации сборки GitHub.

</details>

## Ограничения

- Создание и изменение архивов поддерживает `zip`, `7z` и `tar`; `rar` и `iso` открываются только для чтения (создание `.rar` требует внешний `rar`).
- MTP-устройства работают нативно на Windows и через GVfs на Linux.
- Перетаскивание файлов наружу на Linux работает под Wayland; на macOS пока не реализовано.
- В macOS `~/.Trash` нет метаданных `.trashinfo`, поэтому восстановление из приложения недоступно (работают просмотр, удаление и очистка).
- `libmpv` входит только в установщик Windows x64; на Windows ARM64, Linux и macOS используется системный/Homebrew `libmpv`, если установлен.

## Политика подписи кода (Code signing policy)

Бинарники Windows пока не подписаны Authenticode; шаги подписи в GitHub Actions отключены до настройки сервиса подписи, поэтому при первом запуске Windows может показать предупреждение об издателе. Сборки macOS Apple Silicon имеют ad-hoc подпись (`codesign --sign -`), без нотаризации Developer ID.

Релизные файлы собираются рабочим процессом GitHub Actions этого репозитория из тегированных исходников и публикуются с контрольными суммами SHA-256 и аттестациями происхождения сборки GitHub. Пакеты Windows и Linux подписаны minisign — подпись проверяется автообновлением. Сторонние бинарники в комплекте (`libmpv-2.dll`) поставляются в том виде, в каком их публикуют авторы.

## Приватность (Privacy)

В FolderFox нет телеметрии — приложение никуда не отправляет данные о вас или ваших файлах. Сетевые обращения происходят только в следующих случаях:

- проверка обновлений: релизы этого репозитория на GitHub (или указанное вами зеркало), отключается в *Настройки → Система и интеграция*;
- серверы, добавленные вами вручную: облачные аккаунты, SFTP/FTP/WebDAV, сетевые папки, LocalSend (выключен по умолчанию);
- программы, скачиваемые вами в *Настройки → Программы*: `libmpv`, `ffmpeg` и `fzf` из их релизов на GitHub;
- установленные вами плагины: пакет и подписанный список версий загружаются из релизов этого репозитория на GitHub; при включённом автообновлении список проверяется раз в сутки. Плагин «Загрузчик» обращается только по указанным вами ссылкам и скачивает `yt-dlp` и Deno с GitHub, а `gallery-dl` с Codeberg; в Windows он также скачивает `aria2` с GitHub, а в Linux использует системный `aria2c`. Плагин «Умный поиск» скачивает веса EmbeddingGemma 2 с Hugging Face и бинарники `llama.cpp` с GitHub только по вашему действию (загрузка модели или индексация); вся индексация и поиск работают локально;
- опциональный каталог сообщества (`kitsuneorg/folderfox-community`): только при открытии каталога тем, иконок или языков в *Настройках* приложение загружает индекс и выбранный вами файл с `raw.githubusercontent.com/kitsuneorg/folderfox-community`; лайки в каталоге (без аккаунта) запрашиваются при открытии каталога и отправляются по клику только для официального адреса каталога; отправленная вами тема уходит на сервер приёма тем проекта, который открывает pull request в `kitsuneorg/folderfox-community`.

Расширение для браузера отправляет ссылки только локальному FolderFox на этом компьютере. Список файлов и кнопка поверх видео выключены по умолчанию и хранятся только в памяти браузера до закрытия вкладки.

## Лицензия

[MIT](LICENSE)

Темы WinUI включают значки Fluent System Icons, Copyright (c) 2020 Microsoft
Corporation, [MIT](src/fluent_icons/LICENSE).
