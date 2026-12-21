//! Dark/light palette, visual-style selection, and dark painting of the native menu bar.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetSysColor, GetSysColorBrush,
    GetWindowDC, MapWindowPoints, RedrawWindow, ReleaseDC, SetBkColor, SetBkMode, SetTextColor,
    COLOR_BTNFACE, DT_CENTER, DT_HIDEPREFIX, DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::Controls::{
    GetComboBoxInfo, COMBOBOXINFO, DRAWITEMSTRUCT, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR,
    LVM_SETTEXTCOLOR, ODS_DISABLED, ODS_GRAYED, ODS_HOTLIGHT, ODS_SELECTED, PBM_SETBARCOLOR,
    PBM_SETBKCOLOR, TVM_SETBKCOLOR, TVM_SETLINECOLOR, TVM_SETTEXTCOLOR,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClientRect, GetMenuBarInfo, GetMenuStringW, GetWindowLongPtrW,
    GetWindowRect, SendMessageW, SetWindowLongPtrW, SetWindowPos, ES_MULTILINE, GWL_EXSTYLE,
    GWL_STYLE, HMENU, MENUBARINFO, MF_BYPOSITION, OBJID_MENU, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WS_EX_STATICEDGE,
};

use super::custom_draw::fill;
use super::win::{class_name, load_system_dll, rgb, to_wide, RawProc};

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const CLR_DEFAULT: u32 = 0xFF00_0000;

pub struct Palette {
    pub bg: u32,
    pub surface: u32,
    pub text: u32,
    pub muted: u32,
    pub border: u32,
    pub accent: u32,
    pub hover: u32,
    /// Selected row with and without focus; `None` keeps the look of the visual style.
    pub selection: Option<(u32, u32)>,
    pub tier1: u32,
    pub tier2: u32,
    pub read_only: u32,
    pub bar_cleanable: u32,
    pub bar_read_only: u32,
    pub gauge_free: u32,
    pub gauge_used: u32,
    pub gauge_reclaim: u32,
}

const DARK: Palette = Palette {
    bg: rgb(0x1E, 0x1E, 0x1E),
    surface: rgb(0x25, 0x25, 0x26),
    text: rgb(0xE6, 0xE6, 0xE6),
    muted: rgb(0xA0, 0xA0, 0xA0),
    border: rgb(0x55, 0x55, 0x55),
    accent: rgb(0x4C, 0xA3, 0xE8),
    hover: rgb(0x3A, 0x3A, 0x3C),
    selection: Some((rgb(0x2C, 0x44, 0x5A), rgb(0x3F, 0x3F, 0x42))),
    tier1: rgb(0x5F, 0xD3, 0x9A),
    tier2: rgb(0xF0, 0xB4, 0x4C),
    read_only: rgb(0x7F, 0xB4, 0xC4),
    bar_cleanable: rgb(0x23, 0x4F, 0x73),
    bar_read_only: rgb(0x3B, 0x46, 0x4C),
    gauge_free: rgb(0x3A, 0x3A, 0x3C),
    gauge_used: rgb(0x3F, 0x78, 0xA8),
    gauge_reclaim: rgb(0x4F, 0xC3, 0x8A),
};

const LIGHT: Palette = Palette {
    bg: rgb(0xF0, 0xF0, 0xF0),
    surface: rgb(0xFF, 0xFF, 0xFF),
    text: rgb(0x00, 0x00, 0x00),
    muted: rgb(0x5A, 0x5A, 0x5A),
    border: rgb(0xB4, 0xB4, 0xB4),
    accent: rgb(0x00, 0x67, 0xC0),
    hover: rgb(0xE0, 0xE0, 0xE0),
    selection: None,
    tier1: rgb(0x0B, 0x7A, 0x4B),
    tier2: rgb(0x9A, 0x5B, 0x00),
    read_only: rgb(0x3C, 0x6A, 0x7A),
    bar_cleanable: rgb(0xBF, 0xDD, 0xF5),
    bar_read_only: rgb(0xDD, 0xE3, 0xE6),
    gauge_free: rgb(0xD6, 0xD6, 0xD6),
    gauge_used: rgb(0x5B, 0x9B, 0xD0),
    gauge_reclaim: rgb(0x2E, 0xA8, 0x6B),
};

