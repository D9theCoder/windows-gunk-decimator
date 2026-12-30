use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn expand_short_path(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if !raw.contains('~') {
        return path;
    }
    let wide: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
    let needed = unsafe { GetLongPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return path;
    }
    let mut buf = vec![0u16; needed as usize];
    let written = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if written == 0 || written as usize >= buf.len() {
        return path;
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..written as usize]))
}

#[derive(Debug, Clone)]
pub struct UserContext {
    pub user_profile: PathBuf,
    pub local_app_data: PathBuf,
    pub app_data: PathBuf,
    pub temp: PathBuf,
    pub windir: PathBuf,
    pub program_files: PathBuf,
    pub program_files_x86: PathBuf,
    pub program_data: PathBuf,
    pub is_elevated: bool,
    pub profile_overridden: bool,
    pub is_synthetic: bool,
}

impl UserContext {
    pub fn from_env() -> Self {
        Self::with_user_profile(None)
    }

    pub fn with_user_profile(override_dir: Option<&Path>) -> Self {
        let windir = std::env::var_os("WINDIR")
            .or_else(|| std::env::var_os("SystemRoot"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));

        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));

        let program_files_x86 = std::env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));

        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));

        let (user_profile, local_app_data, app_data, temp, profile_overridden) =
            if let Some(dir) = override_dir {
                let profile = dir.to_path_buf();
                let local = profile.join("AppData").join("Local");
                let roaming = profile.join("AppData").join("Roaming");
                let tmp = local.join("Temp");
                (profile, local, roaming, tmp, true)
            } else {
                let profile = expand_short_path(
                    std::env::var_os("USERPROFILE")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Default")),
                );
                let local = expand_short_path(
                    std::env::var_os("LOCALAPPDATA")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| profile.join("AppData").join("Local")),
                );
                let roaming = expand_short_path(
                    std::env::var_os("APPDATA")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| profile.join("AppData").join("Roaming")),
                );
                let tmp = expand_short_path(
                    std::env::var_os("TEMP")
                        .or_else(|| std::env::var_os("TMP"))
                        .map(PathBuf::from)
                        .unwrap_or_else(|| local.join("Temp")),
                );
                (profile, local, roaming, tmp, false)
            };

        Self {
            user_profile,
            local_app_data,
            app_data,
            temp,
            windir,
            program_files,
            program_files_x86,
            program_data,
            is_elevated: is_process_elevated(),
            profile_overridden,
            is_synthetic: false,
        }
    }

    /// Creates an isolated synthetic context rooted under `root` for unit/integration tests.
    pub fn synthetic_for_test(root: &Path) -> Self {
        let user_profile = root.join("profile");
        let local_app_data = user_profile.join("AppData").join("Local");
        let app_data = user_profile.join("AppData").join("Roaming");
        let temp = local_app_data.join("Temp");
        Self {
            user_profile,
            local_app_data,
            app_data,
            temp,
            windir: root.join("Windows"),
            program_files: root.join("Program Files"),
            program_files_x86: root.join("Program Files (x86)"),
            program_data: root.join("ProgramData"),
            is_elevated: false,
            profile_overridden: true,
            is_synthetic: true,
        }
    }

    pub fn lookup_env(&self, name: &str) -> Option<PathBuf> {
        match name.to_ascii_uppercase().as_str() {
            "USERPROFILE" => Some(self.user_profile.clone()),
            "LOCALAPPDATA" => Some(self.local_app_data.clone()),
            "APPDATA" => Some(self.app_data.clone()),
            "TEMP" | "TMP" => Some(self.temp.clone()),
            "WINDIR" | "SYSTEMROOT" => Some(self.windir.clone()),
            "PROGRAMFILES" => Some(self.program_files.clone()),
            "PROGRAMFILES(X86)" => Some(self.program_files_x86.clone()),
            "PROGRAMDATA" => Some(self.program_data.clone()),
            // The default library. `expand_env_and_globs` also finds the others.
            "STEAMLIBRARIES" => Some(self.program_files_x86.join("Steam")),
            _ => {
                if self.is_synthetic {
                    None
                } else {
                    std::env::var_os(name).map(PathBuf::from)
                }
            }
        }
    }

    pub fn profile_display_name(&self) -> String {
        self.user_profile
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.user_profile.to_string_lossy().into_owned())
    }
}

pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut return_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut return_len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}
