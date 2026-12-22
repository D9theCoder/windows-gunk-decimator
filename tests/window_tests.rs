//! Starts the real `wgd.exe` with a synthetic profile and looks at it from the outside, as a screen
//! reader does. The window is never active and stays outside of the screen.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND as WinHwnd;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, TreeScope_Descendants,
    UIA_TitleBarControlTypeId,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, PostMessageW, SetWindowPlacement, IDNO, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
    WINDOWPLACEMENT, WM_CLOSE, WM_COMMAND,
};

const SCAN: usize = 1001;
const DISK_MAP: usize = 1026;
const TUTORIAL: usize = 1032;

struct App {
    process: HANDLE,
    id: u32,
}

impl App {
    fn start(exe: &Path, profile: &Path, without_direct2d: bool) -> Self {
        let mut command: Vec<u16> = format!(
            "\"{}\" --user-profile \"{}\"",
            exe.display(),
            profile.display()
        )
        .encode_utf16()
        .chain([0])
        .collect();
        let mut environment: Vec<u16> = Vec::new();
        for (name, value) in std::env::vars() {
            environment.extend(format!("{name}={value}\0").encode_utf16());
        }
        if without_direct2d {
            environment.extend("WGD_NO_GPU=1\0".encode_utf16());
        }
        environment.push(0);
        unsafe {
            let mut startup: STARTUPINFOW = std::mem::zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.dwFlags = STARTF_USESHOWWINDOW;
            startup.wShowWindow = SW_SHOWMINNOACTIVE as u16;
            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            let started = CreateProcessW(
                null(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                null(),
                &startup,
                &mut info,
            );
            assert_ne!(started, 0, "wgd.exe did not start");
            CloseHandle(info.hThread);
            Self {
                process: info.hProcess,
                id: info.dwProcessId,
            }
        }
    }

    fn is_running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) != WAIT_OBJECT_0 }
    }

    /// Waits for the main window and shows it outside of the screen.
    fn window(&self) -> HWND {
        let hwnd = self.wait_for("the main window", || find_main_window(self.id));
        unsafe {
            let mut place: WINDOWPLACEMENT = std::mem::zeroed();
            place.length = size_of::<WINDOWPLACEMENT>() as u32;
            place.showCmd = SW_SHOWNOACTIVATE as u32;
            place.rcNormalPosition = RECT {
                left: -20_000,
                top: -20_000,
                right: -18_800,
                bottom: -19_200,
            };
            SetWindowPlacement(hwnd, &place);
        }
        hwnd
    }

    fn wait_for<T>(&self, what: &str, find: impl Fn() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(found) = find() {
                return found;
            }
            assert!(self.is_running(), "wgd.exe ended while waiting for {what}");
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn close(self, hwnd: HWND) {
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
            assert_eq!(WaitForSingleObject(self.process, 20_000), WAIT_OBJECT_0);
            let mut code = u32::MAX;
            GetExitCodeProcess(self.process, &mut code);
            assert_eq!(code, 0);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        unsafe {
            if self.is_running() {
                TerminateProcess(self.process, 1);
            }
            CloseHandle(self.process);
        }
    }
}

fn find_main_window(process: u32) -> Option<HWND> {
    struct Search {
        process: u32,
        found: HWND,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        let search = &mut *(data as *mut Search);
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        let mut name = [0u16; 64];
        let length = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        let name = String::from_utf16_lossy(&name[..length.max(0) as usize]);
        if owner == search.process && name == "WgdMainWindowClass" && IsWindowVisible(hwnd) != 0 {
            search.found = hwnd;
            return 0;
        }
        1
    }
    let mut search = Search {
        process,
        found: null_mut(),
    };
    unsafe {
        EnumWindows(Some(visit), &raw mut search as LPARAM);
    }
    (!search.found.is_null()).then_some(search.found)
}

fn question(main: HWND) -> Option<HWND> {
    let class: Vec<u16> = "WgdPromptCard\0".encode_utf16().collect();
    let card = unsafe { FindWindowExW(main, null_mut(), class.as_ptr(), null()) };
    (!card.is_null()).then_some(card)
}

fn title(hwnd: HWND) -> String {
    let mut text = [0u16; 128];
    let length = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..length.max(0) as usize])
}

struct Element {
    name: String,
    class: String,
    focusable: bool,
}

fn text(value: windows::core::Result<windows::core::BSTR>) -> String {
    value.map_or(String::new(), |text| String::from_utf16_lossy(&text))
}