/// Active theme plus the dark background brushes, which are deleted on drop.
pub struct Theme {
    dark: Cell<bool>,
    bg_brush: HBRUSH,
    surface_brush: HBRUSH,
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        unsafe {
            Self {
                dark: Cell::new(dark),
                bg_brush: CreateSolidBrush(DARK.bg),
                surface_brush: CreateSolidBrush(DARK.surface),
            }
        }
    }

    pub fn is_dark(&self) -> bool {
        self.dark.get()
    }

    pub fn set_dark(&self, dark: bool) {
        self.dark.set(dark);
    }

    pub fn label(&self) -> &'static str {
        if self.is_dark() {
            "Dark"
        } else {
            "Light"
        }
    }

    pub fn palette(&self) -> &'static Palette {
        if self.is_dark() {
            &DARK
        } else {
            &LIGHT
        }
    }

    pub fn window_color(&self) -> u32 {
        if self.is_dark() {
            DARK.bg
        } else {
            unsafe { GetSysColor(COLOR_BTNFACE) }
        }
    }

    fn window_brush(&self) -> HBRUSH {
        if self.is_dark() {
            self.bg_brush
        } else {
            unsafe { GetSysColorBrush(COLOR_BTNFACE) }
        }
    }

    pub unsafe fn erase_background(&self, hwnd: HWND, hdc: HDC) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        FillRect(hdc, &rc, self.window_brush());
    }

    /// Answers `WM_CTLCOLOR*`. Returns `None` in light mode, where system defaults are correct.
    pub unsafe fn control_color(&self, msg: u32, hdc: HDC, control: HWND) -> Option<LRESULT> {
        if !self.is_dark() {
            return None;
        }
        // Read-only EDIT controls ask with WM_CTLCOLORSTATIC, but must look like content areas.
        let on_window = msg == WM_CTLCOLORBTN
            || (msg == WM_CTLCOLORSTATIC && !class_name(control).eq_ignore_ascii_case("Edit"));
        SetTextColor(hdc, DARK.text);
        if on_window {
            SetBkColor(hdc, DARK.bg);
            Some(self.bg_brush as LRESULT)
        } else {
            SetBkColor(hdc, DARK.surface);
            Some(self.surface_brush as LRESULT)
        }
    }

    /// Styles the title bar, menus, and every child control of `hwnd`, then repaints.
    pub unsafe fn apply(&self, hwnd: HWND) {
        let dark = self.is_dark();
        if let Some(set_attribute) = apis().dwm_set_window_attribute {
            let value = i32::from(dark);
            set_attribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
        }
        if let (Some(set_mode), Some(flush)) = (apis().set_app_mode, apis().flush_menu_themes) {
            set_mode(if dark {
                APP_MODE_FORCE_DARK
            } else {
                APP_MODE_DEFAULT
            });
            flush();
        }
        EnumChildWindows(hwnd, Some(style_child), self as *const Theme as LPARAM);
        refresh_frame(hwnd);
        RedrawWindow(
            hwnd,
            null(),
            null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }

    unsafe fn style_control(&self, hwnd: HWND) {
        let dark = self.is_dark();
        let p = self.palette();
        let explorer = if dark {
            "DarkMode_Explorer"
        } else {
            "Explorer"
        };
        match class_name(hwnd).to_ascii_lowercase().as_str() {
            "syslistview32" => {
                set_window_theme(hwnd, Some(explorer));
                SendMessageW(hwnd, LVM_SETBKCOLOR, 0, p.surface as LPARAM);
                SendMessageW(hwnd, LVM_SETTEXTBKCOLOR, 0, p.surface as LPARAM);
                SendMessageW(hwnd, LVM_SETTEXTCOLOR, 0, p.text as LPARAM);
            }
            "systreeview32" => {
                set_window_theme(hwnd, Some(explorer));
                SendMessageW(hwnd, TVM_SETBKCOLOR, 0, p.surface as LPARAM);
                SendMessageW(hwnd, TVM_SETTEXTCOLOR, 0, p.text as LPARAM);
                SendMessageW(hwnd, TVM_SETLINECOLOR, 0, p.border as LPARAM);
            }
            "sysheader32" => set_window_theme(hwnd, dark.then_some("DarkMode_ItemsView")),
            "combobox" => {
                set_window_theme(hwnd, dark.then_some("DarkMode_CFD"));
                let mut info: COMBOBOXINFO = std::mem::zeroed();
                info.cbSize = size_of::<COMBOBOXINFO>() as u32;
                if GetComboBoxInfo(hwnd, &mut info) != 0 {
                    set_window_theme(info.hwndList, dark.then_some("DarkMode_Explorer"));
                }
            }
            "edit" => {
                let multiline = GetWindowLongPtrW(hwnd, GWL_STYLE) & ES_MULTILINE as isize != 0;
                let name = if multiline {
                    "DarkMode_Explorer"
                } else {
                    "DarkMode_CFD"
                };
                set_window_theme(hwnd, dark.then_some(name));
            }
            // Has no dark visual style, but honors explicit colors when unthemed.
            "msctls_progress32" => {
                set_window_theme(hwnd, dark.then_some(""));
                // The sunken edge would stay light in dark mode.
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_STATICEDGE as isize);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
                refresh_frame(hwnd);
                let (bar, back) = if dark {
                    (p.gauge_reclaim, p.gauge_free)
                } else {
                    (CLR_DEFAULT, CLR_DEFAULT)
                };
                SendMessageW(hwnd, PBM_SETBARCOLOR, 0, bar as LPARAM);
                SendMessageW(hwnd, PBM_SETBKCOLOR, 0, back as LPARAM);
            }
            _ => set_window_theme(hwnd, dark.then_some("DarkMode_Explorer")),
        }
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.bg_brush);
            DeleteObject(self.surface_brush);
        }
    }
}

