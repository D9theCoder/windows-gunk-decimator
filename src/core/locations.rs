//! The places that a scan can look at: the drives of the PC, the WSL distros, and Docker. The user
//! turns each of them on or off.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
};

use crate::core::context::UserContext;
use crate::core::engine::{drive_letter, format_bytes};
use crate::core::wsl_disk::all_wsl_distros;

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Drive { letter: char, removable: bool },
    Distro(String),
    Docker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub kind: Kind,
    /// Free space of a drive.
    pub free: Option<u64>,
}

impl Location {
    /// The name in the settings file.
    pub fn key(&self) -> String {
        match &self.kind {
            Kind::Drive { letter, .. } => format!("{letter}:"),
            Kind::Distro(name) => format!("wsl:{name}"),
            Kind::Docker => "docker".to_string(),
        }
    }

    pub fn label(&self) -> String {
        match &self.kind {
            Kind::Drive { letter, removable } => {
                let drive = if *removable {
                    format!("{letter}: (removable)")
                } else {
                    format!("{letter}:")
                };
                match self.free {
                    Some(free) => format!("{drive} {} free", format_bytes(free)),
                    None => drive,
                }
            }
            Kind::Distro(name) => format!("{name} (WSL)"),
            Kind::Docker => "Docker".to_string(),
        }
    }

    /// USB drives are often other people's or backups, so the user turns them on.
    pub fn on_by_default(&self) -> bool {
        !matches!(
            self.kind,
            Kind::Drive {
                removable: true,
                ..
            }
        )
    }

    pub fn is_on(&self, choices: &BTreeMap<String, bool>) -> bool {
        choices
            .get(&self.key())
            .copied()
            .unwrap_or_else(|| self.on_by_default())
    }
}

/// What one scan looks at. The default is the fixed rules on every drive, without Linux.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// Drives that the user turned off.
    pub skipped_drives: BTreeSet<char>,
    /// Drives without Windows, which the scan also searches for build folders.
    pub search_drives: Vec<char>,
    pub distros: Vec<String>,
    pub docker: bool,
}

impl Scope {
    pub fn of(
        locations: &[Location],
        choices: &BTreeMap<String, bool>,
        system_drive: char,
    ) -> Self {
        let mut scope = Self::default();
        for location in locations {
            let on = location.is_on(choices);
            match &location.kind {
                Kind::Drive { letter, .. } if !on => {
                    scope.skipped_drives.insert(*letter);
                }
                Kind::Drive { letter, .. } if *letter != system_drive => {
                    scope.search_drives.push(*letter);
                }
                Kind::Distro(name) if on => scope.distros.push(name.clone()),
                Kind::Docker => scope.docker = on,
                _ => {}
            }
        }
        scope
    }

    pub fn detect(ctx: &UserContext, choices: &BTreeMap<String, bool>) -> Self {
        let system = drive_letter(&ctx.windir).unwrap_or('C');
        Self::of(&detect_locations(ctx), choices, system)
    }

    pub fn has_drive_of(&self, path: &Path) -> bool {
        drive_letter(path).is_none_or(|letter| !self.skipped_drives.contains(&letter))
    }
}

/// A test context and the profile of another user must not reach the drives and distros of this
/// session.
fn is_this_session(ctx: &UserContext) -> bool {
    let own = std::env::var_os("USERPROFILE").map(PathBuf::from);
    !ctx.is_synthetic
        && (!ctx.profile_overridden
            || own.is_some_and(|own| {
                own.as_os_str()
                    .eq_ignore_ascii_case(ctx.user_profile.as_os_str())
            }))
}

pub fn detect_locations(ctx: &UserContext) -> Vec<Location> {
    if !is_this_session(ctx) {
        return Vec::new();
    }
    let mut found = drives();
    let distros = all_wsl_distros();
    let is_docker = |name: &str| name.to_ascii_lowercase().starts_with("docker-desktop");
    let mut names: Vec<&str> = distros
        .iter()
        .map(|d| d.name.as_str())
        .filter(|name| !is_docker(name))
        .collect();
    names.sort_unstable_by_key(|name| name.to_ascii_lowercase());
    found.extend(names.into_iter().map(|name| Location {
        kind: Kind::Distro(name.to_string()),
        free: None,
    }));
    if distros.iter().any(|d| is_docker(&d.name)) {
        found.push(Location {
            kind: Kind::Docker,
            free: None,
        });
    }
    found
}

/// Fixed and removable drives that have a readable volume. Network drives are not included.
fn drives() -> Vec<Location> {
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(index, _)| mask & (1 << index) != 0)
        .filter_map(|(_, letter)| {
            let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
            let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
            if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
                return None;
            }
            let (mut free, mut total) = (0u64, 0u64);
            let ok = unsafe {
                GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
            };
            (ok != 0).then_some(Location {
                kind: Kind::Drive {
                    letter,
                    removable: kind == DRIVE_REMOVABLE,
                },
                free: Some(free),
            })
        })
        .collect()
}

/// The virtual disks that WSL and Docker Desktop registered, also if the user moved them to another
/// drive.
pub fn registered_virtual_disks(ctx: &UserContext) -> Vec<PathBuf> {
    if !is_this_session(ctx) {
        return Vec::new();
    }
    let mut disks = Vec::new();
    for distro in all_wsl_distros() {
        // Docker keeps its images in a disk next to the folder of its distro.
        if distro.name.eq_ignore_ascii_case("docker-desktop") {
            if let Some(root) = distro.disk.parent().and_then(Path::parent) {
                disks.push(root.join("disk").join("docker_data.vhdx"));
            }
        }
        disks.push(distro.disk);
    }
    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(letter: char, removable: bool) -> Location {
        Location {
            kind: Kind::Drive { letter, removable },
            free: None,
        }
    }

    fn all() -> Vec<Location> {
        let other = |kind| Location { kind, free: None };
        vec![
            drive('C', false),
            drive('D', false),
            drive('E', true),
            other(Kind::Distro("Ubuntu".to_string())),
            other(Kind::Docker),
        ]
    }

    #[test]
    fn everything_but_removable_drives_is_on_at_first() {
        let scope = Scope::of(&all(), &BTreeMap::new(), 'C');
        assert_eq!(scope.skipped_drives, BTreeSet::from(['E']));
        assert_eq!(scope.search_drives, ['D']);
        assert_eq!(scope.distros, ["Ubuntu"]);
        assert!(scope.docker);
    }

    #[test]
    fn the_choices_of_the_user_win() {
        let choices = [
            ("C:", false),
            ("E:", true),
            ("wsl:Ubuntu", false),
            ("docker", false),
        ]
        .map(|(key, on)| (key.to_string(), on))
        .into();
        let scope = Scope::of(&all(), &choices, 'C');
        assert_eq!(scope.skipped_drives, BTreeSet::from(['C']));
        assert_eq!(scope.search_drives, ['D', 'E']);
        assert!(scope.distros.is_empty() && !scope.docker);
        assert!(!scope.has_drive_of(Path::new(r"c:\x")));
        assert!(scope.has_drive_of(Path::new(r"D:\x")));
        assert!(scope.has_drive_of(Path::new(r"\\wsl.localhost\Ubuntu\home")));
    }
}
