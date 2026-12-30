# windows-gunk-decimator (`wgd`) — Architecture & Engineering Blueprint

> **Goal:** A single-file, <5 MB native Windows disk cleaner built in Rust with raw Win32 APIs and Direct2D (`microsoft/windows-rs`), combining deterministic safety with fast Windows-native scanning and deletion.

---

## 1. Hard Constraints & Core Principles

1. **Binary Size:** Strictly **< 5 MB** release `.exe` (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`). Target footprint: **~0.5–1.5 MB**.
2. **Native Win32 UI:** Raw Win32 via `windows-sys` + Common Controls v6 (`SysListView32`, `SysTreeView32`, `BUTTON`, `EDIT`, `COMBOBOX`). The controls are real Win32 controls with custom drawing, so keyboard, focus, and screen readers work as usual. Direct2D and DirectWrite draw the pictures; both are part of Windows. No Electron, Tauri, WebView, WinUI, GPUI, or bundled fonts.
   - Every picture must also work with GDI alone (remote session, virtual machine, lost device, Windows 10 without Mica).
   - No timer runs while nothing changes, so the idle window uses no CPU or GPU.
3. **Safety First:**
   - Always scan / dry-run first; **never** auto-delete on startup.
   - Code-enforced **Hard Blocklist** always overrides embedded rules, external overrides, and discovery results.
   - No background daemon, no persistent discovered-path cache, and no blind heuristic deletion.
   - Reparse points (symlinks/junctions) are **never** traversed during sizing or deletion.
   - Tests run exclusively on isolated synthetic temp fixtures — never against real user/system paths, real Windows services, or the network.
4. **Network:** Only the updater uses the network, only in the GUI, and only over HTTPS to GitHub. The automatic check runs at most once a day, has a visible switch, and never downloads or installs a file without a click.

---

## 2. Research Findings: Fast Windows Enumeration & Deletion

### 2.1 File Enumeration & Directory Sizing

| Method / Crate | Mechanism | Pros | Cons / Trade-offs | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `std::fs::read_dir` / `walkdir` | Sequential Win32 traversal with per-entry Rust allocations | Simple, portable | Sequential; allocates `PathBuf` per entry; slower on deep cache trees | Rejected for hot paths |
| **`FindFirstFileExW` (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`) + `rayon`** | Raw Win32 directory enumeration skipping 8.3 short names and requesting ~64 KB kernel buffers, parallelized across subtrees via work-stealing | Works both unprivileged and elevated; NTFS/ReFS/exFAT compatible; reads attributes + sizes directly from `WIN32_FIND_DATAW` (zero extra `stat` syscalls); exact control over `\\?\` paths, reparse pruning, and time budgets | Still issues directory opens per subdirectory (slower than raw `$MFT` for full 1M+ file volumes) | **Adopted (Phase 1 engine; fallback since Phase 2)** |
| `NtQueryDirectoryFile` / `Ex` (`ntdll.dll`) | Caller-managed 64–512 KB packed `FILE_ID_BOTH_DIR_INFORMATION` buffers | Lowest syscall count for huge single directories (>100k files) | Undocumented NT status codes, manual struct alignment, higher unsafe surface for modest gain over `FIND_FIRST_EX_LARGE_FETCH` | **Adopted (Phase 2, primary enumerator)** with automatic `FindFirstFileExW` fallback |
| NTFS `$MFT` / USN Journal (`ntfs-reader` `0.6.0`, `usn-journal-rs` `0.5.0`) — WizTree / Everything method | Reads raw `$MFT` or `FSCTL_ENUM_USN_DATA` directly from `\\.\C:` | Fastest possible whole-drive scan (seconds for entire disk) | Requires Administrator privileges; NTFS-only; extra binary size & memory for full-volume parent-ID graph | **Adopted (Phase 2, `ntfs-reader`)** as an optional elevated fast-path for whole-drive Radar |
| `jwalk` (`0.9.0`) / `ignore` (`0.4.35`) | Parallel `rayon` walkers (`jwalk` deprecated in favor of `dua-core`; `ignore` built for `ripgrep`) | Mature parallel walking | Extra dependency weight; `.gitignore` logic unnecessary; less direct control over Win32 `\\?\` & reparse flags | Rejected in favor of ~150-LOC custom Win32+`rayon` walker |

**Key Engineering References:**
- Microsoft Win32 Docs: `FindFirstFileExW`, `FINDEX_INFO_LEVELS::FindExInfoBasic`, `FIND_FIRST_EX_LARGE_FETCH` (`windows-sys` `0.101.0`, `microsoft/windows-rs`).
- Rust crates evaluated on crates.io: `windows-sys` (`0.101.0`), `windows` (`0.101.0`), `rayon` (`1.12.0`), `remove_dir_all` (`1.0.0`), `ntfs-reader` (`0.6.0`), `usn-journal-rs` (`0.5.0`), `ignore` (`0.4.35`), `jwalk` (`0.9.0`).

### 2.2 Fast & Safe File/Directory Deletion

| Method / Crate | Mechanism | Pros | Cons / Trade-offs | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `std::fs::remove_dir_all` | Sequential delete | Zero deps | Slow on large trees; lacks per-entry blocklist hooks, locked-file skip-and-continue accounting, and explicit `\\?\` reserved-name guarantee | Rejected |
| Shell API (`SHFileOperationW` / `IFileOperation`) | Explorer/Recycle Bin COM pipeline | Familiar UI integration | Very slow; fills Recycle Bin; heavy COM overhead | Rejected for safe items. **Adopted for tier 2 items**, so that the user can undo them |
| `remove_dir_all` crate (`1.0.0`, `parallel` feature) | Parallel traversal + read-only clearing + Windows lock mitigations | Fast drop-in replacement | Opaque recursion; cannot enforce our Hard Blocklist per child entry or accumulate locked-file counts/bytes cleanly | Referenced for design, replaced by custom engine |
| **Custom Parallel Win32 Deleter (`\\?\` + `FileDispositionInfoEx` + fallback)** | Extended-length UTF-16 paths (`\\?\...`) + `CreateFileW(DELETE)` + `SetFileInformationByHandle(FileDispositionInfoEx)` with `FILE_DISPOSITION_FLAG_DELETE \| FILE_DISPOSITION_FLAG_POSIX_SEMANTICS \| FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE` + parallel leaf deletion via `rayon` | Immediate namespace unlink (POSIX semantics, Win10 1607+ NTFS); skips separate read-only attribute clear syscall; deletes reserved names (`NUL`, `CON`, `AUX`) & >260 char paths; graceful fallback to `SetFileAttributesW` + `DeleteFileW`/`RemoveDirectoryW` on FAT32/exFAT/SMB; per-entry blocklist & locked-file accounting | Requires careful Win32 handle management | **Adopted (Phase 1 engine)** |

### 2.3 `windows-sys` vs `windows` Crate Choice

Both `windows-sys` and `windows` are official crates from `microsoft/windows-rs` (`v0.101.0`).
- `windows-sys` exposes raw Win32 C-ABI bindings with zero proc-macros, zero COM/WinRT projection overhead, fast incremental builds, and minimal binary footprint.
- `windows` and `windows-core` are used only for COM: Direct2D, DirectWrite, and UI Automation (`src/ui/gfx.rs`, `src/ui/access.rs`). All other code stays on `windows-sys`.
- `windows-canvas` was rejected: it needs a D3D11 swap chain for each window, and it has no GDI fallback.
- Paired with minimal crates (`serde`, `serde_json`, `toml`, `rayon`) and MSVC linker manifest embedding (`/MANIFEST:EMBED /MANIFESTINPUT:...` in `build.rs` with zero extra build-dependencies), total release size stays well under 5 MB.

---

## 3. System Architecture

`wgd` uses a **Hybrid Rule Bank + 3 Deterministic Smart Resolvers** architecture with strict separation between the headless core engine (`src/core/*`) and the Win32 presentation layer (`src/ui/*`).

```text
+-------------------------------------------------------------------+
|                     Win32 Native GUI (src/ui)                     |
|  Menu | Views | Summary | Filter | ListView | Folders | Disk map  |
|  Dialogs: My Rules, Editor, Ignore List, History, WSL, Update,    |
|  Parts, What Grew, Large files, Duplicates, Windows Space         |
|  (Posts commands to background std::thread; receives WM_APP msgs) |
+---------------------------------+---------------------------------+
                                  |
                                  v
+-------------------------------------------------------------------+
|                   Core Orchestrator (src/core)                    |
|  1. UserContext (profile/env resolver; --user-profile aware)      |
|  2. Rule Bank (embedded + wgd-rules.toml + wgd-overrides.toml)    |
|  3. Resolvers:                                                    |
|     - GlobPathResolver (env + wildcard path expansion)            |
|     - SignatureDiscovery (scoped depths 1-4 in AppData/Packages)  |
|     - KeepNewestResolver (SemVer + symlink-aware version pruning) |
|     - WslReporter (read-only .vhdx stats + opt-in cache targets)  |
|  4. DiskMap + LargeFolderRadar (manual, strictly read-only)       |
|  5. Diagnostics (tree inspector, lock owners, drive space,        |
|     cleanup history, rule audit, WSL repack guide; read-only)     |
|  6. Updater (GitHub release check, SHA-256, replace, roll back)   |
+----------------+----------------------------------+---------------+
                 |                                  |
                 v                                  v
+--------------------------------+  +-------------------------------+
|  Hard Blocklist & Ignore Gate  |  |  Process & Service Safety     |
|  (ExactOnly, Subtree&Ancestors |  |  - Toolhelp32 running check   |
|   FilePattern; ALWAYS wins)    |  |  - ServiceGuard (wuauserv /   |
+----------------+---------------+  |    bits stop + guaranteed     |
                 |                  |    restore via Result & Drop) |
                 v                  +-------------------------------+
+-------------------------------------------------------------------+
|           Fast Win32 Filesystem Engine (src/core/fs_win32)        |
|  - Extended-length UTF-16 path builder (\\?\ and \\?\UNC\)        |
|  - Parallel NtQueryDirectoryFileEx (256 KB buffer), fallback to   |
|    FindFirstFileExW (FindExInfoBasic | LARGE_FETCH)               |
|  - Parallel Deleter (FileDispositionInfoEx POSIX + fallback)      |
|  - Reparse-point guard (never recurse into junctions/symlinks)    |
+-------------------------------------------------------------------+
```

### 3.1 Source Layout

| Path | Responsibility |
| :--- | :--- |
| `src/main.rs` | CLI parsing, read-only CLI modes, GUI launch |
| `src/core/blocklist.rs` | Hard Blocklist |
| `src/core/context.rs` | User profile, environment paths, elevation state |
| `src/core/rules.rs` | Rule schema, layered loading, merging, rule pack installation |
| `src/core/rule_store.rs` | Reads and changes `wgd-rules.toml` and `wgd-overrides.toml` for My Rules: atomic writes with a `.bak` file, and no write to a file that is not valid |
| `src/core/rule_check.rs` | Checks the input of the rule editor: Hard Blocklist, folder contents, time limit |
| `src/core/choices.rs` | What the user selected or cleared, as differences from the default |
| `src/core/resolvers.rs` | `keep_newest`, signature discovery, WSL disk report, Radar (Win32 and `$MFT`) |
| `src/core/disk_map.rs` | Size tree of one folder for the Disk map, and the Radar results from it (Win32 and `$MFT`) |
| `src/core/engine.rs` | Scan and cleanup orchestration |
| `src/core/fs_win32.rs` | Directory enumeration, measurement, deletion |
| `src/core/folder_index.rs` | Saves all folders of a Disk map and reads only the changed ones the next time. It gets the changes from the NTFS change journal with `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`, which needs no administrator rights |
| `src/core/last_scan.rs` | Saves the last scan for the next start. Only for display: a cleanup needs a new scan |
| `src/core/parts.rs` | Limits an item to the files and folders that the user chose. They replace the targets of the item, so a cleanup cannot reach the rest |
| `src/core/snapshots.rs` | Small dated copies of each measurement, and the comparison of two of them |
| `src/core/finder.rs` | Search for large files and duplicates; only reads |
| `src/core/windows_space.rs` | Sizes of the parts that Windows uses itself, and the tool of Windows for each one; only reads |
| `src/core/recycle.rs` | Moves tier 2 items to the Recycle Bin and back; the only code that uses `IFileOperation`. It checks the free space of the bin first. It also measures and empties the bins behind the `Bins` trait, which tests replace with a folder |
| `src/core/system.rs` | Process list, `ServiceGuard`, ignore list, cleanup logs |
| `src/core/wsl.rs` | Opt-in WSL cache cleanup behind the `WslExecutor` trait |
| `src/core/wsl_disk.rs` | Compacts the disk of a registered WSL distro in place (`fstrim`, `wsl --shutdown`, `CompactVirtualDisk`); the only code that changes a `.vhdx` file |
| `src/core/locations.rs` | Finds the drives, the WSL distros, and Docker of this PC, and keeps what a scan looks at |
| `src/core/linux.rs` | Scans and cleans inside a distro and in Docker with `sh` scripts, behind the `Runner` trait. Linux has no Recycle Bin here, so it deletes permanently. Docker volumes are never touched |
| `src/core/linux_rules.rs` | The table of Linux caches and of the folders with tool versions |
| `src/core/personal_rule.rs` | Drafts a tier 2 rule for one folder and checks what the folder holds |
| `src/core/projects.rs` | Project finder: build folders with a manifest, and the idle time of each project |
| `src/core/opt_in.rs` | Opt-in deletion of WebView2 profiles and orphaned VS Code workspaces; the only code that may relax the browser-data rules, for one verified folder |
| `src/core/diagnostics.rs` | Tree inspector, Restart Manager lock owners, drive space, history, rule audit, WSL repack guide |
| `src/core/update.rs` | Finds a newer release, checks SHA-256 and version, replaces the executable, and restores the old one if the new one does not start. The network is behind the `Download` trait |
| `src/core/http.rs` | WinHTTP download: HTTPS only, GitHub hosts only, with a size limit |
| `src/ui/mod.rs` | Main window, worker thread events, commands |
| `src/ui/gfx.rs` | Drawing primitives and type scale: Direct2D and DirectWrite, with a GDI fallback |
| `src/ui/frames.rs` | Clock for animations that follows the refresh rate of the screen |
| `src/ui/cover.rs` | Keeps the old picture of the window until a change with more than one step is complete |
| `src/ui/theme.rs` | Colors (light, dark, contrast themes), Mica header, dark mode |
| `src/ui/summary.rs` | Header picture: what can be cleaned, drives, groups |
| `src/ui/groups.rs` | Plain groups of the list instead of the categories of the rules, and what their check boxes do |
| `src/ui/{map,treemap}.rs` | Disk map window and its layout |
| `src/ui/rules_window.rs` | My Rules: the list with search and switches |
| `src/ui/rule_editor.rs` | Rule editor: the form, live checks, and **Test** |
| `src/ui/picker.rs` | Card with a list of two-line rows, check boxes, a filter, and a bar chart. The next five files use it |
| `src/ui/{parts,changes,files,space,history}.rs` | Choose What to Clean, What Grew, large files and duplicates, Windows Space, Cleanup History |
| `src/ui/access.rs` | UI Automation elements for the boxes of the Disk map |
| `src/ui/updater.rs` | Update notice, dialog, and installation |
| `src/ui/modal.rs` | Dialogs inside the main window: dim layer, round card, and all questions and messages |
| `src/ui/tour.rs` | Tutorial: a tour that marks each control and explains it. A test fails if a menu item has no explanation |
| `src/ui/{scroll,dropdown}.rs` | Thin scroll bars over the native ones, and the look of combo boxes and list boxes |
| `src/ui/{custom_draw,dialogs,tree,win}.rs` | Drawing of buttons and list rows, dialogs with one large body, folder panel, Win32 helpers |
| `src/ui/tests.rs`, `tests/core_tests.rs`, `tests/rule_store_tests.rs`, `tests/rule_check_tests.rs`, `tests/scan_rules_tests.rs`, `tests/file_choice_tests.rs` | UI tests (with and without Direct2D) and core tests on temporary fixtures |
| `tests/window_tests.rs` | Starts the real `wgd.exe` with a synthetic profile and reads it with UI Automation, as a screen reader does |
| `rules/default_rules.toml` | Embedded rule bank |
| `build.rs`, `app.manifest`, `wgd.rc`, `assets/wgd.ico` | Application manifest, icon, and the linker flag that loads DLLs only from the system folder |
| `.github/workflows/{ci,release}.yml`, `.github/scripts/` | CI checks, and a release for each push to `main` |
| `packaging/` | Scoop and WinGet templates, example rule pack |
| `.agents/skills/` | Skills for AI agents. `.claude/skills/` has a symbolic link for each skill |
| `docs/SIGNING.md` | Code signing and SmartScreen guide |

---

## 4. Rule Schema & User State

### 4.1 Embedded Rule Bank + External Override

Default rules are compiled into the binary via `include_str!("../../rules/default_rules.toml")`.
If `wgd-rules.toml` exists next to `wgd.exe`, its rules are merged by `id` (override matching `id`, append new `id`, or disable via `enabled = false`). If that folder is not writable, the GUI installs imported packs into the state directory (`%LOCALAPPDATA%\wgd`), and rules there are applied last. External rules **cannot** bypass the Hard Blocklist. A rule there replaces the full rule; fields are not combined. See `packaging/example-rule-pack.toml` for a commented pack.

My Rules saves changes to embedded rules in a separate file, `wgd-overrides.toml`. An entry holds the `id` and only the changed fields: `enabled`, `min_age_hours`, and `keep`. It is applied to the current embedded rule at each load, so later improvements of the rule still reach the user. `keep` is added to `exclude` and cannot remove one. A field with the same value as the embedded rule is dropped at the next save.

Every change reads the files again first, so a change from another program stays. A file that is not valid is shown with its error and never overwritten. Writes go to a temporary file that replaces the old one, and the last version stays as `.bak`. A change raises a counter: results from older rules cannot be cleaned, and a new scan starts.

**One owner for each folder:** if a `glob_path` or `keep_newest` rule names a folder inside the target of another rule, the other rule leaves that folder out in the scan and in the cleanup. This also applies if the more exact rule is off, or if its row is cleared. The engine has no special case for a tool: a new AI agent needs only a rule with `category = "AI agents"`.

**Time limit:** the walk that measures a target also adds up the files that are too new (`too_new_bytes`, `too_new_files`). These amounts are never part of a total.

```toml
[[rules]]
id = "windows-update-download"
name = "Windows Update Download Cache"
tier = 1                      # 1 = Safe (default checked), 2 = Semi-Safe (default unchecked)
category = "System"
targets = ["%WINDIR%\\SoftwareDistribution\\Download"]
exclude = []
requires_admin = true
process_check = []
service_hook = ["wuauserv", "bits"]
resolver = "glob_path"        # "glob_path" | "keep_newest" | "signature_discovery" | "wsl_report" | "project_builds"
summary = "Old update files. Windows downloads what it needs."   # one plain sentence for the list
notes = "Stops Windows Update & BITS briefly, clears downloaded update cache, restarts services."
```

**Supported `resolver` modes:**
- `glob_path`: Expands `%ENV%` placeholders and `*` path segments, filters `exclude` subpaths, and passes every target through the Hard Blocklist.
- `keep_newest`: Enumerates matching sibling version directories/entries under `targets`, protects any active symlink/junction target (e.g. `current` -> `vX.Y.Z`) and the highest SemVer/newest-mtime sibling, and flags only older siblings.
- `signature_discovery`: Scoped shallow traversal (depths 1–4) strictly inside `%LOCALAPPDATA%`, `%APPDATA%`, and `%LOCALAPPDATA%\Packages\*\LocalState` matching:
  - `*-updater`
  - `EBWebView`, `webview2`, `CefCache`
  - `CachedExtensionVSIXs`, `CachedData`, `Crashpad`
  - Chromium/Electron cache subdirs: `Cache`, `Code Cache`, `GPUCache`, `Service Worker\CacheStorage` (never `Cookies`, `Database`, `IndexedDB`, `Local Storage`, `Sessions`, or logins).
  - Deduplicated against already-covered Rule Bank targets.
- `project_builds`: Searches `targets` (depth 8) for projects and lists build folders whose manifest is next to them, one tier 2 row per project with its idle time. Drive roots, the user profile, and program folders are refused as targets.
- `wsl_report`: Read-only inspection of `ext4.vhdx` / `docker_data.vhdx` disk file sizes (and optional opt-in WSL cache commands via `wsl.exe` / `wsl -u root --`: npm/npx, `uv`, T3 logs, `journalctl --vacuum-size=50M`, `apt clean`). Never deletes `.vhdx`. Only **Tools > Shrink WSL Disk** compacts one, after a confirmation.

### 4.2 User State (Minimal)

Stored next to the executable (or in `%LOCALAPPDATA%\wgd` if exe directory is not writable):
1. `wgd-ignore.json`: List of normalized folder paths the user chose to always skip.
2. `wgd-log-YYYYMMDD-HHMMSS.json` & `.txt`: Cleanup execution report containing timestamp, admin status, dry-run flag, per-rule deleted paths, bytes freed, files deleted, locked/skipped counts, and error samples. The newest 300 runs are kept.

3. `wgd-settings.json`: Theme, window size, sort order, project folders, the remembered selection, and the update setting with the time of the last check.
4. `wgd-last-scan.json`: The last complete scan. The window shows it at the start and scans again. All cleanups are locked until the new scan is complete.
5. `wgd-map-<key>.cache`: The folders of a measured root with their NTFS ids, and the position in the change journal from before the measurement. `wgd` measures everything again if the journal does not go back so far, if the root or the volume is another one, or if the checksum is wrong. An elevated session does not use these files, because it can read more folders. Folders with files of 64 MB or more, and folders that could not be read, are always read again.
6. `wgd-size-<key>-<time>.json`: All folders and files from 8 MB of one measurement, for **What Grew**. The last letter of the key is the way of reading (standard, elevated, or `$MFT`), because each way sees other folders. Of one root, 20 are kept: the oldest, the newest, and the ones between them with the largest distance.
7. `wgd-rules.toml` and `wgd-overrides.toml`: The rules of the user and the changes to embedded rules (section 4.1).

**Remembered selection:** only choices that differ from the default are saved, with a key from the rule and the paths of the item, and a fingerprint of the folders and the tier of the rule. If the fingerprint changes, the choice is dropped. A remembered item to review is marked in the list and still needs the normal confirmation. Opt-in personal data is never remembered.

**Chosen parts:** the choice of an item can also hold the paths that the user chose inside it. They are only used after a new scan found the same item, only if they are direct children of its targets, and after a new Hard Blocklist check. If none of them exists any more, the item is complete again and not selected. So a remembered selection never grows to files that the user did not see.

**Files from the finders:** each chosen file becomes a normal tier 2 item and uses the same cleanup code: Preview only, the confirmation, the Recycle Bin, the history, and undo. For a duplicate, the worker first compares the file with the copy that stays, byte by byte. An error or a difference keeps the file.

The last scan and the map files are only for display and speed. No cleanup uses a path from them: every cleanup needs a new scan in the same session.

---

## 5. Hard Blocklist (Code-Enforced Safety Boundary)

Enforced in `src/core/blocklist.rs` at **both** resolution time and right before every file/directory deletion call. All paths are normalized (strip `\\?\`, normalize `/` to `\`, lowercase ASCII for Windows case-insensitivity, collapse trailing separators). Each target is also checked under its real location (`GetFinalPathNameByHandleW`), so short names, junctions, `subst` drives, and administrative shares cannot bypass a rule.

### Three Protection Modes

1. **`ExactOnly`** (Blocks deleting the path itself or any ancestor above it; explicitly targeted safe child subfolders remain eligible):
   - Any drive root (`C:\`, `D:\`, etc.)
   - `C:\Windows`, `C:\Windows\System32`, `C:\Windows\SysWOW64`, `C:\Windows\WinSxS`
   - `C:\Program Files`, `C:\Program Files (x86)`, `C:\ProgramData`, `C:\Users`
   - Active target user roots: `%USERPROFILE%`, `%LOCALAPPDATA%`, `%APPDATA%`, `Desktop`, `Documents`, `Pictures`, `Videos`

2. **`SubtreeAndAncestors`** (Blocks deleting the path, any descendant inside it, AND any ancestor directory whose recursive deletion would wipe it):
   - All of `C:\Windows` except a fixed list of cleanable folders (for example `Temp`, `Logs`, `SoftwareDistribution\Download`), and `Program Files` except cache, log, and temp folders
   - `Music`, `.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`, and `OneDrive*` in the user profile
   - Firefox profiles except their cache folders; VS Code `workspaceStorage` and `globalStorage`
   - `C:\ProgramData\Package Cache`
   - Browser user-data/auth segments anywhere in path: `Local State` (encryption key), `Cookies`, `Login Data`, `Web Data`, `Bookmarks`, `IndexedDB`, `Local Storage`, `Session Storage`, `Sessions`, `Service Worker\Database`. They do not apply inside `node_modules`, `site-packages`, and Cargo registries, where they are ordinary package names
   - MSIX user-data store: `\Packages\*\LocalCache` (e.g., `WhatsAppDesktop`, `OpenAI.Codex`) — with one verified carve-out for `MSTeams_8wekyb3d8bbwe\LocalCache` whose cache rebuilds
   - `OneDrive\ListSync`
   - AI/dev/user state: `.claude\projects`, `.codex\sessions`, `.t3\userdata\state*`, `.t3\userdata\providers\antigravity`, `.cargo\bin`, `%USERPROFILE%\node_modules`, `hermes\config.yaml` & `SOUL.md`, `.minecraft`, `Saved Games`, `D:\Photos\scrapper`, `D:\Photos\p\scrapper\.gather`, `D:\backupsql`, thesis directories (`\thesis\`, `\tesis\`)
   - AI coding agents: in the home folders of known agents, the folders and files with sessions, sign-ins, settings, skills, plugins, or memory, and the home folder itself
   - `.gather` & `AppData\Roaming\gather` root DB/config/offline.json (only explicit cache subdirectories are deletable)

3. **`FilePattern`** (Blocks matching filenames or extensions anywhere):
   - `pagefile.sys`, `hiberfil.sys`, `swapfile.sys`
   - `*.vhdx`, `*.vhd`, `*.avhd(x)`, `*.vmdk`, `*.vdi` (blocks `ext4.vhdx`, `docker_data.vhdx`, and all virtual disk images)

---

## 6. Windows Edge Cases & Elevation Strategy

1. **Extended-Length Paths (`\\?\`):**
   - Every path passed to Win32 scan/delete APIs is converted to `\\?\C:\...` (or `\\?\UNC\server\share\...`).
   - Allows safe deletion of reserved DOS device names (`NUL`, `CON`, `AUX`, `PRN`, `COM1`–`LPT9`), trailing spaces/dots, and paths > 260 characters.
2. **Reparse Points (`FILE_ATTRIBUTE_REPARSE_POINT`):**
   - Scanner never descends into junctions/symlinks (reports 0 for target contents).
   - Deleter never descends into junctions/symlinks; if a reparse point is a child inside a targeted directory, only the link entry itself is unlinked (`RemoveDirectoryW` for dir reparse points / `DeleteFileW` for file reparse points), leaving the link target untouched.
3. **Locked Files & Access Denied:**
   - `ERROR_SHARING_VIOLATION` (32), `ERROR_LOCK_VIOLATION` (33), `ERROR_ACCESS_DENIED` (5), etc. never abort a batch. Failures are counted (`skipped_locked`, `errors`) and bounded samples are logged.
   - **Shared files:** package managers link the files of their cache into projects. For rules with `shared_files = true` and for project build folders, the scan counts a file with several hard links once, and only if all links are inside the item. It opens each file of at least 256 KB, and the largest file of each folder. It opens the other files of a folder only if one of these has several links.
   - **Recycle Bin (tier 2):** the walk with excludes, minimum age, and Hard Blocklist runs first. A folder moves as one entry if all of it may go; otherwise its content moves entry by entry. If a file inside is open, Windows refuses the move and the entry stays complete. Windows permanently deletes an entry that is larger than the bin, without a question, so `recycle.rs` compares the size with the free space of the bin before each move. The cleanup log keeps the old and new place of each entry for the undo.
   - **Empty Recycle Bin:** offered only after a real cleanup that moved something, for the drives of those items, and only if Windows reports the size of each bin. `wgd` measures again before the question, which names the drives, the full size, and the items of other apps. Afterwards it writes an entry to the history and turns off **Undo Last Cleanup** if its items are gone.
4. **Elevation (`asInvoker` + UAC Relaunch + Profile Safety):**
   - Manifest sets `asInvoker` + Common Controls v6 + PerMonitorV2 DPI awareness.
   - Standard launch enables instant, friction-free read-only scanning and safe Tier 1 user-profile cleanup.
   - Clicking **Restart as Admin** (or electing elevation for admin items) calls `ShellExecuteExW` with `"runas"` and passes `--user-profile "<original USERPROFILE>"`.
   - When elevated under a different local Administrator account, `UserContext` honors `--user-profile` so `%USERPROFILE%`, `%LOCALAPPDATA%`, `%APPDATA%`, and `%TEMP%` resolve to the invoking interactive user rather than an empty Administrator profile.
5. **Service Hooks (`wuauserv` / `bits`) with `panic = "abort"`:**
   - Abstracted behind a `ServiceController` trait (real SCM implementation + mock for unit tests).
   - Before stopping a service, queries its initial state; only services that were `SERVICE_RUNNING` are stopped and subsequently restarted.
   - Because `panic = "abort"` bypasses `Drop` on panic, cleanup operations return `Result` cleanly and invoke `restore()` explicitly on both success and error paths (with `Drop` as secondary defense for early returns).
6. **Process Check:**
   - Uses `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` to detect running processes listed in a rule's `process_check` (e.g. `chrome.exe`, `brave.exe`, `Code.exe`). Warns in the list and allows skipping locked browser/app caches gracefully.

---

## 7. Native Win32 GUI Wireframe

**Clean up** view:

```text
+----------------------------------------------------------------------------------+
| wgd - user                                                               _ [] X  |
| File   Select   Tools   View   Help                                              |
| Clean up   Disk map                      (o) Preview only [Scan] [Preview ..]  |
| 14.7 GB safe to clean   12.6 GB to review first      Selected: 14.7 GB in 86 ... |
| C: 141 GB free of 475 GB, 155 GB after a cleanup   D: 305 GB free of 873 GB      |
| [##################::==.........]   [########################...............]    |
|                    /   \____________________________________________             |
| [ Developer tools         | Games         | Apps      | Windows     ]           |
+----------------------------------------------------------------------------------+
| [Search by name or folder]  [Show everything v]                       [Select v] |
| [x] > Browsers  5 items, 5 selected   Safe    ==    1.9 GB  Saved copies of web.. |
| [x] v Games  9 items, 6 selected      Mixed   ====  4.1 GB  Files of game launc.. |
| [x]       Steam Web Cache             Safe    =     0.4 GB  Copies of the store.. |
| [ ]       NVIDIA Graphics Cache       Review  ===   3.7 GB  Games can stutter f.. |
+----------------------------------------------------------------------------------+
| ^ Log   113 of 123 items shown     [Update to x.y.z]  Restart as Admin  Protected |
+----------------------------------------------------------------------------------+
```

**Disk map** view (same header, without the category bar):

```text
| [^ Up]  [C:\Users\user                        v]  [Measure]                      |
| C:\Users\user > AppData                          at least 128 GB in 801,503 files |
| +-lock-Local 104 GB-----------------------+-lock-Roaming 23 GB---+-------------+ |
| | +wsl 54 GB-------++Programs 6 GB+...    | +Claude 9 GB-------+ | LocalLow    | |
| | |                ||             |       | |                  | |             | |
| | +----------------++-------------+       | +------------------+ |             | |
| +=====----------------------------------- +==--------------------+-------------+ |
| # Safe to clean  # Review first  / Protected  # Other folders     (details)      |
```

- **Two colors have one meaning in the full window:** green (verdigris) is safe (tier 1), and brass is to review (tier 2). The window never shows the word "tier". Red is not used, because nothing in the list is an error.
- **Summary:** all drives have one scale. The part that rules can clean is a thin slice, so a lens opens it into a second bar with one segment for each group. It opens once after a scan. After a cleanup, the freed part moves into the free space.
- **Disk map:** each top folder has its own hue (blue, violet, rose), and each level inside has a stronger tone. A strip at the bottom shows how much of a folder the rules can clean. While a measurement runs, the map grows, but it shows no cleanable parts, because they need the final sizes.
- **Shared files:** if two rules cover the same files, the totals count them once, for the rule with the lower tier.
- **Type:** Bahnschrift for measurements and map names, the Windows UI font for words, and Segoe Fluent Icons (Segoe MDL2 Assets on Windows 10).
- **Speed:** scans and measurements mostly wait for the disk, so they use three threads for each processor (8 to 64) with a lower priority than the window. While `wgd` works, it asks Windows for full speed. Otherwise Windows moves a program behind other windows to the slow processor cores, and a scan of 1 second needs 10 seconds or more.
- **Accessibility:** contrast themes use only system colors. A test checks that all text has a contrast of at least 4.5:1, and another test that each control has a name for screen readers. The Windows setting "Animation effects" turns all motion off.

- **CLI Flags (Headless Support):**
  - `--scan-only` / `--dry-run`: Attaches to parent console (if present), runs a read-only scan of all rules + resolvers, prints summary table (or `--json`), and exits with code 0. Never deletes anything.
  - `--radar <PATH>`: Runs read-only time-capped Large Folder Radar on `<PATH>` and prints top unknown folders > 500 MB.
  - `--audit-rules [PATH]`: Checks a rule pack (default: the embedded rules) against the Hard Blocklist. Exits with code 1 if a target is blocked or the pack is not valid.
  - `--json`: Prints JSON output for the CLI modes.
  - `--user-profile <DIR>`: Overrides target user profile (used automatically on UAC relaunch).

---

### 7.1 Updater

1. `GET /repos/D9theCoder/windows-gunk-decimator/releases` finds the newest release that is newer than the running version and has both files. The notes of all versions in between are shown. Only a version with a new feature or a fix shows the notice.
2. After **Update and Restart**, `wgd` downloads `SHA256SUMS.txt` and the executable, and compares the SHA-256.
3. It writes the new file into its own folder, because other users can change a shared temporary folder. It runs the file with `--version` and refuses a version that is not newer.
4. It renames `wgd.exe` to `wgd.exe.wgd-old`, moves the new file into place, and starts it with `--updated-by <pid>`.
5. The new window sets a named event. Then the old process exits and the new one deletes the old file. If the event does not arrive in 30 seconds, or the new process exits, the old file goes back into place.

A copy from Scoop or WinGet is never replaced. An update cannot start while a scan, a cleanup, or a shrink runs.

## 8. Phased Roadmap

All phases are complete.

### Phase 1 — MVP (Completed)
- Size-optimized `Cargo.toml` (`windows-sys`, `serde`, `serde_json`, `toml`, `rayon`) + `build.rs` manifest embedding (`asInvoker`, ComCtl32 v6, DPI awareness).
- Full Hard Blocklist (`ExactOnly`, `SubtreeAndAncestors`, `FilePattern`) with comprehensive unit tests.
- Fast Win32 filesystem engine: `\\?\` UTF-16 helpers, parallel `FindFirstFileExW(FindExInfoBasic | FIND_FIRST_EX_LARGE_FETCH)` scanner, parallel `FileDispositionInfoEx` POSIX deleter with fallback & reparse-point safety.
- Embedded default Rule Bank (`rules/default_rules.toml`) covering all real Tier 1 & Tier 2 categories + external `wgd-rules.toml` override loader.
- All 3 deterministic resolvers: `glob_path`, `keep_newest` (SemVer + symlink-aware), and Shallow Signature Discovery (depths 1–4), plus read-only WSL `.vhdx` reporter & opt-in WSL cache helper.
- On-demand time-capped read-only Large Folder Radar (>500 MB).
- Process checker (`CreateToolhelp32Snapshot`) + `ServiceGuard` (`wuauserv`/`bits`) behind testable trait.
- Persistent `wgd-ignore.json` + `wgd-log-*.json` / `.txt` cleanup logger.
- Native Win32 GUI with background worker thread + headless `--scan-only` CLI dry-run mode.
- Full isolated temp-fixture unit/integration test suite (reserved `NUL` file delete, reparse point non-recursion, Hard Blocklist, `keep_newest`, browser `Cookies` exclusion, mock service guard restore, dry-run guarantee).

### Phase 2 — Performance & Polish (Completed)
- Optional elevated `$MFT` fast-path (`ntfs-reader 0.6`, streaming `MftScan`) for whole-drive Large Folder Radar with automatic Win32 parallel fallback.
- `ntdll!NtQueryDirectoryFileEx` fast directory enumerator (256 KB 8-byte-aligned buffer, `FILE_DIRECTORY_INFORMATION` class 1) with automatic fallback to `FindFirstFileExW` and a 3,000-file parity & timing test.
- Custom multi-size `.ico` app icon (`assets/wgd.ico`) embedded via `wgd.rc` + `rc.exe` in `build.rs`.
- Dark-mode Win32 theming (`DwmSetWindowAttribute` + `SetWindowTheme("DarkMode_Explorer")` + dark GDI brushes + runtime `[Theme: Dark/Light]` toggle).
- `SysListView32` column sorting (`LVN_COLUMNCLICK`) preserving checked states and native header sort arrows (`HDF_SORTUP`/`HDF_SORTDOWN`).
- Right-click context menu (`Open in Explorer`, `Copy Path(s) to Clipboard`, `Inspect Target Paths in Log`, `Add to Ignore List`).
- Opt-in WSL cache command execution (`WslExecutor` trait + `RealWslExecutor`) behind dual confirmations and Dry Run preview, with live line-by-line output streaming into the GUI log box.

### Phase 3 — Power-User Inspection & Safer Diagnostics (Completed)
- Read-only drill-down inspector (shown as a tree panel since Phase 3.5) for the top N largest subfolders/files inside any rule or Radar entry.
- In-app `wgd-ignore.json` editor, `wgd-rules.toml` status view, and rule pack audit against the Hard Blocklist (`--audit-rules`).
- Locked-file process owner hints via Windows Restart Manager API (`rstrtmgr.dll`: `RmStartSession`/`RmGetList`).
- Before/after free-space delta (`GetDiskFreeSpaceExW`) and cleanup history viewer over `wgd-log-*.json`.
- GitHub Actions CI workflow (`windows-latest`) running `cargo test`, size gate (< 5 MB), and rule-vs-blocklist checks.

### Phase 3.5 — UI Cosmetics & Live Activity Transparency (Completed)
- Expandable native directory tree (`SysTreeView32`) split pane showing subfolder sizes before cleaning.
- Inline proportional size bars (`NM_CUSTOMDRAW`) behind the `Size` column (WizTree-style visual scan).
- Drive free-space gauges (`C:`, `D:`) showing live projected space freed as checkboxes toggle (replaced by the summary in Phase 5).
- Single-line live activity strip displaying the active engine path (`NtQueryDirectoryFileEx`, `MFT Fast-Path`, `ServiceGuard` step).
- Subtle color-coded Tier/Status badges plus instant client-side rule search & filter chips.

### Phase 4 — Distribution, Signing & Extensibility (Completed)
- A GitHub Release for each push to `main` (`.github/workflows/release.yml`): runs the CI checks, gets the version from the commits since the last tag, runs the 5 MB size gate, and the read-only smoke checks, then publishes `wgd-x86_64-windows.exe` and `SHA256SUMS.txt`. A manual run uploads workflow artifacts only.
- Optional Authenticode signing in the release workflow (skipped without the `CODESIGN_PFX_*` secrets), plus a signing and SmartScreen guide (`docs/SIGNING.md`).
- Scoop and WinGet manifest templates (`packaging/scoop/wgd.json`, `packaging/winget/D9theCoder.wgd.yaml`). The release workflow fills in the version and hash and attaches both files to the release.
- Community/team `wgd-rules.toml` pack import with a Hard Blocklist audit report, and a tested example pack (`packaging/example-rule-pack.toml`).
- Read-only guided WSL `.vhdx` repack command generator (`wsl --export` → `--unregister` → `--import`), later extended with an in-place compaction of WSL distro disks.

### Phase 5 — Modern UI, Disk Map & Updater (Completed)
- New window with a summary of drives and categories, two views, Mica header, light, dark, and contrast themes.
- Direct2D and DirectWrite drawing with a GDI fallback.
- Disk map: treemap of any drive or folder with cleanable and protected parts, keyboard control, and UI Automation.
- Updater with SHA-256 check and automatic return to the old version.

### Phase 6: Rules without TOML (Completed)
- My Rules, the rule editor with live checks and a read-only test, and small overrides for embedded rules.
- Never Scan This Rule, a remembered selection, and the amount that is too new.
- One row for each AI coding agent, and one owner for each folder.
- Empty Recycle Bin after a cleanup.

### Phase 7: Choose exactly, and explain the growth (Completed)
- Parts of an item, large and old files, and duplicate files.
- What Grew, from small copies of each measurement.
- Windows Space, which only shows sizes and opens the tools of Windows.
- Cleanup History as a list with a chart, and a limit for the logs.
