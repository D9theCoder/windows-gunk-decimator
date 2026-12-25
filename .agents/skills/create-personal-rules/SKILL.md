---
name: create-personal-rules
description: Create personal cleanup rules for wgd (windows-gunk-decimator) from the folders on this computer. Finds large folders that no rule covers, checks which are safe to clean, and writes an audited TOML rule pack. Use when someone asks for a personal or custom wgd rule, or what else wgd could clean on their computer.
---

# Create personal rules for wgd

A personal rule covers paths of one computer. It does not go into `rules/default_rules.toml`, which
ships to all users.

A wrong rule deletes real data. This task is read-only for the user's files: never delete, move, or
clean anything, and never click **Clean**, unless the user asks for that cleanup.

## 1. Find candidates

Skip this step if the user already named the folder. Use an installed `wgd.exe`, or build one with
`cargo build --release`. It is a GUI program, so pipe the output to make the shell wait.

```powershell
.\wgd.exe --scan-only --json | Out-String           # what the current rules already cover
.\wgd.exe --radar "$env:USERPROFILE" | Out-String   # large folders that no rule covers
.\wgd.exe --radar "$env:LOCALAPPDATA" | Out-String
```

Radar shows only the direct subfolders of the path that are larger than 500 MB, and stops after 30
seconds. Run it on a large result to go one level deeper. Ask before you inspect folders that look
private.

## 2. Decide if each folder is safe

Look at the names, sizes, and dates in the folder. Find out which program owns it, and read the
documentation of that program. A folder with the name `Cache` is not always safe.

| The folder holds | Decision |
| :--- | :--- |
| Data that the program builds or downloads again by itself | Rule is possible |
| Logins, tokens, chat history, settings, extensions, game saves, projects, photos, virtual disks | No rule |
| Installed programs or SDKs | No rule; uninstall the program instead |
| A mix | Target only the cache subfolder, never the parent |
| Not known | No rule; tell the user what you could not confirm |

## 3. Write the rules

Write them to `local/personal-rules.toml` in this repository (Git ignores `local/`), or to a file that
the user names. Keep the rules that are already there. `packaging/example-rule-pack.toml` explains
every field.

```toml
[[rules]]
id = "my-example-models"
name = "Example App: Downloaded Models"
tier = 2
category = "Custom"
targets = ['%LOCALAPPDATA%\ExampleApp\models']
process_check = ["example.exe"]
summary = "Downloaded files. The app downloads them again."
notes = "The app downloads the models again (about 700 MB)."
```

- Start each `id` with `my-`, and make sure that it is new. A rule with an existing `id` replaces the
  full existing rule. For a small change to a built-in rule, tell the user to use
  **Tools > My Rules** instead of a pack.
- Use `tier = 2`, which is not checked by default. Use `tier = 1` only if the user asks for it and the
  data comes back without a cost.
- Write a real `%` in a folder name as `%%`.
- Set `process_check` to the programs that use the folder.
- Set `min_age_hours = 24` for temporary folders, because installers and open sessions can still need
  the files.
- Say in `notes` what the user loses.
- If the Hard Blocklist refuses a target, the target is wrong. Do not work around it.

## 4. Check the rules

```powershell
.\wgd.exe --audit-rules .\local\personal-rules.toml | Out-String   # exits with 1 if blocked or invalid
```

## 5. Hand over

Report each rule with its folder, size, owner, and what the user loses. Also list the large folders
that you rejected, and why. Then tell the user how to use the pack:

1. **File > Import Rules...** shows the check and installs it in `wgd-rules.toml`. Install it yourself only if
   the user asks.
2. **Scan** shows the new rules. They stay unchecked until the user selects them.

For one folder that the user already knows, the app can do this without a file: right-click a large
folder in the list or a box in the Disk map, or use **File > Add My Own Folder...**. **Tools > My Rules**
has the full editor, with a **Test** button that only reads.
