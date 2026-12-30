//! Measures and cleans inside WSL distros and Docker. Every command comes from this file. A path or a
//! name from outside is only ever an argument, never part of a script.
//!
//! A folder inside a distro is shown as `\\wsl.localhost\<distro>\...`, so it is different from the
//! same folder of another distro. Nothing here can use the Recycle Bin.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::engine::ScanItem;
use crate::core::linux_rules::{Cache, Method, CACHES, VERSION_FOLDERS};
use crate::core::rules::ResolverKind;
use crate::core::system::decode_wsl_output;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNC: &str = r"\\wsl.localhost\";
const DOCKER_PATH: &str = "docker:";
/// The system journal keeps this much.
const JOURNAL_KEEP: u64 = 50 * 1024 * 1024;
const SCAN_LIMIT: Duration = Duration::from_secs(300);
const CLEAN_LIMIT: Duration = Duration::from_secs(1800);
/// A cleanup script exits with this code if a program that uses the folder is open.
const BUSY: i32 = 75;

impl Cache {
    fn owns(&self, folder: &str) -> bool {
        self.folders.iter().any(|own| {
            if let Some((before, after)) = own.split_once("{uid}") {
                folder
                    .strip_prefix(before)
                    .and_then(|rest| rest.strip_suffix(after))
                    .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
            } else if own.starts_with('/') {
                folder == *own
            } else {
                folder
                    .strip_suffix(own)
                    .and_then(|home| home.strip_suffix('/'))
                    .is_some_and(|home| !home.is_empty())
            }
        })
    }
}

/// `size` adds the files below a folder. A file with a hard link outside the folder stays on the disk
/// after a cleanup, so it does not count.
const SIZE: &str = r#"
command -v find >/dev/null 2>&1 || { echo "the command find is missing"; exit 127; }
size() {
  d=$1; shift
  find "$d" -xdev "$@" -type f -exec stat -c '%i %h %b' {} + 2>/dev/null |
    awk '{c[$1]++; n[$1]=$2; b[$1]=$3} END {for (i in c) if (c[i] >= n[i]) s += b[i]; printf "%d\n", s/2}'
}
m() {
  id=$1; d=$2; shift 2
  [ -d "$d" ] && [ ! -L "$d" ] || return 0
  printf '%s\t%s\t%s\n' "$(size "$d" "$@")" "$id" "$d"
}
"#;

fn folder_word(folder: &str) -> String {
    let folder = folder.replace("{uid}", "$(id -u)");
    if folder.starts_with('/') {
        format!("\"{folder}\"")
    } else {
        format!("\"$HOME/{folder}\"")
    }
}

/// Prints `KiB <tab> id <tab> folder` for each folder that exists.
fn measure_script<'a>(caches: impl Iterator<Item = &'a Cache>) -> String {
    let mut script = SIZE.to_string();
    for cache in caches {
        let has: Vec<String> = cache
            .needs
            .iter()
            .map(|c| format!("command -v {c} >/dev/null 2>&1"))
            .collect();
        if !has.is_empty() {
            script.push_str(&format!("if {}; then\n", has.join(" || ")));
        }
        for folder in cache.folders {
            let folder = folder_word(folder);
            script.push_str(&format!("m {} {folder} {}\n", cache.id, cache.filter));
        }
        if !has.is_empty() {
            script.push_str("fi\n");
        }
    }
    script
}

