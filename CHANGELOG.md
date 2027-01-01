# Changelog

All important changes of `wgd`, newest first. The release page of a version shows its section from this file.

## 1.5.0 (2027-01-02)

Finds more old files: update packages of Google, browser recordings of Antigravity, and paging files that Windows does not use.

### New features

- New rules for Google update packages and for the browser recordings of Antigravity. Both need your review.
- Old versions of the Claude Code program that Claude Desktop installs in Linux (`~/.claude/remote/ccd-cli`) are found.
- **Tools > Windows Space** shows paging files on other drives that Windows does not use.

### Fixes

- The `agy.*.old` files in `%LOCALAPPDATA%\agy\bin` are found. A single old file is cleaned too.

## 1.4.0 (2026-12-30)

A scan now looks at all your drives, and inside Linux and Docker.

### New features

- **Scan:** boxes in **Clean up** choose the drives, WSL distros, and Docker that a scan looks at.
- On a drive without Windows, the scan finds the build folders of projects.
- The `vendor` folders of PHP projects with a `composer.lock` are build folders too, and the scan also searches the `Herd` folder for projects.
- A new group **Linux and Docker** shows what can be cleaned inside each WSL distro, with sizes: package and compiler caches, old tool versions, old logs, build folders, and AI models. It also shows the build cache and unused images of Docker. See [Inside Linux](README.md#inside-linux).

### Fixes

- Caches that you moved to another folder with a setting such as `UV_CACHE_DIR` are found.
- Steam shader caches are found in every Steam library, not only in the main one.
- **Tools > Windows Space** has **Count old packages** when `wgd` runs as Administrator. It shows how many old packages a cleanup of the component store can remove.
- WSL and Docker disks that you moved to another drive are in the report and in **Shrink WSL Disk**.

## 1.3.0 (2026-12-29)

You can now choose single files inside an item, and see why your disk is full again.

### New features

- **Choose What to Clean** in the right-click menu shows the files and folders inside an item, each with its own box. For example, delete one AI model and keep the others. All parts that you do not select stay, also files that come later.
- **What Grew** compares two measurements of the Disk map and shows which folders and files grew. The button **Changes...** is next to **Measure**.
- **Tools > Large and Old Files** lists files larger than 100 MB and how old they are.
- **Tools > Duplicate Files** finds files with the same content. One copy always stays, and `wgd` compares the files again before it moves one.
- **Tools > Windows Space** shows what Windows itself uses, for example a previous version of Windows or the hibernation file, and opens the right tool of Windows.
- **Cleanup History** is now a list. Open a run to see its items. A chart shows the freed space of each month.
- New rules: Opera, Vivaldi, Slack, vcpkg, Conda, Maven, and Ollama.

### Fixes

- **Playwright Test Browsers** now needs your review, the same as the browsers of Cypress and Puppeteer. You must install them again after a cleanup, so `wgd` no longer selects them by itself.
- The logs of old cleanups no longer fill the folder. `wgd` keeps the last 300 runs.

## 1.2.0 (2026-12-25)

You can now change every rule in the window. You no longer need to edit a TOML file.

### New features

- **Tools > My Rules** lists all rules with a search box and an on/off switch. For built-in rules, you can change the time limit and add folders to keep, and **Reset** brings the original back. Later improvements of a built-in rule still reach you.
- The rule editor asks plain questions, checks the folders while you type, and shows with **Test** what a rule finds. You can create, copy, delete, import, and export rules.
- Before an import, `wgd` shows the check of the file, and asks before it replaces a rule that you already have.
- Items with a time limit show both amounts, for example "80 MB can be cleaned, 2.6 GB is newer than 24 hours". The JSON output has the new fields `too_new_bytes` and `too_new_files`.
- The new group **AI coding agents** has one row for each tool on your PC, for example Claude Code, Codex, Antigravity, OpenCode, Pi, Gemini CLI, and Cursor. It holds only temporary files, caches, and logs.
- `wgd` remembers what you select and clear, also after a restart. **Select > Reset to Default** forgets it.
- **Never Scan This Rule** in the right-click menu turns off everything that one rule finds.
- After a cleanup, **Empty Recycle Bin** can delete the complete bin of the drives that `wgd` used. It asks you first and shows the size.

### Fixes

- The rule for Kiro CLI could delete a folder that also holds its chats and sign-in. It now cleans only the log folder.
- A long folder name in the **Disk map** no longer runs into the arrow of its field.
- Cleanups that end in the same second have the correct order in the history.
- The Hard Blocklist now also protects the sessions, settings, sign-ins, skills, and memory of many AI coding agents.

### Other changes

- If two rules cover the same folder, it belongs to the rule that names it more exactly. **Temporary Files** no longer includes the folders of other rules, also when those rules are off.
- A build for `x86_64-pc-windows-gnu` now has the application manifest and the icon. Before, its controls had an old look.

## 1.1.0 (2026-12-23)

The window is smoother, and parts of it no longer flash or leave copies behind.

### New features

- Animations follow the refresh rate of your screen, for example 144 Hz. Before, they stopped at about 60 pictures per second.
- The list draws faster. In our test, one row took 0.3 milliseconds instead of 1.2.
- A change between the light and the dark theme is one smooth fade.

### Fixes

- The filter list opens complete, and no longer shows the rows behind it.
- The tooltip of an item shows its text again. It was an empty white box.
- The list no longer jumps when you open a group.
- The tutorial, the two pages, and the log and folder panels change in one step, without old pictures in between.
- A closed dialog no longer leaves an empty card for a moment.
- The controls no longer leave copies behind when the size of the window changes.
- The Disk map and the tooltips say "1 file", not "1 files".

## 1.0.0 (2026-12-22)

The first stable version. `wgd` is now much faster when you use it again, and it shows more exactly how much space you get back.

### New features

- The window opens with the results of your last scan and scans again by itself. You can clean when the new scan is complete.
- The Disk map is much faster the second time. A new measurement of the same folder reads only what changed. In our test with 1.8 million files, it took 0.3 seconds instead of up to a minute. If the last measurement is too old, `wgd` measures everything again and shows the old map with its date until then.
- The new button **Measure faster as Admin** on the Disk map page opens `wgd` with administrator rights and measures the same folder.
- A scan no longer becomes slow when another window is in front.
- Scans and cleanups are faster. The last scan steps run at the same time, and items move to the Recycle Bin in groups.
- For rule packs, the new field `shared_files` marks package caches whose files are linked into projects.

### Fixes

- Files in a package cache that your projects still use no longer count as free space. The list shows how much stays on the disk.

### Other changes

- `wgd` saves two new kinds of files next to `wgd.exe`: `wgd-last-scan.json` and up to four `wgd-map-*.cache` files. They contain names of your folders, never leave your PC, and you can delete them at any time.

## 0.6.0 (2026-12-22)

### New features

- A short list of plain groups, for example Browsers or Games, with one simple sentence for each item. "Safe" and "Review" replace the tier numbers, and "Preview only" replaces "Dry run".
- Items to review go to the Recycle Bin. **Tools > Undo Last Cleanup** puts them back.
- `wgd` offers the tutorial at the first start.

### Other changes

- The folder panel is hidden at first. **View > Folder Panel** shows it.

## 0.5.0 (2026-12-22)

### New features

- An interactive tutorial explains each button and menu in the real window.
- Dialogs open inside the window, with modern lists and thin scroll bars.

### Fixes

- The Disk map page works without a graphics driver.

## 0.4.0 (2026-12-22)

### New features

- A modern window shows how much each category can free.
- The Disk map shows what fills a drive or folder, and which part the rules can clean.
- `wgd` tells you about a new version and installs it with one click.

### Fixes

- Windows DLLs are loaded only from the system folder.
- Files count only once in the totals when two rules cover them.
- The new size of a WSL disk is shown after you shrink it.

## 0.3.1 (2026-12-22)

### Other changes

- Each release has release notes, and manifests for Scoop and WinGet.

## 0.3.0 (2026-12-22)

### New features

- Create your own rule from a large folder or from any other folder.
- Shrink the disk file of a WSL distro.

## 0.2.0 (2026-12-22)

### New features

- Scans run in parallel, and you can stop them.
- Find the build folders of projects in folders that you choose.
- Reset the web data of an app, and remove old VS Code workspaces, only after an own warning.
- Many more rules for browsers, games, and developer, creative, and AI tools.
- Protected folders are visible and marked in the list of large folders.
- Keyboard shortcuts, saved window settings, and details for each row.

### Fixes

- More user, browser, and system data is protected.
- The real location of each path is checked before a deletion.
- Rules with unknown fields are refused.
- A paused service always starts again.
- `wgd` never scans with a damaged ignore list.

## 0.1.0 (2026-12-21)

- The first version: scan, preview, cleanup with a Hard Blocklist, large folders, and a read-only command line.
