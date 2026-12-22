# windows-gunk-decimator (`wgd`)

A native Windows disk cleaner in one small `.exe` (limit: 5 MB, current build: about 0.8 MB). It is written in **Rust** with the raw Win32 API (`windows-sys`). It has no Electron, Tauri, or WebView.

- **Preview first:** Dry Run is on by default. A real deletion always needs your confirmation.
- **Hard Blocklist:** protected paths are set in code. No rule, rule pack, or discovery result can delete them. Two Tier 2 options can delete personal app data, but only after their own warning.
- **Read-only CLI:** the command line can scan and audit, but it cannot delete.

See [docs/BLUEPRINT.md](docs/BLUEPRINT.md) for the architecture, the research, and the full Hard Blocklist.

## Install

Download `wgd-x86_64-windows.exe` and `SHA256SUMS.txt` from the [Releases](https://github.com/D9theCoder/windows-gunk-decimator/releases) page. No installer is necessary. [docs/SIGNING.md](docs/SIGNING.md#6-verify-a-download) shows how to verify the GitHub build provenance attestation and SHA-256 hash.

With [Scoop](https://scoop.sh), this command installs the latest release, and `scoop update wgd` updates it:

```powershell
scoop install https://github.com/D9theCoder/windows-gunk-decimator/releases/latest/download/wgd.json
```

To build from source, you need Rust (MSVC toolchain) and the Windows SDK:

```powershell
cargo test              # uses only temporary test folders, never your files or services
cargo build --release   # creates target\release\wgd.exe
```

## GUI

Start `wgd.exe` without options.

1. Click **Scan**. Tier 1 items (safe, rebuilt automatically) are checked. Tier 2 items (review first) are not checked.
2. Click **Clean Selected** with **Dry Run (Preview)** on, and read the result in the log.
3. Turn **Dry Run (Preview)** off and click **Clean Selected** again to delete. This does not use the Recycle Bin.

| Feature | Description |
| :--- | :--- |
| Results list | Size bars, tier colors, and column sorting. Filter by text or by type (Tier 1, Tier 2, Admin Required, Read-Only / Radar). A filter never changes which items are checked. |
| Drive gauges | Free space of each fixed drive, and the projected gain of the checked items. |
| Directory tree panel | Read-only folder sizes inside the selected row. |
| Activity line | The current operation, or the full notes of the selected row. |
| Stop | Stops a scan, a Radar run, or a cleanup (also `Esc`). A stopped cleanup restarts the services that it paused. |
| Shortcuts | `F5` scans, `Ctrl+F` goes to the filter, `Esc` stops. |
| Large Folder Radar | Finds folders larger than 500 MB that no rule covers. Protected folders are shown and marked. Results are read-only. Double-click a result to open it in Explorer. |
| Personal rules | Right-click a Radar result and choose **Create Personal Rule...**, or use **File > Create Personal Rule...** for any folder. `wgd` checks the folder against the Hard Blocklist, warns about programs, media, documents, databases, virtual disks, game saves, and Git projects inside, and saves a Tier 2 rule in `wgd-rules.toml`. |
| Right-click menu | Open in Explorer, inspect the directory tree, copy paths, show the target paths in the log, add to the ignore list. |
| Restart as Admin | Starts again with Administrator rights for system items, and keeps your user profile as the target. |
| **File > Import & Audit Rule Pack** | Checks a rule pack against the Hard Blocklist, then merges it into `wgd-rules.toml`. |
| **Tools > Ignore List & Overrides** | Shows and removes ignored paths, and shows which external rule files are active. |
| **Tools > Project Folders** | Chooses the folders to search for projects. Scan lists their build folders (`node_modules`, `.venv`, `target`, and more) with one row per project, its size, and its idle time. They are Tier 2. A build folder counts only if the file that can rebuild it (for example `package.json`) is next to it. |
| **Tools > Cleanup History** | Lists previous runs and the change in free space. |
| **Tools > Shrink WSL Disk** | Returns the empty space in the disk file of a WSL distro to Windows. It keeps your Linux files, needs no Administrator rights, and supports Dry Run. It runs `fstrim` in the distro, then `wsl --shutdown`, which stops all distros and Docker Desktop, and then compacts the file. For a Docker disk, it shows only the manual commands. |
| **Tools > Opt-In WSL Cache Cleanup** | Cleans caches inside WSL after two confirmations. It supports Dry Run and never deletes a `.vhdx` file. The disk file keeps its size until you shrink it. |
| **View** | Shows or hides the tree panel and the empty items, changes the dark or light theme, and refreshes the drive gauges. |
| **Help > Audit Embedded Rules** | Checks the built-in rules against the Hard Blocklist. |

If a file is locked, `wgd` skips it, shows which program uses it when Windows can tell, and continues.

## Command line

All CLI modes are read-only.

| Option | Description |
| :--- | :--- |
| `--scan-only`, `--dry-run` | Scan with all rules and print the result. |
| `--radar <PATH>` | List unknown folders larger than 500 MB in `PATH`. |
| `--audit-rules [PATH]` | Check a rule pack against the Hard Blocklist. Without `PATH`, check the embedded rules. |
| `--json` | Print JSON. |
| `--user-profile <DIR>` | Use a different user profile. This option also works with the GUI. |
| `--version`, `--help` | Print the version or the help. |

Exit codes: `0` = success, `1` = the audit found a blocked target or a rule file is not valid, `2` = wrong option.

```powershell
.\wgd.exe --scan-only | Out-String
.\wgd.exe --scan-only --json | Out-File scan.json
.\wgd.exe --radar C:\Users\You | Out-String
.\wgd.exe --audit-rules .\my-rules.toml | Out-String
```

`wgd.exe` is a GUI program, so PowerShell does not wait for it by default. The pipe (`| Out-String`) makes PowerShell wait and sets `$LASTEXITCODE`.

## Custom rule packs

You can change the embedded rules or add your own rules in a TOML file. [`packaging/example-rule-pack.toml`](packaging/example-rule-pack.toml) is a commented example with all fields.

```toml
[[rules]]
id = "custom-go-build-cache"
name = "Go Build Cache"
tier = 1                              # 1 = checked by default, 2 = review first
category = "Dev"
targets = ['%LOCALAPPDATA%\go-build']
```

1. Check the pack: `.\wgd.exe --audit-rules .\my-rules.toml | Out-String`
2. Install it with **File > Import & Audit Rule Pack...**. A pack with a blocked target is refused.

You can also let an AI agent write the rules. The skill [`create-personal-rules`](.agents/skills/create-personal-rules/SKILL.md) tells it how to find candidates, reject unsafe folders, and check the pack without deleting anything. Agents that use `.agents/skills` find it there. For Claude Code, `.claude/skills` has a symbolic link to it. If Git made a text file instead of a link, turn on Developer Mode in Windows, run `git config core.symlinks true`, delete that file, and run `git checkout -- .claude`.

A rule with the `id` of an existing rule replaces the full rule. Set `enabled = false` to disable a rule.

`min_age_hours = 24` keeps files that are newer than 24 hours. An unknown field or an `exclude` that is not an absolute path is an error, because the rule would run without that protection.

`wgd` stores `wgd-rules.toml`, `wgd-ignore.json`, `wgd-settings.json`, and the `wgd-log-*` files next to `wgd.exe`. It uses `%LOCALAPPDATA%\wgd` if that folder is not writable, if that folder already holds your state, or in an Administrator session without existing state. Ignore lists in both folders apply. If an ignore list is not valid, `wgd` does not scan.

## Safety

- **Hard Blocklist:** protects system folders, `C:\Windows\Installer`, `pagefile.sys`, `*.vhdx`, browser logins, cookies and bookmarks, app user data, AI tool sessions, and more. It applies during the scan and again before each deletion, and it checks the real location of a target behind short names, junctions, and network shares.
- **Browser and WebView2 profiles:** rules clean only the cache folders inside a profile.
- **Personal data (opt-in):** two kinds of Tier 2 items delete more than caches. They are never checked for you, a second warning lists what is lost, and rule packs cannot use them.
  - **Reset App Data** removes the full WebView2 profile of one app, which signs you out of it. Browsers and shared Windows profiles are not offered.
  - **Old VS Code Workspaces** removes the state and chat history of projects whose folder no longer exists on a local fixed drive. Remote, WSL, network, and removable-drive projects are kept.
  - An app that is still open is skipped completely, so its data is never deleted in part.
- **Game shader caches:** NVIDIA, AMD, Intel, and DirectX shader caches are Tier 2, because games stutter until they have compiled the shaders again.
- **Links:** `wgd` never follows symbolic links or junctions.
- **Services:** for the Windows Update cache, it stops `wuauserv` and `bits` only if they run, and starts them again after success or failure.
- **No background work:** there is no service, no scheduled task, and no automatic deletion.

## Release and packaging

Each push to `main` publishes a release with [`release.yml`](.github/workflows/release.yml). The workflow runs all CI checks, builds the binary, checks the size limit, creates the tag, and publishes `wgd-x86_64-windows.exe`, `SHA256SUMS.txt`, and the Scoop and WinGet manifests. The release notes list the commit messages. If a check fails, there is no release.

The commits since the last release decide the version:

| Commits | Example |
| :--- | :--- |
| At least one `feat:` or a breaking change (`feat!:`, `BREAKING CHANGE:`) | 0.2.0 → 0.3.0 |
| Only other commits (`fix:`, `docs:`, `chore:`, ...) | 0.2.0 → 0.2.1 |

From 1.0.0 on, a breaking change raises the first number. To choose a version yourself, set a higher `version` in `Cargo.toml`. The workflow does not commit the version, so a local build shows the version in `Cargo.toml`. To push without a release, write `[skip ci]` in the last commit message. This also skips the checks.

A manual run (`workflow_dispatch`) uploads the same files as workflow artifacts and does not publish a release.

| File | Purpose |
| :--- | :--- |
| [`packaging/scoop/wgd.json`](packaging/scoop/wgd.json) | Scoop manifest template. The workflow fills in the version and hash |
| [`packaging/winget/D9theCoder.wgd.yaml`](packaging/winget/D9theCoder.wgd.yaml) | WinGet manifest template (portable, schema 1.6.0), filled in the same way |
| [`docs/SIGNING.md`](docs/SIGNING.md) | Free SignPath Foundation setup, GitHub attestation, SmartScreen, and hash checks |
| [`SECURITY.md`](SECURITY.md) | Security reporting and SignPath Foundation Code Signing Policy |
| [`LICENSE`](LICENSE) | MIT License |

The release workflow automatically generates a free **GitHub Build Provenance Attestation** (`gh attestation verify`) and supports free open-source Windows code signing via **SignPath Foundation** once `SIGNPATH_API_TOKEN` and `SIGNPATH_ORGANIZATION_ID` are configured.

## License

MIT — see [LICENSE](LICENSE). Free code signing policy is documented in [SECURITY.md](SECURITY.md).