/// Old versions of tools, as `KiB <tab> old-versions <tab> path`.
fn versions_script(remove: bool) -> String {
    let folders: Vec<String> = VERSION_FOLDERS.iter().map(|f| folder_word(f)).collect();
    let action = if remove {
        // Only what the item names, and only if it is still old.
        r#"for a in "$@"; do if [ "$a" = "$e" ]; then rm -rf -- "$e" || failed=1; fi; done"#
    } else {
        r#"printf '%s\told-versions\t%s\n' "$(du -sk "$e" 2>/dev/null | cut -f1)" "$e""#
    };
    format!(
        r#"
failed=0
USED=$({{ for l in /proc/[0-9]*/exe /proc/[0-9]*/cwd "$HOME"/.local/bin/*; do readlink -f "$l"; done
  cat /proc/[0-9]*/cmdline | tr '\0' '\n' |
    {{ if [ $# -gt 0 ]; then grep -vxF "$(printf '%s\n' "$@")"; else cat; fi; }}; }} 2>/dev/null)
for d in {folders}; do
  [ -d "$d" ] && [ ! -L "$d" ] || continue
  newest=$(ls -1t "$d" | grep -v -e '^current$' -e '\.lock$' -e '\.json$' | head -n 1)
  highest=$(ls -1 "$d" | grep '^v\{{0,1\}}[0-9]' | sort -V | tail -n 1)
  current=$(readlink -f "$d/current" 2>/dev/null; readlink -f "$d/../current" 2>/dev/null)
  for e in "$d"/*; do
    [ -e "$e" ] && [ ! -L "$e" ] || continue
    n=${{e##*/}}
    case $n in current|*.lock|*.json|*.txt) continue ;; esac
    [ "$n" = "$newest" ] && continue
    [ "$n" = "$highest" ] && continue
    real=$(readlink -f "$e")
    case "$USED
$current" in *"$real"*) continue ;; esac
    {action}
  done
done
for a in "$@"; do if [ -e "$a" ]; then echo "Kept: $a"; failed=1; fi; done
exit $failed
"#,
        folders = folders.join(" ")
    )
}

/// Caches that Python and its tools leave in projects. Installed packages are not searched.
const JUNK: &str = r#"
junk() {
  find "$1" -xdev -mindepth 1 \
    \( -path "$HOME/.*" -o -path "$HOME/opt" -o -path "$HOME/go" -o -name node_modules -o -name .venv -o -name venv \) -prune -o \
    -type d \( -name __pycache__ -o -name .pytest_cache -o -name .mypy_cache -o -name .ruff_cache \) -prune -print 2>/dev/null
}
"#;

const SCAN_JUNK: &str = r#"
junk "$HOME" | while IFS= read -r p; do
  top=${p#"$HOME"/}
  printf '%s\t%s\n' "$(du -sk "$p" 2>/dev/null | cut -f1)" "$HOME/${top%%/*}"
done | awk -F '\t' '{s[$2] += $1} END {for (t in s) printf "%d\tproject-junk\t%s\n", s[t], t}'
"#;

const REMOVE_JUNK: &str = r#"
failed=0
for t in "$@"; do
  case $t in "$HOME"/?*) ;; *) continue ;; esac
  [ -d "$t" ] && [ ! -L "$t" ] || continue
  junk "$t" | { bad=0; while IFS= read -r p; do rm -rf -- "$p" || bad=1; done; exit $bad; } || failed=1
done
exit $failed
"#;

/// Snap keeps the version before an update as a disabled revision.
const SCAN_SNAPS: &str = r#"
if command -v snap >/dev/null 2>&1; then
  LANG=C snap list --all 2>/dev/null | awk '/disabled/ {print $1, $3}' | while read -r name rev; do
    f=/var/lib/snapd/snaps/${name}_$rev.snap
    [ -f "$f" ] && printf '%s\tsnap\t%s\n' "$(du -sk "$f" | cut -f1)" "$f"
  done
fi
"#;

const REMOVE_SNAPS: &str = r#"
failed=0
for f in "$@"; do
  b=${f##*/}; b=${b%.snap}
  snap remove "${b%_*}" --revision="${b##*_}" || failed=1
done
exit $failed
"#;

const EMPTY_FOLDERS: &str = r#"
failed=0
for p in "$@"; do
  [ -d "$p" ] && [ ! -L "$p" ] || continue
  chmod -R u+w "$p" 2>/dev/null
  find "$p" -xdev -mindepth 1 -delete || failed=1
done
exit $failed
"#;

/// Deletes the files of the folders that pass `filter`.
fn delete_files_script(filter: &str) -> String {
    format!(
        r#"
failed=0
for p in "$@"; do
  [ -d "$p" ] && [ ! -L "$p" ] || continue
  find "$p" -xdev -mindepth 1 {filter} -type f -exec rm -f -- {{}} + || failed=1
done
exit $failed
"#
    )
}

/// Build folders of projects in the home folder, as `KiB <tab> project <tab> folder <tab> days`.
/// Hidden folders and `~/opt` hold installed programs, so they are not searched.
const FIND_BUILDS: &str = r#"
rebuildable() {
  d=${1%/*}
  case ${1##*/} in
    node_modules|.next|.nuxt|.svelte-kit|.angular|.parcel-cache|.turbo) [ -f "$d/package.json" ] ;;
    target) [ -f "$d/Cargo.toml" ] || [ -f "$d/pom.xml" ] ;;
    vendor) [ -f "$d/composer.json" ] && [ -f "$d/composer.lock" ] ;;
    .venv|venv) [ -f "$1/pyvenv.cfg" ] && { [ -f "$d/pyproject.toml" ] || [ -f "$d/Pipfile" ] || [ -f "$d/setup.py" ] || [ -f "$d/requirements.txt" ]; } ;;
    *) false ;;
  esac
}
"#;

