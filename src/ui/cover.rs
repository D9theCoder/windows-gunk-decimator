//! Hides a change that needs more than one step. The user sees the old picture until the new one is
//! complete. Without this, moved controls show old pixels in their new place for some frames.

use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    GetDC, RedrawWindow, ReleaseDC, SelectObject, AC_SRC_OVER, BLENDFUNCTION, RDW_ALLCHILDREN,
    RDW_UPDATENOW, SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClientRect, IsIconic, IsWindowVisible, SetWindowPos,
    UpdateLayeredWindow, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    ULW_ALPHA, ULW_OPAQUE, WS_CHILD, WS_EX_LAYERED,
};

use super::frames::wait_for_frame;
use super::theme::{animations_enabled, wait_for_composition};
use super::win::{instance, to_wide};
use super::WindowState;

/// Shows the new picture when it is dropped.
pub struct Cover<'a> {
    state: &'a WindowState,
    hwnd: HWND,
}

impl WindowState {
    /// `None` if the window is not visible, or if a cover is there already.
    pub unsafe fn cover(&self) -> Option<Cover<'_>> {
        let main = self.hwnd.get();
        if self.covered.get() || IsWindowVisible(main) == 0 || IsIconic(main) != 0 {
            return None;
        }
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(main, &mut client);
        if client.right <= 0 || client.bottom <= 0 {
            return None;
        }
        // A STATIC control lets the pointer through to the controls below.
        let class = to_wide("STATIC");
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED,
            class.as_ptr(),
            null(),
            WS_CHILD,
            0,
            0,
            client.right,
            client.bottom,
            main,
            null_mut(),
            instance(),
            null(),
        );
        if hwnd.is_null() {
            return None;
        }
        show_screen_content(hwnd, main, client.right, client.bottom);
        const FLAGS: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, FLAGS);
        wait_for_composition();
        self.covered.set(true);
        Some(Cover { state: self, hwnd })
    }
}

/// Copies from the screen and not from the window, because only the screen has the final colors of
/// Mica and of the transparent layers.
unsafe fn show_screen_content(cover: HWND, main: HWND, width: i32, height: i32) {
    let mut from = POINT { x: 0, y: 0 };
    ClientToScreen(main, &mut from);
    let screen = GetDC(null_mut());
    let dc = CreateCompatibleDC(screen);
    let bitmap = CreateCompatibleBitmap(screen, width, height);
    let old = SelectObject(dc, bitmap);
    BitBlt(dc, 0, 0, width, height, screen, from.x, from.y, SRCCOPY);
    let origin = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    UpdateLayeredWindow(
        cover,
        null_mut(),
        &origin,
        &size,
        dc,
        &origin,
        0,
        null(),
        ULW_OPAQUE,
    );
    SelectObject(dc, old);
    DeleteObject(bitmap);
    DeleteDC(dc);
    ReleaseDC(null_mut(), screen);
}

impl Cover<'_> {
    /// Changes slowly from the old to the new picture. Windows does the same with Mica and the title
    /// bar after a change of the theme.
    pub unsafe fn fade(self) {
        const TIME: Duration = Duration::from_millis(250);
        if cfg!(test) || !animations_enabled() {
            return;
        }
        let main = self.state.hwnd.get();
        RedrawWindow(main, null(), null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
        let start = Instant::now();
        let mut rest = 1.0;
        while rest > 0.0 {
            rest = (1.0 - start.elapsed().as_secs_f32() / TIME.as_secs_f32()).max(0.0);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: (rest * 255.0).round() as u8,
                AlphaFormat: 0,
            };
            UpdateLayeredWindow(
                self.hwnd,
                null_mut(),
                null(),
                null(),
                null_mut(),
                null(),
                0,
                &blend,
                ULW_ALPHA,
            );
            wait_for_frame();
        }
    }
}

impl Drop for Cover<'_> {
    fn drop(&mut self) {
        unsafe {
            let main = self.state.hwnd.get();
            RedrawWindow(main, null(), null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
            wait_for_composition();
            DestroyWindow(self.hwnd);
        }
        self.state.covered.set(false);
    }
}