unsafe extern "system" fn style_child(hwnd: HWND, lparam: LPARAM) -> i32 {
    let theme = &*(lparam as *const Theme);
    theme.style_control(hwnd);
    1
}

unsafe fn refresh_frame(hwnd: HWND) {
    const FLAGS: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
    SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, FLAGS);
}

pub fn detect_system_dark_mode() -> bool {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = to_wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut data_size: u32 = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut data_size,
        )
    };
    status == 0 && data == 0
}

type DwmSetWindowAttributeFn = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
type SetWindowThemeFn = unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32;
type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemesFn = unsafe extern "system" fn();

const APP_MODE_DEFAULT: i32 = 0;
const APP_MODE_FORCE_DARK: i32 = 2;

/// Dark popup menus have no documented API. These `uxtheme` ordinals are stable since build 17763
/// and mean something else on older builds, so they must not be called there.
const ORDINAL_SET_PREFERRED_APP_MODE: usize = 135;
const ORDINAL_FLUSH_MENU_THEMES: usize = 136;
const FIRST_DARK_MODE_BUILD: u32 = 17763;

struct ThemeApis {
    dwm_set_window_attribute: Option<DwmSetWindowAttributeFn>,
    set_window_theme: Option<SetWindowThemeFn>,
    set_app_mode: Option<SetPreferredAppModeFn>,
    flush_menu_themes: Option<FlushMenuThemesFn>,
}

/// The two DLLs stay loaded for the lifetime of the process, like the function pointers.
fn apis() -> &'static ThemeApis {
    static APIS: OnceLock<ThemeApis> = OnceLock::new();
    APIS.get_or_init(|| unsafe {
        let dwm = load_system_dll("dwmapi.dll");
        let ux = load_system_dll("uxtheme.dll");
        let find = |module: HMODULE, name: *const u8| {
            if module.is_null() {
                None
            } else {
                GetProcAddress(module, name)
            }
        };
        let dark_menus = windows_build() >= FIRST_DARK_MODE_BUILD;
        let ordinal = |n: usize| {
            if dark_menus {
                find(ux, n as *const u8)
            } else {
                None
            }
        };
        ThemeApis {
            dwm_set_window_attribute: find(dwm, c"DwmSetWindowAttribute".as_ptr().cast())
                .map(|f| std::mem::transmute::<RawProc, DwmSetWindowAttributeFn>(f)),
            set_window_theme: find(ux, c"SetWindowTheme".as_ptr().cast())
                .map(|f| std::mem::transmute::<RawProc, SetWindowThemeFn>(f)),
            set_app_mode: ordinal(ORDINAL_SET_PREFERRED_APP_MODE)
                .map(|f| std::mem::transmute::<RawProc, SetPreferredAppModeFn>(f)),
            flush_menu_themes: ordinal(ORDINAL_FLUSH_MENU_THEMES)
                .map(|f| std::mem::transmute::<RawProc, FlushMenuThemesFn>(f)),
        }
    })
}