const SCAN_BUILDS: &str = r#"
find "$HOME" -xdev -mindepth 1 \
  \( -path "$HOME/.*" -o -path "$HOME/opt" -o -path "$HOME/go" -o -path '*/resources/app' \) -prune -o \
  -type d \( -name node_modules -o -name target -o -name .venv -o -name venv -o -name vendor -o -name .next -o -name .nuxt \
    -o -name .svelte-kit -o -name .angular -o -name .parcel-cache -o -name .turbo \) -prune -print -o \
  -type d -name '.*' -prune 2>/dev/null |
while IFS= read -r p; do
  rebuildable "$p" || continue
  project=${p%/*}
  q=$project
  while [ "$q" != "$HOME" ] && [ -n "$q" ]; do
    if [ -e "$q/.git" ]; then project=$q; break; fi
    q=${q%/*}
  done
  days=
  for f in "$project/.git/index" "$project/.git/HEAD"; do
    [ -f "$f" ] || continue
    days=$(( ($(date +%s) - $(stat -c %Y "$f")) / 86400 ))
    break
  done
  printf '%s\t%s\t%s\t%s\n' "$(du -sk "$p" 2>/dev/null | cut -f1)" "$project" "$p" "$days"
done
"#;

const REMOVE_BUILDS: &str = r#"
failed=0
for p in "$@"; do
  case $p in "$HOME"/*) ;; *) continue ;; esac
  [ -d "$p" ] && [ ! -L "$p" ] && rebuildable "$p" || continue
  rm -rf -- "$p" || failed=1
done
exit $failed
"#;

pub trait Runner {
    /// Runs `sh -c script` in the distro. `args` are `$1` and so on.
    fn shell(
        &self,
        distro: &str,
        root: bool,
        script: &str,
        args: &[String],
    ) -> Result<(i32, String), String>;

    fn docker(&self, args: &[&str]) -> Result<(i32, String), String>;
}

/// `cancel` stops a command that reads. A command that deletes must finish.
pub struct RealRunner<'a> {
    pub cancel: Option<&'a AtomicBool>,
}

impl RealRunner<'_> {
    fn run(&self, mut command: Command) -> Result<(i32, String), String> {
        let limit = if self.cancel.is_some() {
            SCAN_LIMIT
        } else {
            CLEAN_LIMIT
        };
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        // A full pipe would block the program, so both are read while it runs.
        let read = |stream: Option<Box<dyn Read + Send>>| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut stream) = stream {
                    let _ = stream.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let out = read(child.stdout.take().map(|s| Box::new(s) as _));
        let err = read(child.stderr.take().map(|s| Box::new(s) as _));
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            let stopped = self.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
            if stopped || start.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if stopped {
                    "stopped"
                } else {
                    "no answer in time"
                }
                .to_string());
            }
            thread::sleep(Duration::from_millis(50));
        };
        let code = status.code().unwrap_or(-1);
        let mut text = decode_wsl_output(&out.join().unwrap_or_default());
        if code != 0 {
            text.push_str(&decode_wsl_output(&err.join().unwrap_or_default()));
        }
        Ok((code, text))
    }
}

impl Runner for RealRunner<'_> {
    fn shell(
        &self,
        distro: &str,
        root: bool,
        script: &str,
        args: &[String],
    ) -> Result<(i32, String), String> {
        let mut command = Command::new("wsl.exe");
        command.args(["-d", distro]);
        if root {
            command.args(["-u", "root"]);
        }
        // `--exec` passes the arguments as they are, without a second shell.
        command
            .args(["--exec", "sh", "-c", script, "wgd"])
            .args(args);
        self.run(command)
    }

    fn docker(&self, args: &[&str]) -> Result<(i32, String), String> {
        let mut command = Command::new("docker.exe");
        // The default context of a user can be a remote server.
        command.args(["--context", "desktop-linux"]).args(args);
        self.run(command)
    }
}

fn windows_path(distro: &str, folder: &str) -> PathBuf {
    PathBuf::from(format!("{UNC}{distro}{}", folder.replace('/', "\\")))
}

/// The folder inside `distro`, or `None` if the path is not one of its folders.
fn linux_folder(distro: &str, path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let folder = text
        .strip_prefix(UNC)?
        .strip_prefix(distro)?
        .strip_prefix('\\')?;
    Some(format!("/{}", folder.replace('\\', "/")))
}

/// The distro of the item, or `None` for Docker.
fn distro_of(item: &ScanItem) -> Option<&str> {
    item.rule_id.strip_prefix("linux:")?.split(':').next()
}

fn item(
    rule_id: String,
    name: String,
    tier: u8,
    summary: &str,
    parts: Vec<(PathBuf, u64)>,
) -> ScanItem {
    let bytes = parts.iter().map(|p| p.1).sum();
    let (paths, path_bytes): (Vec<PathBuf>, Vec<u64>) = parts.into_iter().unzip();
    ScanItem {
        rule_id,
        name,
        tier,
        category: "Linux".to_string(),
        resolver: ResolverKind::Linux,
        summary: summary.to_string(),
        notes: "Deleted permanently. Linux and Docker have no Recycle Bin here. The space returns to Windows after Tools > Shrink WSL Disk.".to_string(),
        status: if tier == 1 { "Ready" } else { "Unchecked" }.to_string(),
        checked_default: tier == 1,
        delete_root_dirs: false,
        files: paths.len() as u64,
        bytes,
        path_bytes,
        paths,
        ..ScanItem::for_file("", PathBuf::new(), 0)
    }
}

/// `KiB <tab> a <tab> b ...` as bytes and the other fields.
fn rows(text: &str) -> impl Iterator<Item = (u64, Vec<&str>)> {
    text.lines().filter_map(|line| {
        let mut fields = line.trim_end_matches('\r').split('\t');
        let kib: u64 = fields.next()?.parse().ok()?;
        Some((kib * 1024, fields.collect()))
    })
}

fn measured(
    runner: &impl Runner,
    distro: &str,
    root: bool,
    script: &str,
) -> Result<String, String> {
    let (code, text) = runner.shell(distro, root, script, &[])?;
    // A folder that does not exist sets no error, so any other code is a real problem.
    if code == 127 || (code != 0 && rows(&text).next().is_none()) {
        return Err(text.trim().to_string());
    }
    Ok(text)
}

const OLD_VERSIONS: &str = "old-versions";
const PROJECT_JUNK: &str = "project-junk";
const SNAPS: &str = "snap";

/// The items that are not in [`CACHES`]: `(id, name, tier, summary)`.
const FOUND: [(&str, &str, u8, &str); 3] = [
    (
        OLD_VERSIONS,
        "Old Tool Versions",
        1,
        "Versions that no program uses. The newest ones stay.",
    ),
    (
        PROJECT_JUNK,
        "Python Caches in Projects",
        1,
        "Made again when the code runs. Your own code stays.",
    ),
    (
        SNAPS,
        "Old Snap Versions",
        2,
        "Versions from before an update. You cannot go back to them.",
    ),
];

pub fn scan_distro(runner: &impl Runner, distro: &str) -> Result<Vec<ScanItem>, String> {
    let user = format!(
        "{}{JUNK}{SCAN_JUNK}{}",
        measure_script(CACHES.iter().filter(|c| !c.root)),
        versions_script(false),
    );
    let root = format!(
        "{}{SCAN_SNAPS}",
        measure_script(CACHES.iter().filter(|c| c.root))
    );
    let texts = [
        measured(runner, distro, false, &user)?,
        measured(runner, distro, true, &root)?,
    ];
    let mut found: BTreeMap<&str, Vec<(PathBuf, u64)>> = BTreeMap::new();
    for (bytes, fields) in texts.iter().flat_map(|t| rows(t)) {
        let [id, folder] = fields[..] else { continue };
        let bytes = if id == "journal" {
            bytes.saturating_sub(JOURNAL_KEEP)
        } else {
            bytes
        };
        // Less than this is not worth a row.
        if bytes > 64 * 1024 && !folder.contains('\\') {
            let path = windows_path(distro, folder);
            found.entry(id).or_default().push((path, bytes));
        }
    }
    let known = CACHES
        .iter()
        .map(|c| (c.id, c.name, c.tier, c.summary))
        .chain(FOUND);
    let mut items: Vec<ScanItem> = known
        .filter_map(|(id, name, tier, summary)| {
            let parts = found.remove(id)?;
            let id = format!("linux:{distro}:{id}");
            let name = format!("{distro}: {name}");
            Some(item(id, name, tier, summary, parts))
        })
        .collect();

    let script = format!("{FIND_BUILDS}{SCAN_BUILDS}");
    let (_, text) = runner.shell(distro, false, &script, &[])?;
    /// The build folders with their sizes, and the days since the last use of Git.
    type Project<'a> = (Vec<(PathBuf, u64)>, &'a str);
    let mut projects: BTreeMap<&str, Project> = BTreeMap::new();
    for (bytes, fields) in rows(&text) {
        let [project, folder, days] = fields[..] else {
            continue;
        };
        if !folder.contains('\\') {
            let entry = projects.entry(project).or_insert((Vec::new(), days));
            entry.0.push((windows_path(distro, folder), bytes));
        }
    }
    items.extend(projects.into_iter().map(|(project, (parts, days))| {
        let id = format!("linux:{distro}:build:{project}");
        let name = format!("{distro}: Build Folders: {project}");
        let summary = "Made by builds. Your own code stays.";
        let mut item = item(id, name, 2, summary, parts);
        if let Ok(days) = days.parse::<u64>() {
            item.status = format!("Git last used {days} day(s) ago");
        }
        item
    }));
    items.extend(scan_native_docker(runner, distro));
    Ok(items)
}

/// Docker Engine that runs in the distro itself. The engine of Docker Desktop has its own items.
const NATIVE_DOCKER: &str = r#"
command -v docker >/dev/null 2>&1 || exit 0
[ -S /var/run/docker.sock ] || exit 0
os=$(timeout 20 docker -H unix:///var/run/docker.sock info -f '{{.OperatingSystem}}' 2>/dev/null) || exit 0
case $os in ''|*'Docker Desktop'*) exit 0 ;; esac
exec docker -H unix:///var/run/docker.sock "$@"
"#;

fn native_docker(
    runner: &impl Runner,
    distro: &str,
    args: &[&str],
) -> Result<(i32, String), String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    runner.shell(distro, true, NATIVE_DOCKER, &args)
}

/// The id of a Docker item in a distro, and a folder that stands for it.
fn native_docker_item(part: &DockerPart) -> (String, &'static str) {
    let folder = match part.id {
        "build-cache" => "/var/lib/docker/buildkit",
        _ => "/var/lib/docker/image",
    };
    (format!("docker-{}", part.id), folder)
}

fn scan_native_docker(runner: &impl Runner, distro: &str) -> Vec<ScanItem> {
    let sizes = native_docker(runner, distro, &["system", "df", "--format", DOCKER_FORMAT]);
    let Ok((0, text)) = sizes else {
        return Vec::new();
    };
    let sizes = docker_sizes(&text);
    DOCKER
        .iter()
        .filter_map(|part| {
            let bytes = *sizes.get(part.row).filter(|b| **b > 0)?;
            let (id, folder) = native_docker_item(part);
            let id = format!("linux:{distro}:{id}");
            let name = format!("{distro}: {}", part.name);
            let parts = vec![(windows_path(distro, folder), bytes)];
            Some(item(id, name, part.tier, part.summary, parts))
        })
        .collect()
}

/// Docker prints sizes with decimal units, for example `3.2GB (54%)`.
fn docker_bytes(text: &str) -> Option<u64> {
    let size = text.split_whitespace().next()?;
    let unit_at = size.find(|c: char| c.is_ascii_alphabetic())?;
    let number: f64 = size[..unit_at].parse().ok()?;
    let factor = match &size[unit_at..] {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((number * factor) as u64)
}

struct DockerPart {
    id: &'static str,
    /// The name of the row in `docker system df`.
    row: &'static str,
    name: &'static str,
    tier: u8,
    prune: &'static [&'static str],
    summary: &'static str,
}

/// Volumes hold databases, so they are never offered.
const DOCKER: &[DockerPart] = &[
    DockerPart {
        id: "build-cache",
        row: "Build Cache",
        name: "Docker Build Cache",
        tier: 1,
        prune: &["builder", "prune", "--all", "--force"],
        summary: "Saved build steps. The next build is slower once.",
    },
    DockerPart {
        id: "images",
        row: "Images",
        name: "Docker Unused Images",
        tier: 2,
        prune: &["image", "prune", "--all", "--force"],
        summary: "Images without a container. You must pull or build them again.",
    },
];

const DOCKER_FORMAT: &str = "{{.Type}}\t{{.Reclaimable}}";

fn docker_sizes(text: &str) -> BTreeMap<String, u64> {
    text.lines()
        .filter_map(|line| {
            let (kind, size) = line.trim_end().split_once('\t')?;
            Some((kind.to_string(), docker_bytes(size)?))
        })
        .collect()
}

fn docker_reclaimable(runner: &impl Runner) -> Result<BTreeMap<String, u64>, String> {
    let (code, text) = runner.docker(&["system", "df", "--format", DOCKER_FORMAT])?;
    if code != 0 {
        return Err(text.trim().to_string());
    }
    Ok(docker_sizes(&text))
}

pub fn scan_docker(runner: &impl Runner) -> Result<Vec<ScanItem>, String> {
    let sizes = docker_reclaimable(runner)?;
    Ok(DOCKER
        .iter()
        .filter_map(|part| {
            let bytes = *sizes.get(part.row).filter(|b| **b > 0)?;
            let path = PathBuf::from(format!("{DOCKER_PATH}{}", part.id));
            let id = format!("docker:{}", part.id);
            let name = format!("Docker: {}", &part.name["Docker ".len()..]);
            let mut item = item(id, name, part.tier, part.summary, vec![(path, bytes)]);
            item.notes = "Deleted permanently. Containers and volumes stay.".to_string();
            Some(item)
        })
        .collect())
}

fn ok(result: (i32, String)) -> Result<(), String> {
    match result {
        (0, _) => Ok(()),
        (BUSY, text) => Err(format!("Kept, because {} is running in Linux", text.trim())),
        (code, text) => Err(format!(
            "Failed with code {code}: {}",
            text.trim().chars().take(300).collect::<String>()
        )),
    }
}

/// Deletes what the item names and returns the freed bytes. `item.paths` limits it, so a hidden
/// folder stays.
pub fn clean_item(runner: &impl Runner, item: &ScanItem) -> Result<u64, String> {
    if item.paths.is_empty() {
        return Ok(0);
    }
    if let Some(id) = item.rule_id.strip_prefix("docker:") {
        let part = DOCKER
            .iter()
            .find(|p| p.id == id)
            .ok_or("Unknown Docker item")?;
        let before = docker_reclaimable(runner)?;
        ok(runner.docker(part.prune)?)?;
        let after = docker_reclaimable(runner)?;
        let size = |sizes: &BTreeMap<String, u64>| sizes.get(part.row).copied().unwrap_or(0);
        return Ok(size(&before).saturating_sub(size(&after)));
    }

    let distro = distro_of(item).ok_or("Unknown Linux item")?;
    let kind = item.rule_id[6 + distro.len() + 1..].to_string();
    let folders: Vec<String> = item
        .paths
        .iter()
        .filter_map(|p| linux_folder(distro, p))
        .collect();
    if folders.len() != item.paths.len() || folders.iter().any(|f| f.split('/').any(|s| s == ".."))
    {
        return Err("A folder is not part of this distro".to_string());
    }
    let run = |root: bool, script: &str| ok(runner.shell(distro, root, script, &folders)?);

    if kind.starts_with("build:") {
        run(false, &format!("{FIND_BUILDS}{REMOVE_BUILDS}"))?;
        return Ok(item.bytes);
    }
    match kind.as_str() {
        OLD_VERSIONS => run(false, &versions_script(true))?,
        PROJECT_JUNK => run(false, &format!("{JUNK}{REMOVE_JUNK}"))?,
        SNAPS => {
            let is_snap =
                |f: &String| f.starts_with("/var/lib/snapd/snaps/") && f.ends_with(".snap");
            if !folders.iter().all(is_snap) {
                return Err("A file is not a snap".to_string());
            }
            run(true, REMOVE_SNAPS)?;
        }
        _ => return clean_known(runner, distro, &kind, &folders, item),
    }
    Ok(item.bytes)
}

fn clean_known(
    runner: &impl Runner,
    distro: &str,
    kind: &str,
    folders: &[String],
    item: &ScanItem,
) -> Result<u64, String> {
    if let Some(part) = DOCKER.iter().find(|p| native_docker_item(p).0 == kind) {
        ok(native_docker(runner, distro, part.prune)?)?;
        return Ok(item.bytes);
    }
    let cache = CACHES
        .iter()
        .find(|c| c.id == kind)
        .ok_or("Unknown Linux item")?;
    if !folders.iter().all(|f| cache.owns(f)) {
        return Err("A folder is not part of this item".to_string());
    }
    let busy: String = cache
        .programs
        .iter()
        .map(|p| {
            format!(
                "if grep -qx {p} /proc/[0-9]*/comm 2>/dev/null; then echo {p}; exit {BUSY}; fi\n"
            )
        })
        .collect();
    let command = match cache.method {
        Method::Delete if cache.filter.is_empty() => EMPTY_FOLDERS.to_string(),
        Method::Delete => delete_files_script(cache.filter),
        Method::Command(command) => command.to_string(),
        Method::Journal => "journalctl --rotate --vacuum-size=50M".to_string(),
    };
    let script = format!("{busy}{command}");
    ok(runner.shell(distro, cache.root, &script, folders)?)?;

    let measure = measure_script(std::iter::once(cache));
    let after = measured(runner, distro, cache.root, &measure)?;
    let mut left: u64 = rows(&after)
        .filter(|(_, fields)| {
            fields
                .get(1)
                .is_some_and(|f| folders.iter().any(|x| x == f))
        })
        .map(|(bytes, _)| bytes)
        .sum();
    if cache.method == Method::Journal {
        left = left.saturating_sub(JOURNAL_KEEP);
    }
    Ok(item.bytes.saturating_sub(left))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Distro, root, script, and arguments.
    type Call = (String, bool, String, Vec<String>);

    #[derive(Default)]
    struct Mock {
        calls: RefCell<Vec<Call>>,
    }

    impl Runner for Mock {
        fn shell(
            &self,
            distro: &str,
            root: bool,
            script: &str,
            args: &[String],
        ) -> Result<(i32, String), String> {
            self.calls.borrow_mut().push((
                distro.to_string(),
                root,
                script.to_string(),
                args.to_vec(),
            ));
            let text = if script.contains("find \"$HOME\" -xdev -mindepth 1 \\\n  \\( -path") {
                "2048\t/home/a/app\t/home/a/app/node_modules\t40\n"
            } else if script.starts_with(SIZE) && !root {
                "1024\tnpm\t/home/a/.npm/_cacache\n4\tuv\t/home/a/.cache/uv\n"
            } else {
                ""
            };
            Ok((0, text.to_string()))
        }

        fn docker(&self, _: &[&str]) -> Result<(i32, String), String> {
            Ok((
                0,
                "Images\t2GB (50%)\nBuild Cache\t0B\nLocal Volumes\t9GB\n".to_string(),
            ))
        }
    }

    #[test]
    fn a_distro_gives_one_item_for_each_cache_and_project() {
        let items = scan_distro(&Mock::default(), "Ubuntu").unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            ["Ubuntu: npm Cache", "Ubuntu: Build Folders: /home/a/app"]
        );
        assert_eq!(items[0].bytes, 1024 * 1024);
        assert!(items[0].checked_default);
        assert_eq!(
            items[0].paths,
            [PathBuf::from(
                r"\\wsl.localhost\Ubuntu\home\a\.npm\_cacache"
            )]
        );
        assert!(!items[1].checked_default);
        assert_eq!(items[1].status, "Git last used 40 day(s) ago");
    }

    /// A distro of this PC, or a container of another distribution. Scripts of the user get a home
    /// folder that the test made, so they cannot reach real files.
    struct Real {
        container: Option<String>,
        home: String,
    }

    impl Runner for Real {
        fn shell(
            &self,
            distro: &str,
            root: bool,
            script: &str,
            args: &[String],
        ) -> Result<(i32, String), String> {
            let script = if root {
                script.to_string()
            } else {
                format!("HOME='{}'\n{script}", self.home)
            };
            let real = RealRunner { cancel: None };
            let Some(container) = &self.container else {
                return real.shell(distro, root, &script, args);
            };
            let mut command = Command::new("docker.exe");
            command
                .args(["exec", container, "sh", "-c", &script, "wgd"])
                .args(args);
            real.run(command)
        }

        fn docker(&self, _: &[&str]) -> Result<(i32, String), String> {
            Err("not used".to_string())
        }
    }

    const PLANT: &str = r#"
