<p align="center"><img src="docs/brand/folderfox-512.png" width="96" alt="Логотип FolderFox"></p>

<h1 align="center">FolderFox</h1>

<p align="center"><b>Быстрый нативный файловый менеджер для Windows и Linux, который не тормозит.</b><br>
Написан на Rust с GPU-рендерингом <a href="https://www.gpui.rs/">GPUI</a> — две панели, предпросмотр, встроенный Git, карта диска и облака в одном приложении.</p>

<p align="center">
  <a href="https://github.com/kitsuneorg/folderfox/releases/latest"><img src="https://img.shields.io/github/v/release/kitsuneorg/folderfox?label=version&color=e5714a" alt="Последний релиз"></a>
  <a href="https://github.com/kitsuneorg/folderfox/stargazers"><img src="https://img.shields.io/github/stars/kitsuneorg/folderfox?style=flat&label=stars&color=e5714a" alt="Звёзды GitHub"></a>
  <a href="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml"><img src="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml/badge.svg" alt="Сборка"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-e5714a" alt="Windows 10 и 11">
  <img src="https://img.shields.io/badge/Linux-x86__64-e5714a" alt="Linux x86_64">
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

| Система | Пакет | Где взять |
| --- | --- | --- |
| **Windows** | Установщик (рекомендуется) | [Последний релиз на GitHub](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64-setup.exe`, `*-windows-arm64-setup.exe`) |
| **Windows** | Портативный ZIP | [Последний релиз на GitHub](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64.zip`, `*-windows-arm64.zip`) |
| **Linux** | Архив / установщик | [Последний релиз на GitHub](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-linux-x64.tar.gz`, `*-linux-arm64.tar.gz`) |
| **Linux** | DEB / RPM | [Последний релиз на GitHub](https://github.com/kitsuneorg/folderfox/releases/latest) (`*.deb`, `*.rpm` для x64 и arm64) |
| **Linux** | AppImage | [Последний релиз на GitHub](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-x86_64.AppImage`, `*-aarch64.AppImage`) |

