# Changelog

All important changes of `wgd`, newest first. The release page of a version shows its section from this file.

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
