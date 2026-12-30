# windows-gunk-decimator (`wgd`)

A native Windows disk cleaner in one small `.exe` (limit: 5 MB, current build: about 1.8 MB). It is written in **Rust** with the raw Win32 API and Direct2D. It has no Electron, Tauri, or WebView.

- **Preview first:** **Preview only** is on by default. A real cleanup always needs your confirmation.
- **Undo:** items that need your review go to the Recycle Bin, and one click puts them back.
- **Hard Blocklist:** protected paths are set in code. No rule, rule pack, or discovery result can delete them. Two options can remove personal app data, but only after their own warning.
- **Disk map:** see what fills a drive or folder, and which part of it the rules can clean.
- **Read-only CLI:** the command line can scan and audit, but it cannot delete.

See [docs/BLUEPRINT.md](docs/BLUEPRINT.md) for the architecture, the research, and the full Hard Blocklist.

## Install

Download `wgd-x86_64-windows.exe` and `SHA256SUMS.txt` from the [Releases](https://github.com/D9theCoder/windows-gunk-decimator/releases) page. No installer is necessary. [docs/SIGNING.md](docs/SIGNING.md#6-verify-a-download) shows how to verify the GitHub build provenance attestation and SHA-256 hash.

With [Scoop](https://scoop.sh), this command installs the latest release, and `scoop update wgd` updates it. [Updates](#updates) describes how a downloaded copy updates itself:

```powershell
scoop install https://github.com/D9theCoder/windows-gunk-decimator/releases/latest/download/wgd.json
```

To build from source, you need Rust (MSVC toolchain) and the Windows SDK:

```powershell
cargo test              # uses only temporary test folders, never your files or services
cargo build --release   # creates target\release\wgd.exe
```

## GUI

Start `wgd.exe` without options. At the first start, `wgd` offers a tour. You can also click **Tutorial** at the top at any time. It shows what each button and menu does, in the real window.

The **Scan:** boxes above the list choose what a scan looks at: every drive of the PC, each WSL distro, and Docker. Fixed drives, distros, and Docker are on at first, and removable drives are off. `wgd` remembers your choice. See [What a scan looks at](#what-a-scan-looks-at).

1. Click **Scan**. The result is a short list of groups, for example **Browsers** or **Games**. Click a group to see its items. **Safe** items (made again automatically) are selected. **Review** items are not selected. The next time, `wgd` shows the last result at once and scans again by itself. You can clean when the new scan is complete.
2. Click **Preview cleanup** with **Preview only** on, and read the result at the top.
3. Turn **Preview only** off and click **Clean selected**. Safe items are deleted directly. Review items go to the Recycle Bin, so their space is free when you empty the bin. **Tools > Undo Last Cleanup** puts them back.
4. After a cleanup that used the Recycle Bin, you can click **Empty Recycle Bin** to get that space too. This deletes everything in the bin of the named drives, also items from other apps, and it cannot be undone. `wgd` asks first, and never empties the bin by itself.

If a rule has a time limit, its item shows both amounts, for example "80 MB can be cleaned, 2.6 GB is newer than 24 hours". The newer part stays on the disk and is not in any total.

The top of the window shows all drives at the same scale. The part of a drive that rules can clean opens into a second bar with one segment for each group. Green is safe and brass is to review. A solid color is selected, and a pale color is not selected. Click a segment to show only its group.

### What a scan looks at

| Box | What the scan finds |
| :--- | :--- |
| Drive with Windows | The items of the rules, also caches that you moved with a setting such as `UV_CACHE_DIR`, `PIP_CACHE_DIR`, `CARGO_HOME`, or `HF_HOME`, and the Steam shader caches of every library. |
| Other drives | The same, and the build folders of projects on the whole drive. Folders of installed programs and games are not searched. |
| WSL distro | See [Inside Linux](#inside-linux). A scan starts a distro that is stopped. |
| Docker | The build cache and the images that no container uses. Docker Desktop must run. Containers and volumes are never touched. |

Items inside Linux and Docker are deleted permanently, because there is no Recycle Bin there. The space that you free inside a distro returns to Windows after **Tools > Shrink WSL Disk**. Network drives are not scanned.

### Inside Linux

`wgd` works with Ubuntu, Debian, Fedora, Arch, openSUSE, Alpine, and other distros that have `find`.

| Safety | What |
| :--- | :--- |
| **Safe**, selected | Package caches of npm, Yarn, Bun, Deno, uv, pip, Poetry, Pipenv, Cargo, Gradle, NuGet, Composer, and Bundler. Compiler caches of Go, ccache, sccache, Zig, and vcpkg. Downloaded system packages of apt, dnf, zypper, and apk. Old versions of tools that no program uses. Logs and temporary files of AI coding agents and editors. `__pycache__` and similar folders in your projects. Old system logs, and the build cache of Docker. |
| **Review**, not selected | Build folders of your projects, AI models (Hugging Face, PyTorch, Whisper, Ollama), test browsers, the stores of pnpm, Maven, Go, Conda, Dart, and Bazel, pacman packages, apt package lists, rotated logs, crash dumps, old snap versions, unused Docker images, and the Linux trash. |

`wgd` never offers chats, settings, sign-ins, tokens, databases, Docker volumes, installed programs, or all of `~/.cache`, because some tools keep live data there. A file that a project still shares through a hard link does not count, and a cache waits while its program runs.

| Feature | Description |
| :--- | :--- |
| **Clean up** view | The groups with their items, a size bar, and one plain sentence for each item. The tooltip has the technical details. The box of a group selects only its safe items. Search by text, by type (safe, review first, needs administrator, only for information), or by group. A search never changes which items are selected. |
| **Disk map** view | Choose a drive or folder and click **Measure**. Each box is a folder or file, and its area shows its size. Click a box to go one level deeper. Green and brass parts can be cleaned by rules, and hatching with a lock marks protected folders. The map only reads. The next measurement of the same folder takes about a second, because `wgd` reads only the folders that changed. Right-click a box to open it in Explorer or to add it as your own folder. |
| **Tutorial** (also `F1`) | A tour of the window. The explained part stays bright, and a card next to it says what it does. Use **Next** and **Back**, or click any part or menu name to jump to it. During the tour, clicks never start an action. |
| **What Grew** (**Changes...** on the Disk map page) | Compares the last measurement of a drive or folder with an earlier one, and shows which folders and files grew or shrank by more than 50 MB. You choose the date. You need two measurements from different days. |
| **Large folders** group | After a measurement, the list also shows the folders larger than 500 MB that no rule covers. These items are only for information. Double-click one to open it in Explorer. |
| **View > Folder Panel** | Read-only folder sizes inside the selected item. |
| **AI coding agents** group | Temporary files, caches, and logs of Claude Code, Codex, Antigravity, OpenCode, Pi, and other tools, with one row for each tool on your PC. Chats, settings, sign-ins, skills, and memory are protected. Temporary folders have a limit of 24 hours, because open sessions use them. |
| **Select** | Selects all safe items, selects nothing, or hides the current item in all later scans. `wgd` remembers what you select and clear for the next scan and the next start. An item to review that you selected before has a note, and still needs your confirmation. **Reset to Default** forgets your choices. |
| **Choose What to Clean** | Right-click an item, or use **Select > Parts of the Current Item**. Each file and folder inside the item gets its own box, for example each download or each AI model. Only the selected parts are cleaned, and files that come later always stay. `wgd` remembers the selection until these parts are gone. |
| **Stop** | Stops a scan, a measurement, a cleanup, or a download (also `Esc`). A stopped cleanup restarts the services that it paused. |
| Your own folders | Right-click a large folder or a box in the Disk map and choose **Add as My Own Folder...**, or use **File > Add My Own Folder...** for any folder. `wgd` checks the folder against the Hard Blocklist, warns about programs, media, documents, databases, virtual disks, game saves, and Git projects inside, and saves a rule with tier 2 (review) in `wgd-rules.toml`. |
| Right-click menu | Open in Explorer, show the folders, copy paths, show the paths in the log, or hide the item. **Never Scan This Rule** turns off the full rule, and **Tools > My Rules** turns it on again. Hiding affects only the paths of one item. |
| **Restart as Admin** | Starts again with Administrator rights for system items, and keeps your user profile as the target. With these rights, `wgd` can also read the folders of Windows and measure a full NTFS drive faster. On the **Disk map** page, the button is **Measure faster as Admin**. |
| **Tools > My Rules** | Lists your rules and the built-in rules, with an on/off switch. See [Rules](#rules). |
| **File > Import Rules** | Shows the check of a rule pack against the Hard Blocklist, asks before it replaces a rule with the same `id`, and adds the rules to `wgd-rules.toml`. |
| **Tools > Large and Old Files** | Lists files larger than 100 MB with their age, on all drives or in one folder. The list shows up to 1,000 files, the largest ones first, and the age filter searches all files. The files that you select go to the Recycle Bin. Protected files and the files of installed games have a lock. |
| **Tools > Duplicate Files** | Finds files from 1 MB with exactly the same content (SHA-256). One copy of each file always stays, and `wgd` compares the files again byte by byte before it moves a copy to the Recycle Bin. It skips the folders of programs and projects, and files that are only online in OneDrive. |
| **Tools > Windows Space** | Shows what Windows itself uses: a previous version of Windows, setup files, the hibernation and paging files, the component store, restore points, and memory dumps. When `wgd` runs as Administrator, **Count old packages** asks Windows how many old packages the component store can clean. This can take more than 5 minutes. `wgd` never deletes them. It opens the tool of Windows that can. |
| **Tools > Undo Last Cleanup** | Moves the items of the last cleanup from the Recycle Bin back to their old places. It never replaces something new. |
| **Tools > Hidden Items** | Shows the paths that you hid, makes them visible again, and shows which external rule files are active. |
| **Tools > Project Folders** | Chooses the folders to search for projects. Scan lists their build folders (`node_modules`, `.venv`, `target`, PHP `vendor` with a `composer.lock`, and more) with one row per project, its size, and its idle time. They always need your review. A build folder counts only if the file that can rebuild it (for example `package.json`) is next to it. |
| **Tools > Cleanup History** | Lists the last 300 runs with the change in free space, and the freed space of each month. Open a run to see its items. |
| **Tools > Shrink WSL Disk** | Returns the empty space in the disk file of a WSL distro to Windows. It keeps your Linux files, needs no Administrator rights, and supports **Preview only**. It runs `fstrim` in the distro, then `wsl --shutdown`, which stops all distros and Docker Desktop, and then compacts the file. For a Docker disk, it shows only the manual commands. |
| **Tools > Clean WSL Caches** | A fixed cleanup without a scan, for the default distro. The list shows the same caches with their sizes. Cleans caches inside WSL after two confirmations. It supports **Preview only** and never deletes a `.vhdx` file. The disk file keeps its size until you shrink it. |
| **View** | Shows or hides the folder panel, the log, and the empty items, changes the theme, and refreshes the drives. |
| **Help > Check the Built-in Rules** | Checks the built-in rules against the Hard Blocklist. |

| Keys | Action |
| :--- | :--- |
| `F1` | Tutorial |
| `F5` | Scan |
| `Esc` | Stop the current operation |
| `Ctrl+F` | Go to the search box |
| Left, Right | Close or open a group in the list |
| `Ctrl+1`, `Ctrl+2` | Show the **Clean up** or the **Disk map** view |
| `Ctrl+L` | Show or hide the log |
| Arrow keys, `Home`, `End` | Select a box in the Disk map |
| `Enter` or `Space` | Open the selected box |
| `Backspace` or `Alt+Up` | Go one level up |

`wgd` follows the Windows settings for contrast themes, animations, and display scaling. It uses Direct2D, and GDI if Direct2D is not available. If the window has drawing errors, set the environment variable `WGD_NO_GPU=1` to always use GDI.

If a file is locked, `wgd` skips it, shows which program uses it when Windows can tell, and continues.

## Updates

When the window opens, `wgd` asks GitHub for a new version, at most once a day. If a new version has a new feature or a fix, a small **Update to ...** button appears at the bottom. `wgd` never downloads or installs a version until you click **Update and Restart**. If the check fails, you see no message.

- **Turn it off:** clear **Help > Check Automatically Each Day**. **Help > Check for Updates...** always works.
- **What an update does:** `wgd` downloads the new file from the GitHub release into its own folder, compares its SHA-256 with `SHA256SUMS.txt`, checks its version, replaces `wgd.exe`, and starts again. If the new version does not start, the old version comes back. An older version is never installed.
- **What the check does not prove:** the checksum comes from the same release page as the file, and the file has no code signature. The check finds a damaged download, but it cannot prove who made the file. For that, [verify the build provenance attestation](docs/SIGNING.md#6-verify-a-download).
- **Scoop and WinGet:** `wgd` does not replace these copies. It shows the command to run, for example `scoop update wgd`.
- **Folder without write access:** `wgd` changes nothing and tells you what you can do.

## Command line

All CLI modes are read-only, and they never use the network.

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

## Rules

**Tools > My Rules** changes what `wgd` looks for, without a text editor:

- **Built-in rules:** turn a rule on or off, change its time limit, or add folders to keep. **Reset** brings the original back. For example, change the 24-hour limit of **Temporary Files** here. `wgd` saves only the changed fields in `wgd-overrides.toml`, so improvements in later versions still reach you.
- **Your rules:** create, edit, duplicate, delete, import, and export rules. The editor checks each folder against the Hard Blocklist while you type. **Test** shows the matched folders and their size, and only reads.
- After a change, the old results are locked, and `wgd` scans again.

If a rule file is not valid, `wgd` shows the error and does not write to the file. Each save keeps the last version as a `.bak` file.

If two rules cover the same folder, it belongs to the rule that names it more exactly, also if that rule is off. So **Temporary Files** never deletes the folder of an AI coding agent that has its own row.

### Rule packs

You can also write rules in a TOML file, for example to share them. [`packaging/example-rule-pack.toml`](packaging/example-rule-pack.toml) is a commented example with all fields.

```toml
[[rules]]
id = "custom-go-build-cache"
name = "Go Build Cache"
tier = 1                              # 1 = checked by default, 2 = review first
category = "Dev"
targets = ['%LOCALAPPDATA%\go-build']
```

1. Check the pack: `.\wgd.exe --audit-rules .\my-rules.toml | Out-String`
2. Install it with **File > Import Rules...**. A pack with a blocked target is refused.

You can also let an AI agent write the rules. The skill [`create-personal-rules`](.agents/skills/create-personal-rules/SKILL.md) tells it how to find candidates, reject unsafe folders, and check the pack without deleting anything. Agents that use `.agents/skills` find it there. For Claude Code, `.claude/skills` has a symbolic link to it. If Git made a text file instead of a link, turn on Developer Mode in Windows, run `git config core.symlinks true`, delete that file, and run `git checkout -- .claude`.

In `wgd-rules.toml`, a rule with the `id` of an existing rule replaces the full rule. Set `enabled = false` to disable a rule. For a small change to a built-in rule, use My Rules, or write `wgd-overrides.toml` yourself. It has only the changed fields, and `keep` can only add folders:

```toml
[[overrides]]
id = "windows-user-temp"
min_age_hours = 72
keep = ['%TEMP%\my-project']
```

`shared_files = true` is for package caches whose files are hard links in your projects: the scan then counts only the space that a cleanup returns. `min_age_hours = 24` keeps files that are newer than 24 hours. An unknown field or an `exclude` that is not an absolute path is an error, because the rule would run without that protection.

`wgd` stores `wgd-rules.toml`, `wgd-overrides.toml`, `wgd-ignore.json`, `wgd-settings.json`, `wgd-last-scan.json`, up to four `wgd-map-*.cache` files, up to 60 small `wgd-size-*.json` files for **What Grew**, and the `wgd-log-*` files next to `wgd.exe`. The last scan, the map files, and the size files contain the names of your folders. They never leave your PC, and you can delete them at any time. It uses `%LOCALAPPDATA%\wgd` if that folder is not writable, if that folder already holds your state, or in an Administrator session without existing state. Ignore lists in both folders apply. If an ignore list is not valid, `wgd` does not scan.

## Safety

- **Hard Blocklist:** protects system folders, `C:\Windows\Installer`, `pagefile.sys`, `*.vhdx`, browser logins, cookies and bookmarks, app user data, AI agent sessions, settings and sign-ins, and more. It applies during the scan and again before each deletion, and it checks the real location of a target behind short names, junctions, and network shares.
- **Browser and WebView2 profiles:** rules clean only the cache folders inside a profile.
- **Recycle Bin:** Windows deletes an entry permanently, without a question, if it is larger than the bin, and it removes older entries from a full bin. So `wgd` measures the free space of the bin first. If an item does not fit, `wgd` asks you if it may delete the item permanently. An item that is in use stays complete. `wgd` empties the bin only after you click **Empty Recycle Bin** and confirm the size and the drives. After **Preview only**, the button does not appear.
- **Personal data (opt-in):** two kinds of items remove more than caches. They always need your review, a second warning lists what is lost, and rule packs cannot use them.
  - **Reset App Data** removes the full WebView2 profile of one app, which signs you out of it. Browsers and shared Windows profiles are not offered.
  - **Old VS Code Workspaces** removes the state and chat history of projects whose folder no longer exists on a local fixed drive. Remote, WSL, network, and removable-drive projects are kept.
  - An app that is still open is skipped completely, so its data is never deleted in part.
- **Game shader caches:** NVIDIA, AMD, Intel, and DirectX shader caches need your review, because games stutter until they have compiled the shaders again.
- **Files that you choose yourself:** the lists of large files and duplicates select nothing by themselves. They follow **Preview only**, the Hard Blocklist, and the confirmation of a normal cleanup.
- **Links:** `wgd` never follows symbolic links or junctions.
- **Services:** for the Windows Update cache, it stops `wuauserv` and `bits` only if they run, and starts them again after success or failure.
- **No background work:** there is no service, no scheduled task, and no automatic deletion. While the window is open, it asks GitHub for a new version at most once a day. [You can turn this off](#updates).
- **No telemetry:** `wgd` sends no data about you or your PC. The update check is its only network connection, and the command line modes never use the network.

## Release and packaging

Each push to `main` publishes a release with [`release.yml`](.github/workflows/release.yml). The workflow runs all CI checks, builds the binary, checks the size limit, creates the tag, and publishes `wgd-x86_64-windows.exe`, `SHA256SUMS.txt`, and the Scoop and WinGet manifests. The release notes are the section of the version in [`CHANGELOG.md`](CHANGELOG.md). Without a section, they list the commit messages. If a check fails, there is no release.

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