[Все релизы и контрольные суммы](https://github.com/kitsuneorg/folderfox/releases) · [Подробности установки](#установка)

</div>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>GPU</h3>Rust + GPUI рендеринг<br><sub>плавно на 100 000+ файлах</sub></td>
    <td align="center" width="25%"><h3>213+</h3>языков кода, PDF, Office,<br>RAW, 3D и видео в превью</td>
    <td align="center" width="25%"><h3>6</h3>облачных протоколов<br><sub>S3, SFTP, FTP, WebDAV, Immich, Cloudreve</sub></td>
    <td align="center" width="25%"><h3>0</h3>телеметрии, аккаунтов и рекламы<br><sub>MIT open source · SHA-256 и аттестации</sub></td>
  </tr>
</table>

## Зачем FolderFox

- **Интерфейс никогда не зависает.** Чтение папок, сортировка, иконки, миниатюры, индексация диска, Git и копирование файлов работают вне UI-потока. Медленная сетевая папка или каталог на 100 000 файлов не блокируют окно.
- **Сделан для быстрой работы с файлами.** Вкладки, две панели (`Ctrl+\`), перенос F5/F6, обмен и синхронизация панелей (`Ctrl+U`, `Alt+O`), пакетное переименование, сравнение папок и своя очередь операций с паузой, диалогом конфликтов и надёжным Undo.
- **Бережное отношение к данным.** Файлы записываются атомарно через временные имена, при переносе сверяются метаданные и SHA-256 до удаления оригинала, а тяжёлые декодеры предпросмотра изолированы в отдельном процессе-воркере.
- **Естественно встроен в систему.** На Windows: контекстное меню Проводника, Корзина, перетаскивание наружу через OLE, телефоны по MTP и опциональная замена Проводника. На Linux: корзина freedesktop, системный буфер обмена, монтирование USB и системный диалог выбора файлов `xdg-desktop-portal`.

## Главное в деле

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/dual-ru.png" alt="Две панели с предпросмотром Markdown"><br>
      <b>Две панели и живой предпросмотр</b><br>
      Работайте с двумя папками рядом: копирование F5/F6, сравнение папок и мгновенный предпросмотр Markdown, кода, PDF, Office и 3D.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/tiles-ru.png" alt="Плитка и значки с предпросмотром фото"><br>
      <b>Медиа и режимы просмотра</b><br>
      Таблица, Список, Плитка, Сетка, Колонки и Лента фото с плавным масштабом, поддержкой RAW/JXL/AVIF/HEIC/PSD/Figma, лупой и плеером mpv.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/git-ru.png" alt="Окно Git: история с графом веток и diff коммита"><br>
      <b>Встроенный Git-клиент</b><br>
      Статусы файлов прямо в списке, история с графом веток, двухколоночный diff, индексация по файлам и фрагментам, blame, stash, теги, worktree и конфликты.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/disk-ru.png" alt="Анализ диска: интерактивная карта занятого места"><br>
      <b>Интерактивный анализ диска</b><br>
      Мгновенно находите, чем занято место: карта treemap и кольцевая диаграмма (`Ctrl+Alt+U`), фильтры, поиск дубликатов и безопасная очистка.
    </td>
  </tr>
</table>

## Возможности

### Навигация и рабочее пространство
- **Вкладки и две панели** (`Ctrl+\`), перетаскиваемые разделители, общие или **свои вкладки у каждой панели**, **разделение экрана перетаскиванием вкладки к краю** или вынос в новое окно, **Открыть в новой вкладке** (`Ctrl+Enter`), **Поменять панели местами** (`Ctrl+U`), **Открыть в другой панели** (`Alt+O` / `Ctrl+Alt+Enter`).
- **Быстрый переход (`Ctrl+P`)** к недавним и закреплённым папкам; **`/`** / **`Ctrl+L`** переводит фокус в адресную строку с автодополнением по Tab, **историей ввода (`↑`/`↓`)** и **поиском по маске** (`*.jpg`, `*invoice*`); **Палитра команд (`Ctrl+Shift+P` / `Ctrl+K`)** для любой команды.
- **Боковая панель:** быстрый доступ или дерево папок, **полоса иконок рабочих пространств**, **сворачиваемые группы закладок** (`Ctrl+D`), фильтры по тегам (`tag:` / `тег:`) с подсветкой при наведении, диски со свободным местом и **скрытием дисков**, **индикатор непустой Корзины** с пунктом *«Очистить корзину»*, флешки (монтирование и извлечение), MTP-устройства, сеть и компактная панель инструментов.
- **Один экземпляр, восстановление сессии и экономия памяти:** вкладки, панели, вид и размеры сохраняются между запусками; внешние папки открываются в работающем окне; при сворачивании в трей останавливаются фоновые воркеры превью и очищаются кэши миниатюр/GPU.
- **Языки и оформление:** **русский, английский, немецкий и китайский (упрощённый)** из коробки (переключение на лету в Настройках), плюс каталоги сообщества и гайды для [Тем](docs/THEMES.md), [Наборов иконок](docs/ICONS.md), [Языков](docs/LANGUAGES.md) и [Плагинов](docs/PLUGINS.md).

### Файлы и операции
- **Своя очередь операций:** SSD-адаптивное параллельное копирование мелких файлов и CoW-клонирование (`FICLONE`) на Linux, скорость, прошедшее и оставшееся время, пауза, отмена, диалог конфликтов (*Заменить / Пропустить / Оставить оба* + *для всех*), атомарная запись `.part` и проверка копии при междисковом переносе.
- **Отмена и повтор (`Ctrl+Z` / `Ctrl+Shift+Z`):** независимые стеки по окнам с FIFO-выполнением; отмена копирования проверяет неизменность файлов до отправки в корзину.
- **Удобное выделение и быстрое создание:** мультивыделение, быстрый набор имени, **Инвертировать выделение (`Ctrl+Shift+I`)**, **Выделить с тем же расширением (`Ctrl+Shift+E`)**, **Копировать путь (`Ctrl+Shift+C`)**, **Копировать имена**, **мгновенное переименование в списке** при создании папки/файла и **создание вложенных путей** (`a/b/c.txt` за один шаг), массовое снятие MOTW на Windows и **Полка** (сбор файлов из разных папок и перенос одним кликом).
- **Архивы как папки:** просмотр `zip`, `7z`, `rar`, `iso/udf`, `tar` (`.gz/.zst/.xz/.bz2`) и многотомных `.001` с колонкой сжатого размера и коэффициента сжатия; **перетаскивание файлов прямо из архивов во внешние приложения**; создание и изменение `zip`, `7z` и `tar` (`Alt+F5`), распаковка (`Alt+F9`).
- **Пакетное переименование (`Ctrl+Shift+R`):** шаблоны `{name}`, `{ext}`, `{n:3}`, `{date}`, `{parent}`, поиск/замена (включая regex), регистр и предпросмотр.
- **Встроенные инструменты во вкладках:** **Сравнение панелей (`Ctrl+Shift+D`)**, **Сравнение файлов** (двухколоночный и единый diff с подсветкой синтаксиса и безопасным копированием фрагментов), **Быстрое сравнение** (размер/дата + проверка SHA-256), **Поиск дубликатов**, **Автоорганизатор**, **Конвертер файлов** (документы, изображения, аудио/видео через Craft и ffmpeg) и передача по сети **LocalSend**.

### Предпросмотр (`Alt+P`) и DirectLook (`Space`)
- **Изображения:** PNG, JPEG, **анимированные GIF и WebP**, **JPEG XL, AVIF, HEIC, JPEG 2000**, EXR, HDR, DDS, TGA, **SVG**, **PSD/PSB**, **RAW** с камер и макеты **Figma / FigCraft** — декодируются в изолированном воркере, с лупой.
- **Документы и код:** **PDF** (листание страниц `←`/`→` и `PgUp`/`PgDn`, `.ai`), **Word / PowerPoint / Excel / OpenDocument**, **Markdown**, **подсветка 213+ языков** (в изолированном воркере) и потоковое чтение огромных логов.
- **Видео, аудио и 3D:** встроенный плеер **mpv** (перемотка, громкость, обложки и теги из воркера), интерактивный просмотр **3D-моделей (STL, OBJ, PLY, 3MF, glTF/GLB, STEP)**, образцы шрифтов, метаданные EXE/DLL и живой подсчёт веса папок.

### Поиск, облака и плагины
- **Единый поиск (`Ctrl+F` / `Ctrl+E`):** быстрое переключение режимов **Файлы**, **параллельный поиск по содержимому** (текст, Office и отменяемый PDF) и **поиск по диску** через собственный триграммный индекс, [Everything](https://www.voidtools.com/) (Windows), `plocate` (Linux) или `fzf`.
- **Облака и серверы как папки:** **S3**, **SFTP** (алиасы, ключи и `ProxyJump` из `~/.ssh/config`), **FTP/FTPS**, **WebDAV / Nextcloud**, **Immich** и **Cloudreve** (редактирование на месте и проверка подключения), плюс SMB/NFS/GVfs/sshfs и **статусы облачной синхронизации Windows** (OneDrive / Google Drive / iCloud / Dropbox: закрепление и освобождение места).
- **Подписанные плагины** (Настройки → Плагины): изолированные модули с проверкой криптоподписи перед каждым запуском. Доступны **Загрузчик** (HTTP, yt-dlp, gallery-dl, торренты через aria2 с последовательным стримингом, расширение для браузера и вкладка «Загрузки» `Ctrl+J`) и **Умный поиск** (локальный мультимодальный поиск по смыслу на EmbeddingGemma 2 + `llama.cpp`, WAL с CRC32, встроен в `Ctrl+P`).

### Windows и Linux

| Возможность | Windows | Linux |
| --- | :---: | :---: |
| Две панели, вкладки, режимы, фильтры, группировка | ✅ | ✅ |
| Очередь операций, архивы, сравнение, пакетное переименование, Git, анализ диска | ✅ | ✅ |
| Предпросмотр (фото, PDF, Office, код, 3D, видео, аудио) | ✅ | ✅ |
| Системные иконки и миниатюры | ✅ | freedesktop thumbnailers |
| Контекстное меню | Проводник + FolderFox | Своё меню FolderFox |
| Системный буфер обмена файлов | ✅ | Встроенный помощник / `wl-clipboard` / `xclip` |
| Перетаскивание наружу в другие приложения | ✅ (OLE) | Wayland external drag |
| Корзина (`trash:///`) | ✅ | ✅ (freedesktop) |
| Поиск по диску | Свой индекс, Everything, fzf | Свой индекс, plocate, fzf |
| MTP-устройства (телефоны, камеры) | ✅ (нативно) | через GVfs |
| Флешки и съёмные диски | Как обычные диски | Монтирование и извлечение (`udisksctl`) |
| Системный диалог «Открыть / Сохранить» | Опциональный COM-диалог | `xdg-desktop-portal` |
| Статус облачной синхронизации (OneDrive / Google Drive / iCloud) | ✅ (CFAPI: закрепить / освободить место) | — |

## Установка

### Windows
Из [релизов GitHub](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`folderfox-vX.Y.Z-windows-x64-setup.exe`** — установщик. Ставится для текущего пользователя (без прав администратора) или для всех, опционально добавляет ярлык, пункт *«Открыть в FolderFox»*, замену Проводника (при удалении всё аккуратно возвращается) и `libmpv`.
- **`folderfox-vX.Y.Z-windows-x64.zip`** — портативная версия. Распакуйте и запустите `folderfox.exe`.

### Linux
- **`folderfox-vX.Y.Z-linux-x64.tar.gz`** — распакуйте и запустите `./folderfox`, либо `./install.sh` для установки в `~/.local` с ярлыком в меню.
- **`folderfox-vX.Y.Z-x86_64.AppImage`** — `chmod +x` и запуск (при наличии системного `libmpv2` плеер подхватит его автоматически).

**Зависимости на Linux:** драйвер Vulkan (`mesa-vulkan-drivers` или драйвер GPU), `libxkbcommon-x11-0`, `libwayland-client0` и `fontconfig`. Опциональные утилиты (статус виден в *Настройки → Программы*): `plocate`/`fzf`, `udisks2`, `wl-clipboard`/`xclip`, `sshfs`, `gvfs`, `xdg-utils`, `libmpv2`, `ffmpeg`.

<details>
<summary>FolderFox как системный диалог выбора файлов на Linux (xdg-desktop-portal)</summary>

FolderFox реализует `org.freedesktop.impl.portal.FileChooser`, поэтому браузеры, Electron и GTK/Qt-приложения могут открывать его вместо стандартных диалогов «Открыть / Сохранить»:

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
Убедитесь, что `WAYLAND_DISPLAY` / `DISPLAY` переданы в окружение пользовательской шины D-Bus (например, `dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`).

</details>

## Клавиши

Любое сочетание можно переназначить в **Настройках (`Ctrl+,`)**. Основные:

| Клавиши | Действие |
| --- | --- |
| **Enter** / двойной клик | Открыть |
| **Ctrl+Enter** | Открыть папку в новой вкладке |
| **Backspace** / **Alt+↑** | Папка выше |
| **Alt+← / Alt+→** | Назад / вперёд |
| **Ctrl+\\** · **Tab** · **Ctrl+U** | Две панели · другая панель · поменять панели местами |
| **Alt+O** · **Ctrl+Alt+Enter** | Синхронизировать другую панель · открыть папку в другой панели |
| **F5 / F6** | Копировать / переместить в другую панель |
| **F2** · **Ctrl+Shift+R** | Переименовать · пакетное переименование |
| **Ctrl+A** · **Ctrl+Shift+I** · **Ctrl+Shift+E** | Выделить всё · инвертировать · с тем же расширением |
| **Ctrl+F** · **Ctrl+E** · **Ctrl+P** | Фильтр · поиск по диску · быстрый переход |
| **Ctrl+Shift+P** / **Ctrl+K** | Палитра команд |
| **Alt+P** · **Space** | Панель предпросмотра · DirectLook |
| **Ctrl+Alt+G** · **Ctrl+Alt+U** | Окно Git · анализ диска |
| **Ctrl+Z** / **Ctrl+Shift+Z** | Отменить / повторить |

<details>
<summary>Все сочетания по умолчанию</summary>

| Клавиши | Действие |
| --- | --- |
| Enter / двойной клик | Открыть |
| Клик, Ctrl+клик, Shift+клик | Выделить, добавить, диапазон |
| Shift+стрелки / Home / End / PgUp / PgDn | Расширить выделение |
| Ctrl+A / Ctrl+Shift+I / Ctrl+Shift+E / Esc | Выделить всё / инвертировать / с тем же расширением / снять |
| Правый клик, Shift+F10, Menu | Контекстное меню |
| Backspace, Alt+↑ | Папка выше |
| Alt+← / Alt+→ | Назад / вперёд |
| F2 / Ctrl+Shift+R | Переименовать / пакетное переименование |
| Ctrl+Shift+N | Новая папка |
| Alt+F5 / Alt+F9 | Создать архив / распаковать в папку |
| Alt+Enter | Свойства |
| Del / Shift+Del | В корзину / удалить навсегда |
| Ctrl+C / Ctrl+X / Ctrl+V | Копировать / вырезать / вставить |
| Ctrl+Shift+C | Копировать путь |
| Ctrl+Z / Ctrl+Shift+Z | Отменить / повторить |
| Ctrl+H | Скрытые файлы |
| F5, Ctrl+R | Обновить (в двух панелях F5 копирует в другую панель) |
| F6 | Переместить в другую панель |
| Ctrl+\\ / Tab / Ctrl+U / Alt+O / Ctrl+Alt+Enter | Две панели / другая панель / поменять местами / синхронизировать / открыть в другой |
| Ctrl+Shift+D | Сравнить панели |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T | Новая вкладка / закрыть / вернуть закрытую |
| Ctrl+Enter / Ctrl+Shift+Enter | Открыть в новой вкладке / открыть в новом окне |
| Ctrl+Tab / Ctrl+Shift+Tab | Следующая / предыдущая вкладка |
| Ctrl+L, Alt+D, / | Адресная строка |
| Ctrl+P / Ctrl+Shift+P / Ctrl+K | Перейти к папке / палитра команд |
| Ctrl+D | Закрепить папку |
| Ctrl+F / Ctrl+Shift+F | Фильтр / фильтры и группировка |
| Ctrl+E | Поиск по диску |
| Ctrl+J | Вкладка «Загрузки» |
| Alt+P / Space | Предпросмотр / DirectLook |
| Ctrl+Shift+S | Размеры папок |
| Ctrl+Alt+G / Ctrl+Alt+U / Ctrl+Alt+S / Ctrl+Alt+K | Git / Анализ диска / Полка / Облака |
| F4, Ctrl+` | Терминал здесь |
| Ctrl+колесо | Масштаб вида |
| Ctrl+= / Ctrl+- / Ctrl+0 | Масштаб интерфейса |
| Ctrl+F6 / Ctrl+Shift+F6 | Следующая / предыдущая область фокуса |
| Ctrl+, | Настройки |

</details>

## Настройки и хранение данных

Настройки хранятся в `%APPDATA%\FolderFox\` (Windows) и `~/.config/FolderFox/` (Linux): `session.json`, `keymap.json`, `appearance.json`, `preview.json`, `general.json`, `clouds.json`, `downloads.json`, `themes/*.json`, `i18n/*.json`. В Настройках доступны экспорт/импорт и портативный режим.

## Сборка

```sh
cargo build --release --locked
cargo build --release --locked --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target
```

- **Windows:** Rust с MSVC (`x86_64-pc-windows-msvc`) → `target/release/folderfox.exe`.
- **Linux:** пакеты `pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libx11-xcb-dev libxcb1-dev`.
- **Тесты:** `cargo test --workspace --locked` и `cargo test --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target --locked` (запускаются в CI на Windows и Linux перед каждым релизом).
- **Инструменты разработчика** (тестовые данные, Tracy, dhat, valgrind): [docs/DEVELOPING.md](docs/DEVELOPING.md).

<details>
<summary>Устройство кода и выпуск релизов</summary>

- **Крейты workspace (`crates/`):** `folderfox-core` (доменная логика), `folderfox-archive` (zip/tar/7z/rar/iso), `folderfox-cloud` (S3, SFTP, FTP, WebDAV, Immich, Cloudreve), `folderfox-preview-worker` и `folderfox-preview-protocol` (изолированный воркер декодеров), `folderfox-localsend`, `folderfox-plugin`, `folderfox-win`, `folderfox-dialog`, `folderfox-setup`.
- **Основной крейт (`src/`):** `workspace.rs`, `pane.rs`, `fs.rs`, `ops.rs`, `ops_queue.rs`, `history.rs`, `preview.rs`, `viewers/`, `git_ui.rs`, `disk_usage.rs`, `cloud_vfs.rs`, `index.rs`, `settings.rs`, `updater.rs`.
- **Релизы:** поднять `version` в корневом `Cargo.toml`, всех крейтах workspace и отдельном `crates/folderfox-preview-worker/Cargo.toml`, обновить манифесты в `packaging/` (Flatpak, Nix, Winget, AppStream), добавить раздел `## [X.Y.Z]` в `CHANGELOG.md` / `CHANGELOG.ru.md`, закоммитить и выполнить `git tag vX.Y.Z && git push origin vX.Y.Z`. CI проверит совпадение тега с версией и опубликует сборки Windows и Linux с контрольными суммами SHA-256 и аттестациями сборки GitHub.

</details>

## Ограничения

- Создание и изменение архивов работает для `zip`, `7z` и `tar`; `rar` и `iso` открываются только для чтения (создание `.rar` требует внешний `rar`).
- MTP-устройства работают нативно на Windows и через GVfs на Linux.
- Перетаскивание файлов наружу на Linux работает под Wayland.

## Политика подписи кода (Code signing policy)

Бинарники Windows пока не подписаны Authenticode. Шаги подписи
присутствуют в рабочем процессе GitHub Actions, но выключены, пока не
настроен сервис подписи, поэтому Windows может показать предупреждение
о неизвестном издателе при первом запуске.

Каждый релизный файл собирается рабочим процессом GitHub Actions этого
репозитория из тегированных исходников и публикуется с контрольными суммами
SHA-256 и аттестациями происхождения сборки GitHub. Сторонние бинарники в
комплекте (`libmpv-2.dll`) поставляются в том виде, в каком их публикуют
авторы.

## Приватность (Privacy)

В FolderFox нет телеметрии — приложение никуда не отправляет данные о вас или ваших файлах. Сетевые обращения происходят только в следующих случаях:

- проверка обновлений: релизы этого репозитория на GitHub (или указанное вами зеркало), отключается в *Настройки → Система и интеграция*;
- серверы, добавленные вами вручную: облачные аккаунты, SFTP/FTP/WebDAV, сетевые папки, LocalSend (выключен по умолчанию);
- программы, скачиваемые вами в *Настройки → Программы*: `libmpv`, `ffmpeg` и `fzf` из их релизов на GitHub;
- установленные вами плагины: пакет и подписанный список версий загружаются из релизов этого репозитория на GitHub; при включённом автообновлении список проверяется раз в сутки. Плагин «Загрузчик» обращается только по указанным вами ссылкам и скачивает `yt-dlp` и Deno с GitHub, а `gallery-dl` с Codeberg; в Windows он также скачивает `aria2` с GitHub, а в Linux использует системный `aria2c`. Плагин «Умный поиск» скачивает веса EmbeddingGemma 2 с Hugging Face и бинарники `llama.cpp` с GitHub только по вашему действию (загрузка модели или индексация); вся индексация и поиск работают локально;
- опциональный каталог сообщества (`kitsuneorg/folderfox-community`):
  только при открытии каталога тем, иконок или языков в *Настройках*
  приложение загружает индекс и выбранный вами файл с
  `raw.githubusercontent.com/kitsuneorg/folderfox-community`, а отправленная
  вами тема уходит на сервер приёма тем проекта, который открывает pull
  request в `kitsuneorg/folderfox-community`.

Расширение для браузера отправляет ссылки только локальному FolderFox на этом компьютере. Список файлов и кнопка поверх видео выключены по умолчанию и хранятся только в памяти браузера до закрытия вкладки.

## Лицензия

[MIT](LICENSE)
