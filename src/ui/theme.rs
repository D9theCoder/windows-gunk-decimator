//! Dark/light palette, visual-style selection, and dark painting of the native menu bar.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, GetSysColor, GetWindowDC, MapWindowPoints, PatBlt,
    RedrawWindow, ReleaseDC, SetBkColor, SetTextColor, BLACKNESS, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
    COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, HBRUSH, HDC,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::{
    GetComboBoxInfo, COMBOBOXINFO, DRAWITEMSTRUCT, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR,
    LVM_SETTEXTCOLOR, MARGINS, ODS_DISABLED, ODS_GRAYED, ODS_HOTLIGHT, ODS_NOACCEL, ODS_SELECTED,
    TVM_SETBKCOLOR, TVM_SETLINECOLOR, TVM_SETTEXTCOLOR,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClientRect, GetMenuBarInfo, GetMenuStringW, GetWindowLongPtrW,
    GetWindowRect, SendMessageW, SetWindowPos, SystemParametersInfoW, ES_MULTILINE, GWL_STYLE,
    HMENU, MENUBARINFO, MF_BYPOSITION, OBJID_MENU, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_CTLCOLORBTN,
    WM_CTLCOLORSTATIC,
};

use super::gfx::{faded, Align, Graphics, Rect, Scale};
use super::win::{class_name, load_system_dll, rgb, to_wide, window_dpi, RawProc};

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const CORNERS_ROUND: i32 = 2;
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
const BACKDROP_NONE: i32 = 1;
const BACKDROP_MICA: i32 = 2;
/// First Windows 11 build with a documented Mica attribute.
const FIRST_MICA_BUILD: u32 = 22621;

/// Colors carry one meaning each: verdigris is safe to clean, brass needs a review first, and
/// steel is all other space. The names of the values are the parts of an old hard disk.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// Header without Mica, and dialogs.
    pub window: u32,
    /// List, map, and log.
    pub surface: u32,
    pub text: u32,
    pub muted: u32,
    pub line: u32,
    pub hover: u32,
    /// Selected row with and without focus.
    pub selection: (u32, u32),
    pub selection_text: u32,
    pub safe: u32,
    pub on_safe: u32,
    pub safe_tint: u32,
    pub review: u32,
    pub review_tint: u32,
    /// Used space that no rule covers.
    pub steel: u32,
    pub free: u32,
    /// One hue for each top folder of the map, with a stronger color for each level inside it.
    /// Green and brass are missing, because they show what rules can clean.
    pub folders: [[u32; 3]; 4],
    pub tile_text: u32,
    pub on_review: u32,
}

const DARK: Palette = Palette {
    window: rgb(0x20, 0x20, 0x20),
    surface: rgb(0x23, 0x28, 0x2B),
    text: rgb(0xE9, 0xED, 0xEF),
    muted: rgb(0xA3, 0xAF, 0xB6),
    line: rgb(0x3A, 0x42, 0x47),
    hover: rgb(0x2E, 0x35, 0x39),
    selection: (rgb(0x26, 0x48, 0x44), rgb(0x35, 0x3D, 0x42)),
    selection_text: rgb(0xE9, 0xED, 0xEF),
    safe: rgb(0x4C, 0xC5, 0xAE),
    on_safe: rgb(0x06, 0x24, 0x1E),
    safe_tint: rgb(0x25, 0x59, 0x50),
    review: rgb(0xE0, 0xAC, 0x48),
    review_tint: rgb(0x5A, 0x4C, 0x30),
    steel: rgb(0x74, 0x85, 0x91),
    free: rgb(0x3D, 0x46, 0x4C),
    folders: [
        [
            rgb(0x22, 0x40, 0x5F),
            rgb(0x2E, 0x5C, 0x8C),
            rgb(0x38, 0x71, 0xAA),
        ],
        [
            rgb(0x3B, 0x31, 0x63),
            rgb(0x55, 0x46, 0x8F),
            rgb(0x6C, 0x5B, 0xB0),
        ],
        [
            rgb(0x5A, 0x2C, 0x40),
            rgb(0x81, 0x40, 0x5C),
            rgb(0xA3, 0x52, 0x75),
        ],
        [
            rgb(0x39, 0x44, 0x4B),
            rgb(0x4F, 0x5D, 0x66),
            rgb(0x61, 0x71, 0x7C),
        ],
    ],
    tile_text: rgb(0xF2, 0xF5, 0xF7),
    on_review: rgb(0x2A, 0x1D, 0x00),
};