set -e
rm -rf "$HOME"; mkdir -p "$HOME"; cd "$HOME"
put() { mkdir -p "$(dirname "$1")"; head -c 200000 /dev/urandom > "$1"; }
old() { touch -t 202001010000 "$1"; }
put .npm/_cacache/x
put .cache/uv/shared; put .cache/uv/own
mkdir -p app/.venv; ln .cache/uv/shared app/.venv/shared; echo home > app/.venv/pyvenv.cfg
echo x > app/pyproject.toml; echo code > app/main.py; put app/__pycache__/main.pyc
put web/node_modules/a; echo {} > web/package.json; echo code > web/index.js
put php/vendor/a; echo {} > php/composer.json; echo {} > php/composer.lock
mkdir -p nolock/vendor; echo keep > nolock/vendor/keep; echo {} > nolock/composer.json
put .cache/pypoetry/cache/x; put .cache/pypoetry/virtualenvs/env/keep
put .cache/huggingface/hub/model; echo secret > .cache/huggingface/token
put .cache/JetBrains/LocalHistory/keep
put .claude/debug/old; old .claude/debug/old; echo new > .claude/debug/new
put .claude/projects/chat.jsonl; old .claude/projects/chat.jsonl
put .factory/logs/droid.log.2020-01-01; old .factory/logs/droid.log.2020-01-01; echo now > .factory/logs/droid.log
put .local/bin/tool.1798550690.old; echo mine > .local/bin/notes.old
for v in 1.0.0 1.1.0 1.2.0; do put .local/share/claude/versions/$v; done
old .local/share/claude/versions/1.0.0; old .local/share/claude/versions/1.1.0
ln -s "$HOME/.local/share/claude/versions/1.1.0" .local/bin/claude
mkdir -p outside; echo keep > outside/keep; ln -s "$HOME/outside" .npm/_cacache/link
"#;

    const KEPT: [&str; 19] = [
        ".cache/JetBrains/LocalHistory/keep",
        ".cache/huggingface/token",
        ".cache/pypoetry/virtualenvs/env/keep",
        ".claude/debug/new",
        ".claude/projects/chat.jsonl",
        ".factory/logs/droid.log",
        ".local/bin/claude",
        ".local/bin/notes.old",
        ".local/share/claude/versions/1.1.0",
        ".local/share/claude/versions/1.2.0",
        "app/main.py",
        "app/pyproject.toml",
        "nolock/composer.json",
        "nolock/vendor/keep",
        "outside/keep",
        "php/composer.json",
        "php/composer.lock",
        "web/index.js",
        "web/package.json",
    ];

    /// Cleans every item that the scan offers in a planted home folder, and compares what is left.
    #[test]
    #[ignore = "needs WGD_TEST_DISTRO, or WGD_TEST_CONTAINER for another distribution"]
    fn the_scripts_work_in_a_real_distro() {
        let container = std::env::var("WGD_TEST_CONTAINER").ok();
        let distro = std::env::var("WGD_TEST_DISTRO").unwrap_or_else(|_| "test".to_string());
        let mut runner = Real {
            container,
            home: "/tmp/wgd selftest".to_string(),
        };
        let (code, text) = runner.shell(&distro, false, PLANT, &[]).unwrap();
        assert_eq!(code, 0, "{text}");
        // A container is thrown away, so its system folders are cleaned too.
        if runner.container.is_some() {
            let plant = "mkdir -p /var/cache/apt/archives /var/cache/apk /var/cache/dnf /var/cache/pacman/pkg /var/crash
                for f in /var/cache/apt/archives/x.deb /var/cache/apk/x.apk /var/cache/dnf/x.rpm /var/cache/pacman/pkg/x.pkg.tar.zst /var/crash/x /var/log/x.1.gz; do head -c 200000 /dev/urandom > $f; done";
            runner.shell(&distro, true, plant, &[]).unwrap();
        }

        let found = scan_distro(&runner, &distro).unwrap();
        for item in &found {
            let of_system = item
                .paths
                .iter()
                .any(|p| !linux_folder(&distro, p).is_some_and(|f| f.starts_with(&runner.home)));
            if of_system && runner.container.is_none() {
                continue;
            }
            let result = clean_item(&runner, item);
            eprintln!(
                "{} tier {}: {} -> {result:?}",
                item.name, item.tier, item.bytes
            );
            assert!(result.is_ok(), "{}: {result:?}", item.name);
        }

        let list =
            "cd \"$HOME\" && find . \\( -type f -o -type l \\) | sed 's|^./||' | LC_ALL=C sort";
        let (_, left) = runner.shell(&distro, false, list, &[]).unwrap();
        let mut expected: Vec<&str> = KEPT.to_vec();
        expected.sort_unstable();
        let left: Vec<&str> = left.lines().collect();
        assert_eq!(left, expected);
        if runner.container.is_some() {
            let gone = "for f in /var/crash/x /var/log/x.1.gz; do [ ! -e $f ] || echo $f; done";
            let (_, text) = runner.shell(&distro, true, gone, &[]).unwrap();
            assert_eq!(text, "");
        }
        runner.home = String::new();
        let _ = runner.shell(&distro, true, "rm -rf '/tmp/wgd selftest'", &[]);
    }

    #[test]
    fn docker_offers_images_but_never_volumes() {
        let items = scan_docker(&Mock::default()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].rule_id, "docker:images");
        assert_eq!(items[0].bytes, 2_000_000_000);
        assert!(!items[0].checked_default);
    }

    #[test]
    fn a_cleanup_gets_the_folders_as_arguments() {
        let mock = Mock::default();
        let items = scan_distro(&mock, "Ubuntu").unwrap();
        mock.calls.borrow_mut().clear();
        clean_item(&mock, &items[1]).unwrap();
        let calls = mock.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].3, ["/home/a/app/node_modules"]);
        assert!(!calls[0].2.contains("/home/a"));
    }

    #[test]
    fn a_cleanup_refuses_folders_that_are_not_of_the_item() {
        let mock = Mock::default();
        let mut npm = scan_distro(&mock, "Ubuntu").unwrap().remove(0);
        mock.calls.borrow_mut().clear();
        for other in [
            r"\\wsl.localhost\Ubuntu\home\a\Documents",
            r"\\wsl.localhost\Debian\home\a\.npm\_cacache",
            r"C:\Users\a\.npm\_cacache",
        ] {
            npm.paths = vec![PathBuf::from(other)];
            assert!(clean_item(&mock, &npm).is_err(), "{other}");
        }
        assert!(mock.calls.borrow().is_empty());
    }
}
