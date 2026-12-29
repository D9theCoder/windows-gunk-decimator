//! Space that Windows itself uses. wgd only shows it, because only the tools of Windows can free it
//! in a safe way.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::core::blocklist::HardBlocklist;
use crate::core::context::UserContext;
use crate::core::fs_win32::{
    file_size_exact, get_attributes, measure_path_with, read_dir_win32, WalkLimits,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    OldWindows,
    SetupFiles,
    Hibernation,
    PageFile,
    ComponentStore,
    RestorePoints,
    MemoryDump,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsSpace {
    pub kind: Kind,
    /// `None` if only an administrator can see the size.
    pub bytes: Option<u64>,
    /// Some folders could not be read.
    pub at_least: bool,
}

/// A program of Windows in `System32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tool {
    pub button: &'static str,
    pub program: &'static str,
    pub arguments: &'static str,
    pub as_admin: bool,
    /// The program starts to work at once, so ask the user first with this text.
    pub question: Option<&'static str>,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::OldWindows => "Previous version of Windows",
            Self::SetupFiles => "Setup files of a Windows upgrade",
            Self::Hibernation => "Hibernation file",
            Self::PageFile => "Paging files",
            Self::ComponentStore => "Component store (WinSxS)",
            Self::RestorePoints => "Restore points",
            Self::MemoryDump => "Memory dump of a Windows crash",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::OldWindows => {
                "Only for going back to the version before. Windows deletes it after some days."
            }
            Self::SetupFiles => "Left by an upgrade. Windows can delete them.",
            Self::Hibernation => {
                "Holds the memory while the PC hibernates, and makes the start faster."
            }
            Self::PageFile => "Windows moves memory here when the RAM is full. Leave them on.",
            Self::ComponentStore => {
                "Parts of Windows and its updates. Only Windows can remove old ones."
            }
            Self::RestorePoints => "Older states of Windows for a repair. You can set a limit.",
            Self::MemoryDump => "Only for finding the reason of a blue screen.",
        }
    }

    pub fn tool(self) -> Tool {
        const DISK_CLEANUP: Tool = Tool {
            button: "Open Disk Cleanup",
            program: "cleanmgr.exe",
            arguments: "",
            as_admin: true,
            question: None,
        };
        let settings = |button, program| Tool {
            button,
            program,
            arguments: "",
            as_admin: false,
            question: None,
        };
        match self {
            Self::OldWindows | Self::SetupFiles | Self::MemoryDump => DISK_CLEANUP,
            Self::Hibernation => Tool {
                button: "Turn Off Hibernation",
                program: "powercfg.exe",
                arguments: "/hibernate off",
                as_admin: true,
                question: Some("Windows deletes the hibernation file. The PC can then no longer hibernate, and it can start slower, because Fast Startup needs this file too.\n\nTo turn it on again, run this command as an administrator: powercfg /hibernate on"),
            },
            Self::PageFile => settings("Open Performance Options", "SystemPropertiesPerformance.exe"),
            Self::ComponentStore => Tool {
                button: "Start Windows Cleanup",
                program: "cmd.exe",
                // The window stays open, so that the user can read the result.
                arguments: "/k %SystemRoot%\\System32\\Dism.exe /Online /Cleanup-Image /StartComponentCleanup",
                as_admin: true,
                question: Some("Windows removes old versions of its own parts. This can take many minutes in a separate window. Do not turn off the PC during this time.\n\nIt does not remove an update that is in use."),
            },
            Self::RestorePoints => settings("Open System Protection", "SystemPropertiesProtection.exe"),
        }
    }
}

/// Bytes of all restore points. Only an administrator can ask for them.
pub fn restore_point_bytes(ctx: &UserContext) -> Option<u64> {
    if !ctx.is_elevated || ctx.is_synthetic {
        return None;
    }
    // The text of `vssadmin` has another language on each PC.
    let script = "(Get-CimInstance Win32_ShadowStorage | Measure-Object UsedSpace -Sum).Sum";
    let program = ctx
        .windir
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let output = Command::new(program)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    match text.trim() {
        "" if output.status.success() => Some(0),
        number => number.parse().ok(),
    }
}

/// Largest first. `on_step` gets the name of the part that is measured now.
pub fn measure(
    ctx: &UserContext,
    cancel: &AtomicBool,
    restore_points: impl FnOnce(&UserContext) -> Option<u64>,
    mut on_step: impl FnMut(&str),
) -> Vec<WindowsSpace> {
    let Some(drive) = ctx.windir.parent() else {
        return Vec::new();
    };
    let everything = HardBlocklist::measure_only();
    let folder = |path: &Path, count_links: bool| {
        get_attributes(path)?;
        let limits = WalkLimits {
            cancel: Some(cancel),
            count_links,
            ..Default::default()
        };
        let stats = measure_path_with(path, &[], &everything, &limits);
        // Files with another name in the Windows folder need no extra space.
        let linked: u64 = stats.linked.iter().map(|f| f.bytes).sum();
        let hidden = read_dir_win32(path).is_err();
        Some((stats.bytes.saturating_sub(linked), hidden))
    };
    let mut found = Vec::new();
    let mut add = |kind, bytes, at_least| {
        found.push(WindowsSpace {
            kind,
            bytes,
            at_least,
        });
    };

    for (kind, names) in [
        (Kind::OldWindows, &["Windows.old"][..]),
        (Kind::SetupFiles, &["$WINDOWS.~BT", "$Windows.~WS"][..]),
    ] {
        on_step(kind.name());
        let sizes: Vec<(u64, bool)> = names
            .iter()
            .filter_map(|name| folder(&drive.join(name), false))
            .collect();
        let bytes: u64 = sizes.iter().map(|s| s.0).sum();
        let hidden = sizes.iter().any(|s| s.1);
        if bytes > 0 {
            // Many folders of the old Windows are closed for a standard user.
            add(kind, Some(bytes), hidden || !ctx.is_elevated);
        } else if hidden {
            add(kind, None, false);
        }
    }
    for (kind, files) in [
        (Kind::Hibernation, &["hiberfil.sys"][..]),
        (Kind::PageFile, &["pagefile.sys", "swapfile.sys"][..]),
        (Kind::MemoryDump, &[r"Windows\MEMORY.DMP"][..]),
    ] {
        let sizes = files.iter().filter_map(|f| file_size_exact(&drive.join(f)));
        let bytes: u64 = sizes.sum();
        if bytes > 0 {
            add(kind, Some(bytes), false);
        }
    }
    on_step(Kind::ComponentStore.name());
    if let Some((bytes, hidden)) = folder(&ctx.windir.join("WinSxS"), true) {
        add(Kind::ComponentStore, Some(bytes), hidden);
    }
    on_step(Kind::RestorePoints.name());
    match restore_points(ctx) {
        Some(0) => {}
        bytes => add(Kind::RestorePoints, bytes, false),
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.bytes));
    found
}