const LIGHT: Palette = Palette {
    window: rgb(0xF3, 0xF3, 0xF3),
    surface: rgb(0xFD, 0xFD, 0xFD),
    text: rgb(0x1A, 0x22, 0x28),
    muted: rgb(0x56, 0x63, 0x6C),
    line: rgb(0xDC, 0xE2, 0xE6),
    hover: rgb(0xEE, 0xF2, 0xF4),
    selection: (rgb(0xD3, 0xEA, 0xE6), rgb(0xE6, 0xEA, 0xED)),
    selection_text: rgb(0x1A, 0x22, 0x28),
    safe: rgb(0x0B, 0x7A, 0x6A),
    on_safe: rgb(0xFF, 0xFF, 0xFF),
    safe_tint: rgb(0xB4, 0xDF, 0xD7),
    review: rgb(0x98, 0x60, 0x00),
    review_tint: rgb(0xF1, 0xDA, 0xAB),
    steel: rgb(0x8A, 0x9A, 0xA6),
    free: rgb(0xD9, 0xE0, 0xE5),
    folders: [
        [
            rgb(0xC6, 0xDA, 0xF2),
            rgb(0x93, 0xB9, 0xE6),
            rgb(0x60, 0x96, 0xD6),
        ],
        [
            rgb(0xDD, 0xD2, 0xF3),
            rgb(0xBD, 0xA8, 0xE8),
            rgb(0x9D, 0x80, 0xDA),
        ],
        [
            rgb(0xF3, 0xD0, 0xDC),
            rgb(0xE6, 0xA3, 0xBA),
            rgb(0xD6, 0x78, 0x97),
        ],
        [
            rgb(0xD3, 0xDA, 0xDF),
            rgb(0xAE, 0xBA, 0xC3),
            rgb(0x8A, 0x9A, 0xA6),
        ],
    ],
    tile_text: rgb(0x1A, 0x22, 0x28),
    on_review: rgb(0xFF, 0xFF, 0xFF),
};

/// Only system colors, as the user selected them.
fn high_contrast_palette() -> Palette {
    let color = |index| unsafe { GetSysColor(index) };
    let (window, text) = (color(COLOR_WINDOW), color(COLOR_WINDOWTEXT));
    let (highlight, highlight_text) = (color(COLOR_HIGHLIGHT), color(COLOR_HIGHLIGHTTEXT));
    Palette {
        window,
        surface: window,
        text,
        muted: text,
        line: text,
        hover: window,
        selection: (highlight, highlight),
        selection_text: highlight_text,
        safe: highlight,
        on_safe: highlight_text,
        safe_tint: highlight,
        review: color(COLOR_HOTLIGHT),
        review_tint: color(COLOR_HOTLIGHT),
        steel: color(COLOR_GRAYTEXT),
        free: window,
        folders: [[window; 3]; 4],
        tile_text: text,
        on_review: window,
    }
}

#[cfg(test)]
thread_local! {
    pub static TEST_HIGH_CONTRAST: Cell<bool> = const { Cell::new(false) };
}

fn is_high_contrast() -> bool {
    #[cfg(test)]
    if TEST_HIGH_CONTRAST.get() {
        return true;
    }
    let mut info: HIGHCONTRASTW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<HIGHCONTRASTW>() as u32;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            &mut info as *mut _ as *mut c_void,
            0,
        )
    };
    ok != 0 && info.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// The Windows setting "Animation effects".
