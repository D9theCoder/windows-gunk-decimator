//! UI Automation for the Disk Map: each tile is an element with a name and an Invoke pattern.
//! Screen readers can call the providers from other threads, so they read a copy of the tiles and
//! post messages to the window.

// The constants of the Windows API are used in patterns.
#![allow(non_upper_case_globals)]

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use windows::core::{implement, Error, IUnknown, IUnknownImpl, Interface, Result, BSTR};
use windows::Win32::Foundation::{
    E_FAIL, HWND as WinHwnd, LPARAM as WinLparam, WPARAM as WinWparam,
};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragmentRoot, IRawElementProviderFragmentRoot_Impl,
    IRawElementProviderFragment_Impl, IRawElementProviderSimple, IRawElementProviderSimple_Impl,
    NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_LastChild,
    NavigateDirection_NextSibling, NavigateDirection_Parent, NavigateDirection_PreviousSibling,
    ProviderOptions, ProviderOptions_ServerSideProvider, UIA_AutomationFocusChangedEventId,
    UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_GroupControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId, UIA_IsKeyboardFocusablePropertyId,
    UIA_NamePropertyId, UIA_TextControlTypeId, UiaAppendRuntimeId, UiaClientsAreListening,
    UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRect, UiaReturnRawElementProvider,
    UIA_PATTERN_ID, UIA_PROPERTY_ID,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::gfx::Rect;

/// Sent to the map window with the index of a tile.
pub const WM_ACCESS_SELECT: u32 = WM_APP + 20;
pub const WM_ACCESS_OPEN: u32 = WM_APP + 21;

const UIA_ROOT_OBJECT_ID: i32 = -25;

#[derive(Debug, Clone)]
pub struct AccessTile {
    pub name: String,
    pub rect: Rect,
    pub can_open: bool,
}

#[derive(Default)]
struct Content {
    hwnd: isize,
    title: String,
    tiles: Vec<AccessTile>,
    selected: usize,
    focused: bool,
}

#[derive(Default)]
pub struct MapAccess(Mutex<Content>);

impl MapAccess {
    fn lock(&self) -> MutexGuard<'_, Content> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_window(&self, hwnd: HWND) {
        self.lock().hwnd = hwnd as isize;
    }

    pub fn update(&self, title: String, tiles: Vec<AccessTile>) {
        let mut content = self.lock();
        content.title = title;
        content.tiles = tiles;
    }

    /// Tells screen readers which tile the keyboard is on.
    pub fn select(self: &Arc<Self>, index: usize, focused: bool) {
        {
            let mut content = self.lock();
            content.selected = index;
            content.focused = focused;
        }
        unsafe {
            if focused && UiaClientsAreListening().as_bool() {
                let tile = provider(self, Some(index));
                let _ = UiaRaiseAutomationEvent(&tile, UIA_AutomationFocusChangedEventId);
            }
        }
    }
}

/// Answers `WM_GETOBJECT`.
pub unsafe fn object(
    access: &Arc<MapAccess>,
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if lparam as i32 != UIA_ROOT_OBJECT_ID {
        return None;
    }
    let root = provider(access, None);
    Some(UiaReturnRawElementProvider(WinHwnd(hwnd), WinWparam(wparam), WinLparam(lparam), &root).0)
}

fn provider(access: &Arc<MapAccess>, tile: Option<usize>) -> IRawElementProviderSimple {
    let access = Arc::downgrade(access);
    match tile {
        Some(index) => TileProvider { access, index }.into(),
        None => MapProvider { access }.into(),
    }
}

fn gone() -> Error {
    Error::from(E_FAIL)
}

fn screen_rect(hwnd: isize, rect: Rect) -> UiaRect {
    let mut origin = POINT { x: 0, y: 0 };
    unsafe {
        ClientToScreen(hwnd as HWND, &mut origin);
    }
    UiaRect {
        left: f64::from(rect.x) + f64::from(origin.x),
        top: f64::from(rect.y) + f64::from(origin.y),
        width: f64::from(rect.w),
        height: f64::from(rect.h),
    }
}

fn text(value: &str) -> VARIANT {
    VARIANT::from(BSTR::from(value))
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot
)]
struct MapProvider {
    access: Weak<MapAccess>,
}