/// `None` restores the default style; `Some("")` turns visual styles off for the control.
unsafe fn set_window_theme(hwnd: HWND, name: Option<&str>) {
    let Some(set_theme) = apis().set_window_theme else {
        return;
    };
    let wide = name.map(to_wide);
    let name_ptr = wide.as_ref().map_or(null(), |w| w.as_ptr());
    let id_list = if name == Some("") { name_ptr } else { null() };
    set_theme(hwnd, name_ptr, id_list);
}

unsafe fn windows_build() -> u32 {
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OsVersionInfo) -> i32;

    let ntdll = to_wide("ntdll.dll");
    let module = GetModuleHandleW(ntdll.as_ptr());
    let Some(proc) = GetProcAddress(module, c"RtlGetVersion".as_ptr().cast()) else {
        return 0;
    };
    let rtl_get_version = std::mem::transmute::<RawProc, RtlGetVersionFn>(proc);
    let mut info: OsVersionInfo = std::mem::zeroed();
    info.size = size_of::<OsVersionInfo>() as u32;
    if rtl_get_version(&mut info) == 0 {
        info.build
    } else {
        0
    }
}

/// Undocumented menu-bar paint messages of the visual-style engine. Windows versions that do not
/// send them keep the light menu bar.
pub const WM_UAHDRAWMENU: u32 = 0x0091;
pub const WM_UAHDRAWMENUITEM: u32 = 0x0092;

#[repr(C)]
struct UahMenu {
    hmenu: HMENU,
    hdc: HDC,
    flags: u32,
}

#[repr(C)]
struct UahDrawMenuItem {
    dis: DRAWITEMSTRUCT,
    menu: UahMenu,
    position: i32,
}

/// Paints the menu bar in dark mode. Returns `false` if the default painting must run.
pub unsafe fn paint_menu_bar(theme: &Theme, hwnd: HWND, msg: u32, lparam: LPARAM) -> bool {
    if !theme.is_dark() || lparam == 0 {
        return false;
    }
    if msg == WM_UAHDRAWMENU {
        let menu = &*(lparam as *const UahMenu);
        let mut info: MENUBARINFO = std::mem::zeroed();
        info.cbSize = size_of::<MENUBARINFO>() as u32;
        if GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut info) == 0 {
            return false;
        }
        let mut window: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut window);
        let rc = RECT {
            left: info.rcBar.left - window.left,
            top: info.rcBar.top - window.top,
            right: info.rcBar.right - window.left,
            bottom: info.rcBar.bottom - window.top,
        };
        FillRect(menu.hdc, &rc, theme.bg_brush);
        return true;
    }

    let item = &*(lparam as *const UahDrawMenuItem);
    let mut label = [0u16; 64];
    let len = GetMenuStringW(
        item.menu.hmenu,
        item.position as u32,
        label.as_mut_ptr(),
        label.len() as i32,
        MF_BYPOSITION,
    );
    let state = item.dis.itemState;
    let hot = state & (ODS_HOTLIGHT | ODS_SELECTED) != 0;
    let disabled = state & (ODS_GRAYED | ODS_DISABLED) != 0;
    let mut rc = item.dis.rcItem;
    let hdc = item.menu.hdc;
    fill(hdc, &rc, if hot { DARK.hover } else { DARK.bg });
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, if disabled { DARK.muted } else { DARK.text });
    DrawTextW(
        hdc,
        label.as_ptr(),
        len,
        &mut rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_HIDEPREFIX,
    );
    true
}

/// Covers the light line that Windows draws between the menu bar and the client area.
pub unsafe fn paint_menu_separator(theme: &Theme, hwnd: HWND) {
    if !theme.is_dark() {
        return;
    }
    let mut client: RECT = std::mem::zeroed();
    let mut window: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    GetWindowRect(hwnd, &mut window);
    MapWindowPoints(hwnd, null_mut(), &mut client as *mut RECT as *mut _, 2);
    let rc = RECT {
        left: client.left - window.left,
        top: client.top - window.top - 1,
        right: client.right - window.left,
        bottom: client.top - window.top,
    };
    let hdc = GetWindowDC(hwnd);
    if !hdc.is_null() {
        FillRect(hdc, &rc, theme.bg_brush);
        ReleaseDC(hwnd, hdc);
    }
}