pub fn animations_enabled() -> bool {
    let mut enabled = 1i32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut enabled as *mut i32 as *mut c_void,
            0,
        );
    }
    enabled != 0
}

/// Active theme with its background brushes.
pub struct Theme {
    dark: Cell<bool>,
    high_contrast: Cell<bool>,
    /// Only for the header of the main window.
    mica: Cell<bool>,
    palette: Cell<Palette>,
    window_brush: Cell<HBRUSH>,
    surface_brush: Cell<HBRUSH>,
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        let theme = Self {
            dark: Cell::new(dark),
            high_contrast: Cell::new(false),
            mica: Cell::new(false),
            palette: Cell::new(LIGHT),
            window_brush: Cell::new(null_mut()),
            surface_brush: Cell::new(null_mut()),
        };
        theme.set_dark(dark);
        theme
    }

    pub fn is_dark(&self) -> bool {
        self.dark.get() && !self.high_contrast.get()
    }

    pub fn is_high_contrast(&self) -> bool {
        self.high_contrast.get()
    }

    /// Also reads the high contrast setting again.
    pub fn set_dark(&self, dark: bool) {
        self.dark.set(dark);
        self.high_contrast.set(is_high_contrast());
        let palette = if self.high_contrast.get() {
            high_contrast_palette()
        } else if dark {
            DARK
        } else {
            LIGHT
        };
        self.palette.set(palette);
        unsafe {
            for (brush, color) in [
                (&self.window_brush, palette.window),
                (&self.surface_brush, palette.surface),
            ] {
                let old = brush.replace(CreateSolidBrush(color));
                if !old.is_null() {
                    DeleteObject(old);
                }
            }
        }
    }

    pub fn label(&self) -> &'static str {
        if self.is_high_contrast() {
            "High contrast"
        } else if self.is_dark() {
            "Dark"
        } else {
            "Light"
        }
    }

    pub fn palette(&self) -> Palette {
        self.palette.get()
    }

    /// Background of the header, or `None` if Mica shows through it.
    pub fn header_color(&self) -> Option<u32> {
        (!self.mica.get()).then_some(self.palette().window)
    }

    /// Background of the main window: the header, a thin line, and the content below.
    pub unsafe fn erase_main(&self, hwnd: HWND, hdc: HDC, header_height: i32) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let content = RECT {
            top: header_height,
            ..rc
        };
        FillRect(hdc, &content, self.surface_brush.get());
        rc.bottom = header_height;
        self.fill_header(hdc, &rc);
    }

    /// Black without alpha is transparent for the window manager.
    unsafe fn fill_header(&self, hdc: HDC, rc: &RECT) {
        if self.mica.get() {
            let (width, height) = (rc.right - rc.left, rc.bottom - rc.top);
            PatBlt(hdc, rc.left, rc.top, width, height, BLACKNESS);
        } else {
            FillRect(hdc, rc, self.window_brush.get());
        }
    }

    /// Answers `WM_CTLCOLOR*`. `on_surface` is `true` for the content of the main window.
    pub unsafe fn control_color(
        &self,
        msg: u32,
        hdc: HDC,
        control: HWND,
        on_surface: bool,
    ) -> LRESULT {
        // Read-only EDIT controls ask with WM_CTLCOLORSTATIC, but must look like content areas.
        let on_window = !on_surface
            && (msg == WM_CTLCOLORBTN
                || (msg == WM_CTLCOLORSTATIC && !class_name(control).eq_ignore_ascii_case("Edit")));
        let palette = self.palette();
        SetTextColor(hdc, palette.text);
        if on_window {
            SetBkColor(hdc, palette.window);
            self.window_brush.get() as LRESULT
        } else {
            SetBkColor(hdc, palette.surface);
            self.surface_brush.get() as LRESULT
        }
    }

    /// Turns Mica on for the top `header_height` pixels of the client area, if Windows has it.
    /// GDI text has no alpha channel, so Mica needs `direct2d`.
    pub unsafe fn apply_backdrop(&self, hwnd: HWND, header_height: i32, direct2d: bool) {
        let apis = apis();
        let wanted = direct2d && !self.is_high_contrast() && windows_build() >= FIRST_MICA_BUILD;
        let value = if wanted { BACKDROP_MICA } else { BACKDROP_NONE };
        let set = apis.dwm_set_window_attribute.is_some_and(|set| {
            set(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &value as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            ) >= 0
        });
        let extended = apis.dwm_extend_frame.is_some_and(|extend| {
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: if wanted && set { header_height } else { 0 },
                cyBottomHeight: 0,
            };
            extend(hwnd, &margins) >= 0
        });
        self.mica.set(wanted && set && extended);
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
                APP_MODE_FORCE_LIGHT
            });
            flush();
        }
        self.style_children(hwnd);
        refresh_frame(hwnd);
        RedrawWindow(
            hwnd,
            null(),
            null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }

    pub unsafe fn style_children(&self, hwnd: HWND) {
        EnumChildWindows(hwnd, Some(style_child), self as *const Theme as LPARAM);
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
                SendMessageW(hwnd, TVM_SETLINECOLOR, 0, p.line as LPARAM);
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
            _ => set_window_theme(hwnd, dark.then_some("DarkMode_Explorer")),
        }
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.window_brush.get());
            DeleteObject(self.surface_brush.get());
        }
    }
}

