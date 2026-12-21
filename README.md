# windows-gunk-decimator (`wgd`)

A single-file, **< 5 MB** native Windows disk cleaner built with **Rust + `windows-sys` (`microsoft/windows-rs`, raw Win32 API)**.

See [BLUEPRINT.md](BLUEPRINT.md) for the full research findings, architecture, Hard Blocklist specification, and roadmap.

## Key Features

- **Tiny Native Binary:** Single `.exe` (~0.8 MB release build) using raw Win32 + Common Controls v6 (`SysListView32`, `SysTreeView32`, `msctls_progress32`, `msctls_statusbar32`), embedded custom `.ico` icon, dark-mode theme support (auto-detected + manual toggle), column sorting, and right-click context menu — zero Electron/Tauri/WebView overhead.
- **Transparent Native UI:**
  - Inline size bars and color-coded tiers in the results list, with a text and category filter. Filters and sorting never change which items are checked.
  - Free-space gauge per fixed drive, with the projected gain of the checked items.
  - Live activity line that names the running operation and engine path.
  - Collapsible read-only **Directory Inspector** tree with the folder sizes of the selected row.
  - Dialogs for rule pack import with a Hard Blocklist audit, the ignore list, the cleanup history, and a read-only WSL `.vhdx` repack guide.
- **Fast Windows-Native Engine:**
  - Parallel directory enumeration via `ntdll!NtQueryDirectoryFileEx` (256 KB aligned buffer) with automatic fallback to `FindFirstFileExW` (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`) and `rayon`.
  - Optional elevated `$MFT` streaming fast-path (`ntfs-reader`) for whole-drive Large Folder Radar with automatic Win32 parallel fallback.
  - Parallel bottom-up deletion using extended-length `\\?\` paths (handles reserved DOS names like `NUL` and >260-char paths) and `SetFileInformationByHandle(FileDispositionInfoEx)` with `FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE` plus graceful fallback.
  - Never recurses into symlinks or directory junctions (`FILE_ATTRIBUTE_REPARSE_POINT`).
  - Gracefully skips locked/in-use files and logs counts + error samples without aborting the batch.
  - Opt-in WSL cache cleanup runner (`[WSL Cleanup...]`) with dual confirmations, Dry Run preview, and live output streaming (never deletes `.vhdx`).
- **Hybrid Rule Bank + 3 Smart Resolvers:**
  - Embedded default rules (`rules/default_rules.toml`) + optional external override file (`wgd-rules.toml` next to `wgd.exe`, or in `%LOCALAPPDATA%\wgd` if that folder is not writable).
  - **Shallow Signature Discovery** (depths 1–4 in `%LOCALAPPDATA%`, `%APPDATA%`, and `%LOCALAPPDATA%\Packages\*\LocalState`) for `*-updater`, `EBWebView`, `webview2`, `CefCache`, `CachedExtensionVSIXs`, `CachedData`, `Crashpad`, and safe Chromium/Electron cache subdirs.
  - **`keep_newest` Version Resolver:** SemVer + active symlink/junction-aware pruning for older CLI/tool versions.
  - **On-Demand Read-Only Large Folder Radar:** Time-capped parallel scan finding unknown folders > 500 MB (double-click to open in Explorer; never auto-checked).
- **Safety First:**
  - **Code-Enforced Hard Blocklist** always wins over embedded rules, external overrides, and discovery (`pagefile.sys`, `hiberfil.sys`, `swapfile.sys`, `*.vhdx`, `C:\Windows\Installer`, `C:\ProgramData\Package Cache`, browser `Cookies`/`Login Data`/`Web Data`/`Bookmarks`/`IndexedDB`/`Local Storage`/`Sessions`/`Service Worker\Database`, MSIX `LocalCache` user data, `OneDrive\ListSync`, `.claude\projects`, `.codex\sessions`, `.t3\userdata\state*`, `.t3\userdata\providers\antigravity`, `.cargo\bin`, `%USERPROFILE%\node_modules`, `.gather` DB/config, system roots).
  - **Dry Run (Preview)** is checked by default in the GUI; real deletion always requires explicit confirmation.
  - **Elevation Safety:** Launches unprivileged (`asInvoker`) for friction-free scanning; `[Restart as Admin]` relaunches via UAC with `--user-profile` forwarding so the original interactive user's profile is targeted.
  - **Service Hook Safety:** Safely stops only running `wuauserv`/`bits` services for Windows Update cache cleanup and restores them explicitly on both success and error paths.

## Build & Test

```powershell
# Run isolated temp-fixture unit & integration tests (never touches real user files or services)
cargo test

# Build size-optimized release binary
cargo build --release
```

## Usage

```powershell
# Launch native Win32 GUI
.\target\release\wgd.exe

# Read-only CLI scan (never deletes files)
.\target\release\wgd.exe --scan-only
.\target\release\wgd.exe --scan-only --json

# Read-only Large Folder Radar (> 500 MB)
.\target\release\wgd.exe --radar C:\Users\You

# Read-only rule pack audit against the Hard Blocklist (exit code 1 if a target is blocked)
.\target\release\wgd.exe --audit-rules | Out-String
.\target\release\wgd.exe --audit-rules .\wgd-rules.toml --json | Out-String
```
