# Developing FolderFox

## Plugins

FolderFox plugins are out-of-process JSON-lines programs. The wire protocol
crate is `crates/folderfox-plugin`; the host runtime and local Developer Mode
live in `src/plugins.rs`, and the settings UI in `src/plugins_ui.rs`. See
[PLUGINS.md](PLUGINS.md) for the manifest reference, protocol messages,
preview/columns/VFS bridges, local sideloading, and the community PR checklist.

## Test data (`dev` feature)

```
cargo run --features dev -- --test-data [DIR]
```

Generates a sandbox (default: `<temp dir>/folderfox-testdata`) and opens it. It
holds every previewable type, broken files, awkward names (Cyrillic, emoji,
240 characters, case collisions, trailing dots), a 30-level tree, a folder with
10 000 files, a sparse 5 GB file, a 30 MB log, symlinks (file, folder, broken,
loop), a read-only file and a git repository with ignored files.

Regenerating wipes only a folder that contains the `.folderfox-testdata` marker;
any other non-empty folder is refused. In a `dev` build the action "Создать
тестовые данные" (no default key, see Settings > Keys) does the same in the
running app and opens the folder in the active pane. Without the feature none
of this is compiled. Note: with `--test-data` the saved session is not restored.

## Profiling with Tracy (`profile` feature)

```
cargo run --profile profiling --features profile
```

The `profiling` build profile is release with symbols and line tables kept:
the plain release build is stripped, and Tracy then shows every sampled
function and call stack as "unknown". Zones are placed with
`prof_scope!("name")` (a no-op without the feature) in `fs::list_dir`,
preview loading and pane rendering. Start a Tracy profiler (the version
matching the `tracy-client` crate that `profiling` pulls in, currently 0.18) and
connect to the running app.

Sampling (the "Statistics" view with every function, not just zones) needs
permission to read performance counters: on Linux run as root or set
`sudo sysctl kernel.perf_event_paranoid=-1` for the session; on Windows run
the app as administrator.

## Heap profile (`dhat-heap` feature)

```
cargo run --release --features dhat-heap
```

`dhat` replaces the global allocator. Quit the app normally; `dhat-heap.json`
is written to the working directory. Open it in the DHAT viewer
(`dh_view.html` from the Valgrind distribution or the online viewer).

## Leaks with valgrind (Linux)

```
scripts/valgrind.sh [args]
```

Builds a debug binary and runs it under `valgrind --leak-check=full`; the
report goes to `valgrind.log`. It is very slow. `scripts/valgrind.supp` hides
known noise from GPU drivers, fontconfig and the display libraries; extend it
with `--gen-suppressions=all` when new foreign reports show up.

## Debug log (`FOLDERFOX_DEBUG=1`)

File operations, drags and drops are logged to stderr. A Windows release
build has no console, so the same lines are also appended to
`%TEMP%\folderfox-debug.log`.

## Frame times (`dev` feature)

`--features dev` shows a badge in the status bar: frames per second, the
whole frame time (render + layout + paint; under 5 ms means 200+ fps),
element tree time, `list_dir` calls per second and memory. With
`FOLDERFOX_PERF_LOG=1` the same numbers go to stderr once a second, plus the
time of each named part of the frame (`perf::part`: workspace, pane, rows,
sidebar, tabs, toolbar, preview). `FOLDERFOX_PERF_SPIN=1` redraws the window
every frame, `FOLDERFOX_PERF_SPIN=pane` makes the active pane redraw (what
hovering rows does), so steady numbers can be read without touching the
mouse. `FOLDERFOX_NO_VIEW_CACHE=1` draws the panes and the preview uncached,
for comparing.