/// Round corners for the open list of a combo box. Windows 10 ignores this.
pub unsafe fn round_popup(hwnd: HWND) {
    if let Some(set_attribute) = apis().dwm_set_window_attribute {
        set_attribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &CORNERS_ROUND as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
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
type DwmExtendFrameFn = unsafe extern "system" fn(HWND, *const MARGINS) -> i32;
type DwmFlushFn = unsafe extern "system" fn() -> i32;
type SetWindowThemeFn = unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32;
type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemesFn = unsafe extern "system" fn();

const APP_MODE_FORCE_DARK: i32 = 2;
/// The user can select the light theme while Windows is dark.
const APP_MODE_FORCE_LIGHT: i32 = 3;

/// Dark popup menus have no documented API. These `uxtheme` ordinals are stable since build 17763
/// and mean something else on older builds, so they must not be called there.
const ORDINAL_SET_PREFERRED_APP_MODE: usize = 135;
const ORDINAL_FLUSH_MENU_THEMES: usize = 136;
const FIRST_DARK_MODE_BUILD: u32 = 17763;

struct ThemeApis {
    dwm_set_window_attribute: Option<DwmSetWindowAttributeFn>,
    dwm_extend_frame: Option<DwmExtendFrameFn>,
    dwm_flush: Option<DwmFlushFn>,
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
            dwm_extend_frame: find(dwm, c"DwmExtendFrameIntoClientArea".as_ptr().cast())
                .map(|f| std::mem::transmute::<RawProc, DwmExtendFrameFn>(f)),
            dwm_flush: find(dwm, c"DwmFlush".as_ptr().cast())
                .map(|f| std::mem::transmute::<RawProc, DwmFlushFn>(f)),
            set_window_theme: find(ux, c"SetWindowTheme".as_ptr().cast())
                .map(|f| std::mem::transmute::<RawProc, SetWindowThemeFn>(f)),
            set_app_mode: ordinal(ORDINAL_SET_PREFERRED_APP_MODE)
                .map(|f| std::mem::transmute::<RawProc, SetPreferredAppModeFn>(f)),
            flush_menu_themes: ordinal(ORDINAL_FLUSH_MENU_THEMES)
                .map(|f| std::mem::transmute::<RawProc, FlushMenuThemesFn>(f)),
        }
    })
}