fn elements(automation: &IUIAutomation, main: HWND) -> Vec<Element> {
    unsafe {
        let root: IUIAutomationElement = automation.ElementFromHandle(WinHwnd(main)).unwrap();
        let every = automation.ControlViewCondition().unwrap();
        let all = root.FindAll(TreeScope_Descendants, &every).unwrap();
        (0..all.Length().unwrap())
            .filter_map(|index| all.GetElement(index).ok())
            .map(|element| Element {
                name: text(element.CurrentName()),
                class: text(element.CurrentClassName()),
                // The title bar belongs to Windows, and it never has a name.
                focusable: element.CurrentControlType() != Ok(UIA_TitleBarControlTypeId)
                    && element
                        .CurrentIsKeyboardFocusable()
                        .is_ok_and(|b| b.as_bool()),
            })
            .collect()
    }
}

fn check_names(found: &[Element], expected: &[&str]) {
    let names: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
    let unnamed: Vec<&str> = found
        .iter()
        .filter(|e| e.focusable && e.name.is_empty())
        .map(|e| e.class.as_str())
        .collect();
    assert!(unnamed.is_empty(), "no name: {unnamed:?} in {names:?}");
    for name in expected {
        assert!(names.contains(name), "no {name} in {names:?}");
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exercise(name: &str, without_direct2d: bool) {
    let root = std::env::temp_dir().join(format!("wgd-window-{name}-{}", std::process::id()));
    let _cleanup = Folder(root.clone());
    let cache = root.join(r"profile\AppData\Local\npm-cache\_cacache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("a.bin"), vec![0u8; 100_000]).unwrap();
    // wgd keeps its state next to the program.
    let exe = root.join("app").join("wgd.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_wgd"), &exe).unwrap();
    // A test must not ask GitHub for a new version.
    let settings = exe.with_file_name("wgd-settings.json");
    std::fs::write(&settings, r#"{"check_updates":false}"#).unwrap();
    let profile = root.join("profile");

    let automation: IUIAutomation = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap()
    };

    let app = App::start(&exe, &profile, without_direct2d);
    let main = app.window();
    let card = app.wait_for("the first question", || question(main));
    assert_eq!(title(card), "New here?");
    unsafe {
        PostMessageW(card, WM_COMMAND, IDNO as usize, 0);
    }
    app.wait_for("the end of the question", || {
        (unsafe { IsWindow(card) } == 0).then_some(())
    });
    unsafe {
        PostMessageW(main, WM_COMMAND, SCAN, 0);
    }
    let found = app.wait_for("the result of the scan", || {
        let found = elements(&automation, main);
        let listed = found.iter().any(|e| e.name.starts_with("Developer tools,"));
        listed.then_some(found)
    });
    check_names(
        &found,
        &[
            "Clean up",
            "Disk map",
            "Tutorial",
            "Preview only",
            "Preview cleanup",
            "Search",
            "Type or group",
            "Items to clean",
        ],
    );
    let show = |command: usize, wanted: &'static str| {
        unsafe {
            PostMessageW(main, WM_COMMAND, command, 0);
        }
        app.wait_for(wanted, || {
            let found = elements(&automation, main);
            found.iter().any(|e| e.name == wanted).then_some(found)
        })
    };
    check_names(&show(DISK_MAP, "Measure"), &["Drive or folder to measure"]);
    check_names(&show(TUTORIAL, "Next"), &["Back", "Next"]);
    app.close(main);

    // The question comes only once. The last results are there at once, and a new scan starts.
    let app = App::start(&exe, &profile, without_direct2d);
    let main = app.window();
    let old = app.wait_for("the last results", || {
        let found = elements(&automation, main);
        let listed = found.iter().any(|e| e.name.starts_with("Developer tools,"));
        listed.then_some(found)
    });
    assert!(old.iter().any(|e| e.name == "Items to clean"));
    app.wait_for("the end of the new scan", || {
        let found = elements(&automation, main);
        (!found.iter().any(|e| e.name == "Stop")).then_some(())
    });
    assert!(app.is_running() && question(main).is_none());
    // An administrator can measure faster. The button must not start anything in this test.
    unsafe {
        PostMessageW(main, WM_COMMAND, DISK_MAP, 0);
    }
    app.wait_for("the page with the map", || {
        let found = elements(&automation, main);
        let names = ["Measure faster as Admin", "Administrator"];
        found
            .iter()
            .any(|e| names.contains(&e.name.as_str()))
            .then_some(())
    });
    app.close(main);
}

#[test]
fn the_program_starts_scans_and_names_all_controls() {
    exercise("gpu", false);
}

#[test]
fn the_program_works_without_a_graphics_driver() {
    exercise("gdi", true);
}