impl IRawElementProviderSimple_Impl for MapProvider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let content = access.lock();
        Ok(match property {
            UIA_NamePropertyId => text(&content.title),
            UIA_ControlTypePropertyId => VARIANT::from(UIA_GroupControlTypeId.0),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let hwnd = access.lock().hwnd;
        unsafe { UiaHostProviderFromHwnd(WinHwnd(hwnd as _)) }
    }
}

impl IRawElementProviderFragment_Impl for MapProvider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let count = access.lock().tiles.len();
        let index = match direction {
            NavigateDirection_FirstChild if count > 0 => 0,
            NavigateDirection_LastChild if count > 0 => count - 1,
            _ => return Err(Error::empty()),
        };
        provider(&access, Some(index)).cast()
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        // The window handle already identifies the root.
        Err(Error::empty())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        Ok(UiaRect::default())
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Err(Error::empty())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        provider(&access, None).cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for MapProvider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let index = {
            let content = access.lock();
            let mut at = POINT {
                x: x as i32,
                y: y as i32,
            };
            unsafe {
                ScreenToClient(content.hwnd as HWND, &mut at);
            }
            let hit = |t: &AccessTile| t.rect.contains(at.x as f32, at.y as f32);
            content.tiles.iter().position(hit)
        };
        provider(&access, index).cast()
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let selected = {
            let content = access.lock();
            (content.selected < content.tiles.len()).then_some(content.selected)
        };
        provider(&access, Some(selected.ok_or_else(Error::empty)?)).cast()
    }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider
)]
struct TileProvider {
    access: Weak<MapAccess>,
    index: usize,
}

impl TileProvider {
    fn read<T>(&self, read: impl FnOnce(&Content, &AccessTile) -> T) -> Result<T> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let content = access.lock();
        let tile = content.tiles.get(self.index).ok_or_else(gone)?;
        Ok(read(&content, tile))
    }

    fn post(&self, message: u32) -> Result<()> {
        let hwnd = self.read(|content, _| content.hwnd)?;
        unsafe {
            PostMessageW(hwnd as HWND, message, self.index, 0);
        }
        Ok(())
    }
}

impl IRawElementProviderSimple_Impl for TileProvider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        if pattern == UIA_InvokePatternId && self.read(|_, tile| tile.can_open)? {
            Ok(self.to_interface::<IInvokeProvider>().into())
        } else {
            Err(Error::empty())
        }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.read(|content, tile| match property {
            UIA_NamePropertyId => text(&tile.name),
            UIA_ControlTypePropertyId if tile.can_open => VARIANT::from(UIA_ButtonControlTypeId.0),
            UIA_ControlTypePropertyId => VARIANT::from(UIA_TextControlTypeId.0),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(true),
            UIA_HasKeyboardFocusPropertyId => {
                VARIANT::from(content.focused && content.selected == self.index)
            }
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IRawElementProviderFragment_Impl for TileProvider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        let count = access.lock().tiles.len();
        let target = match direction {
            NavigateDirection_Parent => None,
            NavigateDirection_NextSibling if self.index + 1 < count => Some(self.index + 1),
            NavigateDirection_PreviousSibling if self.index > 0 => Some(self.index - 1),
            _ => return Err(Error::empty()),
        };
        provider(&access, target).cast()
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let id = [UiaAppendRuntimeId as i32, self.index as i32];
        unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, id.len() as u32);
            if array.is_null() {
                return Err(gone());
            }
            for (position, value) in id.iter().enumerate() {
                let position = position as i32;
                SafeArrayPutElement(array, &position, std::ptr::from_ref(value).cast())?;
            }
            Ok(array)
        }
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.read(|content, tile| screen_rect(content.hwnd, tile.rect))
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Err(Error::empty())
    }

    fn SetFocus(&self) -> Result<()> {
        self.post(WM_ACCESS_SELECT)
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        let access = self.access.upgrade().ok_or_else(gone)?;
        provider(&access, None).cast()
    }
}

impl IInvokeProvider_Impl for TileProvider_Impl {
    fn Invoke(&self) -> Result<()> {
        self.post(WM_ACCESS_OPEN)
    }
}