/// Waits until the desktop shows the next picture. `false` if Windows cannot tell.
pub fn wait_for_composition() -> bool {
    apis()
        .dwm_flush
        .is_some_and(|flush| unsafe { flush() } >= 0)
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

/// Paints the menu bar in the style of the header. While a dialog is open, only the menu
/// `marked` looks active. Returns `false` if the default painting must run.
pub unsafe fn paint_menu_bar(
    theme: &Theme,
    gfx: &Graphics,
    hwnd: HWND,
    has_dialog: bool,
    marked: Option<i32>,
    msg: u32,
    lparam: LPARAM,
) -> bool {
    if theme.is_high_contrast() || lparam == 0 {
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
        theme.fill_header(menu.hdc, &rc);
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
    let label = String::from_utf16_lossy(&label[..len.max(0) as usize]);
    let (before, after) = label.split_once('&').unwrap_or((&label, ""));
    let text = format!("{before}{after}");
    let state = item.dis.itemState;
    let hot = state & (ODS_HOTLIGHT | ODS_SELECTED) != 0;
    let disabled = state & (ODS_GRAYED | ODS_DISABLED) != 0;
    let show_key = state & ODS_NOACCEL == 0 && !after.is_empty();
    let scale = Scale::of(window_dpi(hwnd));
    let palette = theme.palette();
    let marked = marked == Some(item.position);
    let color = if has_dialog && !marked {
        faded(palette.muted, 0.6)
    } else if disabled {
        faded(palette.muted, 1.0)
    } else {
        faded(palette.text, 1.0)
    };
    gfx.paint(
        item.menu.hdc,
        &item.dis.rcItem,
        theme.header_color(),
        palette.window,
        &|p| {
            let rc = Rect::of(&item.dis.rcItem);
            let bounds = Rect::new(0.0, 0.0, rc.w, rc.h);
            if hot {
                let highlight = bounds.inset(scale.px(1.0), scale.px(2.0));
                p.fill_round(highlight, scale.px(4.0), faded(palette.steel, 0.25));
            }
            if marked {
                p.stroke_round(bounds, scale.px(4.0), scale.px(2.0), palette.safe);
            }
            let font = scale.body();
            p.text(&text, bounds, font, Align::Center, color);
            if show_key {
                let left = (bounds.w - p.text_width(&text, font)) / 2.0;
                let start = left + p.text_width(before, font);
                let key: String = after.chars().take(1).collect();
                let y = (bounds.h / 2.0 + scale.px(8.0)).round() - 0.5;
                p.line(
                    (start, y),
                    (start + p.text_width(&key, font), y),
                    1.0,
                    color,
                );
            }
        },
    );
    true
}

/// Covers the light line that Windows draws between the menu bar and the client area.
pub unsafe fn paint_menu_separator(theme: &Theme, hwnd: HWND) {
    if theme.is_high_contrast() {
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
        theme.fill_header(hdc, &rc);
        ReleaseDC(hwnd, hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        let [r, g, b] = [0, 8, 16].map(|shift| {
            let value = f64::from((color >> shift) & 0xFF) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// 4.5 is the minimum of WCAG AA for small text.
    #[test]
    fn all_text_has_enough_contrast() {
        for (name, p) in [("light", LIGHT), ("dark", DARK)] {
            let mut pairs = vec![
                (p.text, p.window),
                (p.text, p.surface),
                (p.muted, p.window),
                (p.muted, p.surface),
                (p.muted, p.hover),
                (p.selection_text, p.selection.0),
                (p.selection_text, p.selection.1),
                (p.on_safe, p.safe),
                (p.on_review, p.review),
            ];
            pairs.extend(p.folders.iter().flatten().map(|&tone| (p.tile_text, tone)));
            for (text, background) in pairs {
                let ratio = contrast(text, background);
                assert!(
                    ratio >= 4.5,
                    "{name}: {text:06x} on {background:06x} is {ratio:.2}"
                );
            }
            for tones in p.folders {
                for (inner, outer) in [
                    (tones[0], p.surface),
                    (tones[1], tones[0]),
                    (tones[2], tones[1]),
                ] {
                    assert!(contrast(inner, outer) >= 1.25, "{name}: {inner:06x}");
                }
            }
        }
    }
}
