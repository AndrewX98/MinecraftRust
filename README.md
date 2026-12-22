# MinecraftRust : Rust Minecraft Bedrock Launcher

Pure-Rust launcher for Minecraft Bedrock on Linux, with built-in version/instance management (APK import, version catalog/downloader, update check, isolated profiles). 100% Rust : no C++, no cmake, no external build tools. Loads to main menu.

## Platform & Support

* **Linux x86_64 is the primary supported platform** (game loads to main menu; mouse and keyboard work).
* **macOS arm64 has experimental support.** Using GitHub Actions, I can build and link the macOS client on Apple toolchains and launch the real game under the Apple Software Renderer (CPU OpenGL), which verifies the Rust loader, JNI, and graphics stack through rendering the Bedrock login screen. I don't own a Mac, so hardware GPU rendering, full gameplay/input, audio, and Intel macOS still need testing. Help from anyone with Mac hardware is very welcome. See `docs/PORT_MACOS.md`.
* **Xbox services are partially integrated, meaning multiplayer isn't available yet.** Sign-in runs as a PlayFab guest; online features are disabled.

## Architecture

**14 Rust crates** : a single pure-Rust binary, no C++ compilation.

| Crate | Role |
|-------|------|
| **client** | Main binary : eglut (X11/EGL windowing), FakeEGL, CorePatches, JNI dispatch, event loop, FakeLooper |
| **libc-shim** | Pure Rust libc replacement symbols (FILE\*, pthreads, sockets, mmap, etc.) |
| **linker** | Pure Rust ELF linker : the only loader for `libminecraftpe.so` and stub libs |
| **libjnivm-sys** | Pure Rust JNI VM (full JNIEnv vtable) |
| **corelib** | Core game loading, hook injection, patching, mod loader |
| **util** | Base64, arg parser, file utils, logging, properties |
| **apkinfo** | APK/AndroidManifest.xml parsing |
| **axml-parser** | Binary XML (AXML) parser for Android manifests |
| **simple-ipc** | Pure Rust IPC client/server over Unix sockets |
| **daemon-utils** | Pure Rust daemon launcher utilities |
| **msa-daemon-client** | Pure Rust MSA authentication daemon client |
| **cll-telemetry** | Pure Rust telemetry/eventing client |
| **common** | Shared types for launcher daemon/client protocols |
| **minecraft-imported-symbols** | Game symbol constants and auto-generated arrays |

* **Single Rust JNI VM** (`libjnivm-sys`) : handles all game JNI dispatch and class registration.
* **Single Rust ELF linker:** loads stub libs, `libc.so`, and `libminecraftpe.so` with full ELF relocation.

See `docs/ARCHITECTURE.md`.

## Requirements

* **Rust nightly** (e.g. `1.99.0-nightly`) : required for unstable features (`c_variadic`, etc.)
* System libraries: `libstdc++`, `pthread`, `dl`, `m`, `z`, `GL`, `EGL`, `curl`, `crypto`, `ssl`, `SDL2`, `pulse(-simple)`, `X11`, `evdev`, `png`, `udev`
* Extracted Minecraft Bedrock APK (via the built-in `import`/`download` commands or mcpelauncher-manifest tools)
* Runtime data: `libsqliteX.so` and `gamecontrollerdb.txt` bundled in `runtime/` (auto-selected by game version/arch)

## Build

```bash
cargo build -p client
```

No cmake, no external build tools : Rust is the only dependency.

## Usage

```
Launch options
-h  --help            Show help information (also lists management subcommands)
-dg --game-dir       Directory with the game and assets
-dd --data-dir       Launcher data dir (with -i: the data root holding instances/)
-dc --cache-dir      Directory to use for cache
-i  --instance       Launch an instance/profile by name (auto-creates from -dg)
   --runtime-dir     Override runtime library root (lib/<abi> layout)
-v  --version        Print version info
-sw --software-rendering  Force CPU-only software OpenGL rendering (llvmpipe on Linux, Apple Software Renderer on macOS)
-m  --mods           Additional mod directories, comma-separated
```

```bash
# quick start with an existing extracted dir
timeout 25 ./target/debug/client -dg /path/to/extracted/minecraft

# force CPU-only software OpenGL (Linux llvmpipe / macOS Apple Software Renderer)
./target/debug/client -dg /path/to/extracted/minecraft --software-rendering

# with explicit data/cache dirs
./target/debug/client \
  -dg /path/to/extracted/minecraft \
  -dd ~/.local/share/mcpelauncher \
  -dc ~/.cache/mcpelauncher
```

If `-dd`/`-dc` are omitted, defaults are the XDG directories (`~/.local/share/mcpelauncher/`, `~/.cache/mcpelauncher/`).

`libsqliteX.so` and `gamecontrollerdb.txt` are searched via `DEV_EXTRA_PATHS` relative to `runtime/` in the project root. Both bundled in-tree.

## Version & instance management

The client also manages versions and profiles itself (no external downloader/unzip or C++ manager needed):
downloading and extracting APKs is pure Rust (`reqwest` + `zip`), and version metadata is read directly
from each APK's binary `AndroidManifest.xml`.

```bash
# list versions from the mcpelife.com catalog (cached 24h in <data dir>/versions.json)
./target/debug/client versions [--refresh] [--pages N] [--json]

# download + extract a version, and create/update an instance for it
./target/debug/client download latest
./target/debug/client download 26.71 --arch x86_64 --instance survival

# import APK(s) you already have (base + optional config split APKs)
./target/debug/client import ~/Downloads/minecraft-1.26.71.1-x86_64.apk --instance one-block
# custom extracted dir name instead of the manifest versionName:
./target/debug/client import game.apk --name my-version

# list instances and installed extracted versions (with manifest versions + ABI)
./target/debug/client instances [--json]
./target/debug/client instance create <name> --from <extracted-dir|installed-version>
./target/debug/client instance show <name> [--json]
./target/debug/client instance remove <name>

# compare the latest catalog version against installed versions
./target/debug/client update-check [--refresh] [--json]

# launch an instance (creates it from -dg or an installed version when missing)
./target/debug/client -i survival
```

* **APK import**: `import` parses `versionName` / `versionCode` / `package` from the manifest, extracts with
  zip-slip protection into `~/.local/MinecraftLauncher/extracted/<name>/`, and skips extraction if the same
  release is already there (`--force` re-extracts). Multiple APKs are merged into one extracted directory.
* **Downloader**: `download` resolves the catalog post page, picks the build for `--arch` (default: host ABI,
  preferring the normal build over "Without music"/"Clone" variants), streams the APK to the cache dir
  (`~/.local/MinecraftLauncher/apks/`), verifies it is a readable APK (and `sha256` when provided), then extracts it
  to `~/.local/MinecraftLauncher/extracted/<version>/`.
* **Instances / profiles**: each instance lives in `<data dir>/instances/<name>/` with `instance.json`, and has
  isolated `data/` (settings, tokens, worlds, packs) and `cache/` directories while sharing the extracted game
  files. `instance.json` records the version, manifest version/code, ABI, game dir, data/cache dirs, optional
  `--runtime-dir`, `created_at` and `last_played`. `-i <name>` launches it; if it does not exist yet,
  `-i <name> -dg <dir>` creates it from that game dir, or `-i <installed-version>` creates it from the matching
  extracted version. With `-i`, `-dd` selects the launcher data root (`instances/`).
* **Update check**: `update-check` refreshes the cached catalog when stale (or with `--refresh`) and compares the
  latest release against extracted versions and their manifest versions.
* **Runtime auto-selection**: on launch the client picks `lib/<host-abi>` runtime libs (e.g. `x86_64` or
  `arm64-v8a`) from the first matching root, trying a version-specific overlay `<root>/<version>` before the
  generic root: `--runtime-dir`, `<game>/runtime`, `<data>/runtime`, default XDG `<data>/runtime`, workspace/dev
  `runtime/`, executable-relative `runtime/`, then `./runtime`. The selected root is prepended to the data search
  path (so `libsqliteX.so` and `gamecontrollerdb.txt` resolve from it) and logged as
  `runtime: selected <root> for version '<v>' abi '<abi>'`. It warns when the extracted game only ships a
  different ABI. The per-instance `runtime_dir` overrides the search when set.
* **Directories**: extracted versions default to `~/.local/MinecraftLauncher/extracted/` (override with
  `MCPELAUNCHER_EXTRACTED_DIR`), APK cache to `~/.local/MinecraftLauncher/apks/` (override with
  `MCPELAUNCHER_APK_DIR`), and the version database / instances to `<launcher data dir>/`
  (`~/.local/share/mcpelauncher/` by default, or `--data-dir`/`-dd`).
* `client help` or `client --help` prints the launch flags plus all management subcommands.

## Status

* On Linux: game loads to main menu (loading bar 100%, main menu renders)
* Works with Minecraft Bedrock up to **26.71** (tested with 26.71 and 1.26.20)
* On Linux: mouse (relative mode, pointer lock, cursor hide) and keyboard fully working
* On macOS arm64: experimental, reaches and renders the Bedrock login screen under the Apple Software Renderer in CI
* Version manager: pure-Rust APK import/extraction, mcpelife.com catalog + downloader, `update-check`, per-instance data/cache profiles, and game-version/arch runtime library auto-selection (`versions`, `instances`, `instance`, `download`, `import`, `-i`)

## Credits

This project builds on the work of the [mcpelauncher-manifest](https://github.com/minecraft-linux/mcpelauncher-manifest/) project by ChristopherHX and contributors, which made Minecraft Bedrock on Linux viable.

## Documentation

All docs live in `docs/`:

| Document | Description |
|----------|-------------|
| `ARCHITECTURE.md` | High-level architecture, crate layout, two-VM coexistence, single Rust linker |
| `JNI_VM.md` | JNI VM architecture, class registration |
| `STARTUP_FLOW.md` | Startup sequence from main() to game thread, step by step |
| `PORT_MACOS.md` | macOS port status, CI verification, and remaining work |
