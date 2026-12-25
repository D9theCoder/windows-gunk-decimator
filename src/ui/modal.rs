//! Dialogs inside the main window. A layer dims the window and draws the frame of a card, and the
//! card itself is a child window with real controls. Cards can open on top of each other.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CAccPropServices, IAccPropServices, PROPID_ACC_DESCRIPTION, PROPID_ACC_ROLE,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, UpdateWindow,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC,
};
use windows_sys::Win32::UI::Controls::{NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawMenuBar, FlashWindow,
    GetClientRect, GetDlgCtrlID, GetDlgItem, GetMessageW, GetParent, GetWindowLongPtrW, IsChild,
    IsDialogMessageW, IsIconic, IsWindow, IsWindowVisible, LoadCursorW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, UpdateLayeredWindow, BS_PUSHBUTTON, CREATESTRUCTW, DC_HASDEFID,
    DLGC_BUTTON, DM_GETDEFID, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, HWND_TOP,
    IDCANCEL, IDC_ARROW, IDNO, IDRETRY, IDYES, LWA_ALPHA, MSG, OBJID_CLIENT, SB_VERT,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_ERASEBKGND, WM_GETDLGCODE, WM_LBUTTONDOWN, WM_NCDESTROY, WM_NOTIFY, WM_SIZE, WNDCLASSEXW,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_EX_LAYERED, WS_TABSTOP, WS_VISIBLE,
};

use super::custom_draw::{self, icon, look, ButtonKind, HeaderStyle};
use super::frames::wait_for_frame;
use super::gfx::{Align, Family, Font, Rect, Scale};
use super::theme::{animations_enabled, Theme};
use super::win::{
    create_control, instance, measure_text, place, scale, set_text, show_scroll_bar, to_wide,
};
use super::{get_state, scroll, WindowState};

const LAYER_CLASS: &str = "WgdDimLayer";
const PROMPT_CLASS: &str = "WgdPromptCard";
/// Asks a card for its place. `lparam` points to a `CardPlace`.
pub const WM_CARD_PLACE: u32 = WM_APP + 30;
/// A click outside of the card. `lparam` holds the client position. For the menu bar, `wparam` is
/// the number of the menu, starting with 1.
pub const WM_OUTSIDE_CLICK: u32 = WM_APP + 31;

pub struct CardPlace {
    /// Largest size of the card.
    pub space: (i32, i32),
    pub size: (i32, i32),
    /// Left top corner, or `None` for the center of the window.
    pub at: Option<(i32, i32)>,
    /// Part of the window that stays bright.
    pub spotlight: Option<RECT>,
}

const CARD_RADIUS: f32 = 8.0;
/// The window of a card is smaller than its frame, so that its corners stay inside the round ones.
const CARD_INSET: i32 = 3;
const CARD_MARGIN: i32 = 12;
const FADE: Duration = Duration::from_millis(90);
const ROLE_SYSTEM_DIALOG: i32 = 18;

/// One open dialog.
#[derive(Clone, Copy)]
pub struct Layer {
    dim: HWND,
    card: HWND,
}

/// Font of the title of a card.
pub fn title_font(scale: Scale) -> Font {
    Font::new(Family::Text, 18.0 * scale.0, 600)
}

pub unsafe fn register_class(
    name: &str,
    procedure: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) {
    let class = to_wide(name);
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(procedure);
    wc.hInstance = instance();
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = class.as_ptr();
    // Fails harmlessly if the class exists already.
    RegisterClassExW(&wc);
}

/// Answers `DM_GETDEFID`: Enter presses the button that has the focus.
pub unsafe fn focused_button(card: HWND) -> LRESULT {
    let focus = GetFocus();
    if IsChild(card, focus) == 0
        || SendMessageW(focus, WM_GETDLGCODE, 0, 0) & DLGC_BUTTON as LRESULT == 0
    {
        return 0;
    }
    let id = GetDlgCtrlID(focus);
    (DC_HASDEFID as LRESULT) << 16 | id as LRESULT
}

impl WindowState {
    pub fn has_modal(&self) -> bool {
        !self.modals.borrow().is_empty()
    }

    pub fn top_card(&self) -> Option<HWND> {
        self.modals.borrow().last().map(|layer| layer.card)
    }

    /// Opens a card and returns after it is closed. The window procedure of `class` gets `data` in
    /// `WM_CREATE`, and must clear `card` in `WM_NCDESTROY`. Worker events are still processed.
    pub unsafe fn run_card(
        &self,
        class: &str,
        title: &str,
        description: &str,
        data: *const c_void,
        card: &Cell<HWND>,
        first_focus: i32,
    ) {
        let main = self.hwnd.get();
        register_class(LAYER_CLASS, layer_proc);
        let create = |class: &str, text: &str, ex_style: u32, style: u32, data: *const c_void| {
            let (class, text) = (to_wide(class), to_wide(text));
            CreateWindowExW(
                WS_EX_LAYERED | ex_style,
                class.as_ptr(),
                text.as_ptr(),
                WS_CHILD | style,
                0,
                0,
                0,
                0,
                main,
                null_mut(),
                instance(),
                data,
            )
        };
        let focus_before = GetFocus();
        let dim = create(LAYER_CLASS, "Rest of the window", 0, 0, null());
        let window = create(class, title, WS_EX_CONTROLPARENT, WS_CLIPCHILDREN, data);
        if dim.is_null() || window.is_null() {
            DestroyWindow(dim);
            self.log(&format!("Could not open dialog: {title}"));
            return;
        }
        self.modals.borrow_mut().push(Layer { dim, card: window });
        describe_dialog(window, description);
        self.theme.style_children(window);
        self.place_modals();
        DrawMenuBar(main);
        self.show_layer(Layer { dim, card: window });
        SetFocus(GetDlgItem(window, first_focus));
        if IsIconic(main) != 0 {
            FlashWindow(main, 1);
        }

        let mut msg: MSG = std::mem::zeroed();
        while !card.get().is_null() {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                0 => {
                    // The quit message belongs to the main loop.
                    PostQuitMessage(msg.wParam as i32);
                    break;
                }
                -1 => break,
                _ => {}
            }
            if IsDialogMessageW(card.get(), &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !card.get().is_null() {
            DestroyWindow(card.get());
        }
        self.modals.borrow_mut().retain(|layer| layer.dim != dim);
        if IsWindow(main) == 0 {
            return;
        }
        DestroyWindow(dim);
        DrawMenuBar(main);
        self.restore_focus(focus_before);
    }

    /// Closes a card together with its frame, which would stay as an empty box for a moment.
    pub unsafe fn close_card(&self, card: HWND) {
        let dim = {
            let layers = self.modals.borrow();
            let layer = layers.iter().find(|layer| layer.card == card);
            layer.map(|layer| layer.dim)
        };
        if let Some(dim) = dim {
            ShowWindow(dim, SW_HIDE);
        }
        DestroyWindow(card);
    }

    /// Gives the focus back to `wanted`, or to the open card.
    pub unsafe fn restore_focus(&self, wanted: HWND) {
        let usable = !wanted.is_null()
            && IsWindow(wanted) != 0
            && IsWindowVisible(wanted) != 0
            && IsWindowEnabled(wanted) != 0;
        match self.top_card() {
            Some(card) if !usable || IsChild(card, wanted) == 0 => {
                // The tab order starts at the card.
                SetFocus(card);
            }
            _ if usable => {
                SetFocus(wanted);
            }
            _ => {}
        }
    }

    unsafe fn show_layer(&self, layer: Layer) {
        const FLAGS: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        let fade = animations_enabled() && IsWindowVisible(self.hwnd.get()) != 0;
        let set_opacity = |part: f32| {
            let alpha = (part * 255.0).round() as u8;
            SetLayeredWindowAttributes(layer.card, 0, alpha, LWA_ALPHA);
            let blend = blend(alpha);
            UpdateLayeredWindow(
                layer.dim,
                null_mut(),
                null(),
                null(),
                null_mut(),
                null(),
                0,
                &blend,
                ULW_ALPHA,
            );
        };
        set_opacity(if fade { 0.0 } else { 1.0 });
        SetWindowPos(layer.dim, HWND_TOP, 0, 0, 0, 0, FLAGS);
        SetWindowPos(layer.card, HWND_TOP, 0, 0, 0, 0, FLAGS);
        // Paints before the card becomes visible.
        UpdateWindow(layer.card);
        if fade {
            let start = Instant::now();
            let mut rest = 1.0;
            while rest > 0.0 {
                wait_for_frame();
                rest = (1.0 - start.elapsed().as_secs_f32() / FADE.as_secs_f32()).max(0.0);
                set_opacity(1.0 - rest * rest);
            }
        }
    }

    /// Fits all open cards into the current size of the window.
    pub unsafe fn place_modals(&self) {
        let layers = self.modals.borrow().clone();
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut client);
        if client.right <= 0 || client.bottom <= 0 {
            return;
        }
        let dpi = self.dpi.get();
        let (margin, inset) = (scale(CARD_MARGIN, dpi), scale(CARD_INSET, dpi));
        for layer in layers {
            let edge = margin + inset;
            let space = (client.right - 2 * edge, client.bottom - 2 * edge);
            let mut card = CardPlace {
                space,
                size: space,
                at: None,
                spotlight: None,
            };
            SendMessageW(layer.card, WM_CARD_PLACE, 0, &raw mut card as LPARAM);
            let (w, h) = (card.size.0.min(space.0), card.size.1.min(space.1));
            let center = ((client.right - w) / 2, (client.bottom - h) / 2);
            let (x, y) = card.at.unwrap_or(center);
            let x = x.min(client.right - edge - w).max(edge);
            let y = y.min(client.bottom - edge - h).max(edge);
            const FLAGS: u32 = SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(layer.card, null_mut(), x, y, w, h, FLAGS);
            let frame = RECT {
                left: x - inset,
                top: y - inset,
                right: x + w + inset,
                bottom: y + h + inset,
            };
            let size = (client.right, client.bottom);
            draw_layer(layer.dim, size, &frame, card.spotlight, &self.theme, dpi);
        }
    }

    /// Returns `true` if the user accepts.
    pub unsafe fn confirm(&self, title: &str, text: &str, tone: Tone, accept: &str) -> bool {
        self.ask(title, text, tone, accept, "Cancel") == Answer::Accepted
    }

    /// Shows a message with one button.
    pub unsafe fn tell(&self, title: &str, text: &str, tone: Tone) {
        self.prompt(title, text, tone, (None, None), "Close");
    }

    /// Asks a question. The focus starts on `decline`, so that Enter never starts an action.
    pub unsafe fn ask(
        &self,
        title: &str,
        text: &str,
        tone: Tone,
        accept: &str,
        decline: &str,
    ) -> Answer {
        self.prompt(title, text, tone, (Some(accept), None), decline)
    }

    /// Like [`Self::ask`], with a second action.
    pub unsafe fn ask_two(
        &self,
        title: &str,
        text: &str,
        tone: Tone,
        (accept, other): (&str, &str),
        decline: &str,
    ) -> Answer {
        self.prompt(title, text, tone, (Some(accept), Some(other)), decline)
    }

    unsafe fn prompt(
        &self,
        title: &str,
        text: &str,
        tone: Tone,
        (accept, other): (Option<&str>, Option<&str>),
        decline: &str,
    ) -> Answer {
        register_class(PROMPT_CLASS, prompt_proc);
        let prompt = Prompt {
            state: self,
            title,
            text: text.replace("\r\n", "\n").replace('\n', "\r\n"),
            tone,
            accept,
            other,
            decline,
            answer: Cell::new(Answer::Dismissed),
            hwnd: Cell::new(null_mut()),
        };
        self.run_card(
            PROMPT_CLASS,
            title,
            text,
            (&raw const prompt).cast(),
            &prompt.hwnd,
            IDNO,
        );
        prompt.answer.get()
    }
}

unsafe extern "system" fn layer_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_LBUTTONDOWN {
        let card = get_state(GetParent(hwnd)).and_then(|state| state.top_card());
        if let Some(card) = card {
            SendMessageW(card, WM_OUTSIDE_CLICK, 0, lparam);
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// A screen reader then reads the title and the text when the card opens.
pub unsafe fn describe_dialog(card: HWND, description: &str) {
    let services: windows_core::Result<IAccPropServices> =
        CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER);
    let Ok(services) = services else {
        return;
    };
    let hwnd = windows::Win32::Foundation::HWND(card);
    let object = OBJID_CLIENT as u32;
    let role = VARIANT::from(ROLE_SYSTEM_DIALOG);
    let _ = services.SetHwndProp(hwnd, object, 0, PROPID_ACC_ROLE, &role);
    let text = windows_core::HSTRING::from(description);
    let _ = services.SetHwndPropStr(hwnd, object, 0, PROPID_ACC_DESCRIPTION, &text);
}

fn blend(alpha: u8) -> BLENDFUNCTION {
    BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    }
}

/// Colors of the dim layer. Opacities are from 0 to 1.
struct LayerLook {
    dim: f32,
    shadow: f32,
    fill: u32,
    line: u32,
    radius: f32,
    line_width: f32,
    shadow_size: f32,
    /// Bright part of the window, its frame color, and the width of the frame.
    spotlight: Option<(RECT, u32, f32)>,
}

/// Distance from a point to the edge of a round rectangle, negative inside.
fn edge_distance(rc: &RECT, radius: f32, x: f32, y: f32) -> f32 {
    let half = |a: i32, b: i32| (b - a) as f32 / 2.0;
    let (half_w, half_h) = (half(rc.left, rc.right), half(rc.top, rc.bottom));
    let dx = (x - rc.left as f32 - half_w).abs() - half_w + radius;
    let dy = (y - rc.top as f32 - half_h).abs() - half_h + radius;
    dx.max(dy).min(0.0) + dx.max(0.0).hypot(dy.max(0.0)) - radius
}

/// Pixels of `rc` with `reach` around it, inside of the bitmap.
fn pixels_near(rc: &RECT, reach: f32, width: usize, height: usize) -> [std::ops::Range<usize>; 2] {
    let range = |start: i32, end: i32, limit: usize| {
        let start = (start as f32 - reach).max(0.0) as usize;
        start.min(limit)..((end as f32 + reach).max(0.0) as usize).min(limit)
    };
    [
        range(rc.left, rc.right, width),
        range(rc.top, rc.bottom, height),
    ]
}

/// COLORREF is BGR, and the pixels are RGB.
fn channel(color: u32, shift: u32) -> f32 {
    ((color >> (16 - shift)) & 0xFF) as f32
}

fn paint_spotlight(pixels: &mut [u32], width: usize, look: &LayerLook) {
    let Some((rc, color, ring)) = look.spotlight else {
        return;
    };
    let [columns, rows] = pixels_near(&rc, ring + 1.0, width, pixels.len() / width.max(1));
    for y in rows {
        for x in columns.clone() {
            let edge = edge_distance(&rc, look.radius, x as f32 + 0.5, y as f32 + 0.5);
            let outside = (edge + 0.5).clamp(0.0, 1.0);
            let line = outside * (ring + 0.5 - edge).clamp(0.0, 1.0);
            // A pixel with an alpha of zero would let clicks through to the control below.
            let alpha = (look.dim * outside * (1.0 - line) + line).max(1.0 / 255.0);
            let mut pixel = ((alpha * 255.0).round() as u32) << 24;
            for shift in [0, 8, 16] {
                pixel |= ((channel(color, shift) * line).round() as u32) << shift;
            }
            pixels[y * width + x] = pixel;
        }
    }
}

/// Fills `pixels` (premultiplied BGRA) with the dimmed area and the frame of the card.
fn paint_layer(pixels: &mut [u32], width: usize, frame: &RECT, look: &LayerLook) {
    pixels.fill(((look.dim * 255.0).round() as u32) << 24);
    paint_spotlight(pixels, width, look);
    let height = pixels.len() / width.max(1);
    let offset = look.shadow_size / 3.0;
    let [columns, rows] = pixels_near(frame, look.shadow_size + offset, width, height);
    let distance = |x: f32, y: f32| edge_distance(frame, look.radius, x, y);
    for y in rows {
        for x in columns.clone() {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let edge = distance(px, py);
            let card = (0.5 - edge).clamp(0.0, 1.0);
            let line = (edge + look.line_width + 0.5).clamp(0.0, 1.0);
            let far = (distance(px, py - offset) / look.shadow_size).clamp(0.0, 1.0);
            let shadow = look.shadow * (1.0 - far) * (1.0 - far);
            let below = pixels[y * width + x];
            let below_alpha = (below >> 24) as f32 / 255.0;
            let shaded = 1.0 - (1.0 - below_alpha) * (1.0 - shadow);
            let alpha = card + (1.0 - card) * shaded;
            let mut pixel = ((alpha * 255.0).round() as u32) << 24;
            for shift in [0, 8, 16] {
                let (fill, stroke) = (channel(look.fill, shift), channel(look.line, shift));
                let under = ((below >> shift) & 0xFF) as f32 * (1.0 - shadow);
                let value = (fill + (stroke - fill) * line) * card + under * (1.0 - card);
                pixel |= (value.round() as u32) << shift;
            }
            pixels[y * width + x] = pixel;
        }
    }
}

unsafe fn draw_layer(
    dim: HWND,
    (width, height): (i32, i32),
    frame: &RECT,
    spotlight: Option<RECT>,
    theme: &Theme,
    dpi: u32,
) {
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut c_void = null_mut();
    let bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() || bits.is_null() {
        return;
    }
    let palette = theme.palette();
    let px = |v: f32| v * dpi as f32 / 96.0;
    let look = LayerLook {
        dim: if theme.is_dark() { 0.5 } else { 0.32 },
        shadow: if theme.is_high_contrast() { 0.0 } else { 0.3 },
        fill: palette.window,
        line: palette.line,
        radius: px(CARD_RADIUS),
        line_width: px(1.0).round(),
        shadow_size: px(28.0),
        spotlight: spotlight.map(|rc| (rc, palette.safe, px(2.0).round())),
    };
    let count = width as usize * height as usize;
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), count);
    paint_layer(pixels, width as usize, frame, &look);

    let dc = CreateCompatibleDC(null_mut());
    let old = SelectObject(dc, bitmap);
    let origin = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let blend = blend(255);
    UpdateLayeredWindow(
        dim,
        null_mut(),
        &origin,
        &size,
        dc,
        &origin,
        0,
        &blend,
        ULW_ALPHA,
    );
    SelectObject(dc, old);
    DeleteDC(dc);
    DeleteObject(bitmap);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tone {
    Info,
    Question,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Answer {
    Accepted,
    Declined,
    /// The button between the other two.
    Other,
    /// Closed with Escape, or together with the window.
    Dismissed,
}

/// A short message with one to three buttons.
struct Prompt<'a> {
    state: &'a WindowState,
    title: &'a str,
    text: String,
    tone: Tone,
    accept: Option<&'a str>,
    other: Option<&'a str>,
    decline: &'a str,
    answer: Cell<Answer>,
    hwnd: Cell<HWND>,
}

const IDP_TEXT: usize = 100;

impl Prompt<'_> {
    unsafe fn item(&self, id: i32) -> HWND {
        GetDlgItem(self.hwnd.get(), id)
    }

    fn px(&self, value: i32) -> i32 {
        scale(value, self.state.dpi.get())
    }

    unsafe fn create_controls(&self) {
        let hwnd = self.hwnd.get();
        let font = self.state.font.get();
        let base = WS_CHILD | WS_VISIBLE;
        // An EDIT control can scroll a long text, and the user can copy from it.
        let style = (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
        let text = create_control("EDIT", "", base | style, hwnd, IDP_TEXT, font);
        set_text(text, &self.text);
        let style = HeaderStyle {
            gfx: &self.state.gfx,
            theme: &self.state.theme,
        };
        scroll::install(text, style, |palette| palette.window);
        let button = |label: &str, id: i32| {
            let style = base | WS_TABSTOP | BS_PUSHBUTTON as u32;
            create_control("BUTTON", label, style, hwnd, id as usize, font);
        };
        if let Some(accept) = self.accept {
            button(accept, IDYES);
        }
        if let Some(other) = self.other {
            button(other, IDRETRY);
        }
        button(self.decline, IDNO);
    }

    /// Height of everything except the text.
    fn chrome(&self) -> i32 {
        self.px(20 + 28 + 10 + 20 + 32 + 20)
    }

    unsafe fn wanted_size(&self, space: (i32, i32)) -> (i32, i32) {
        let long = self.text.len() > 320;
        let buttons = self.buttons();
        let widths = buttons.map(|(_, label)| self.button_width(label) + self.px(8));
        let row = widths.sum::<i32>() + 2 * self.px(22);
        let width = self.px(if long { 560 } else { 440 }).max(row).min(space.0);
        let text_h = self.text_height(width - 2 * self.px(22));
        (width, text_h + self.chrome())
    }

    /// From the right to the left.
    fn buttons(&self) -> impl Iterator<Item = (i32, &str)> {
        [
            (IDNO, Some(self.decline)),
            (IDRETRY, self.other),
            (IDYES, self.accept),
        ]
        .into_iter()
        .filter_map(|(id, label)| Some((id, label?)))
    }

    unsafe fn button_width(&self, label: &str) -> i32 {
        let label = measure_text(self.state.font.get(), label, 0).0;
        (label + self.px(40)).max(self.px(104))
    }

    unsafe fn text_height(&self, width: i32) -> i32 {
        measure_text(self.state.font.get(), &self.text, width).1 + self.px(4)
    }

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let margin = self.px(22);
        let inner_w = rc.right - 2 * margin;
        let top = self.px(20 + 28 + 10);
        let button_h = self.px(32);
        let button_y = rc.bottom - self.px(20) - button_h;
        let text_h = (button_y - self.px(20) - top).max(self.px(20));
        let text = self.item(IDP_TEXT as i32);
        show_scroll_bar(text, SB_VERT, self.text_height(inner_w) > text_h + 1);
        place(text, margin, top, inner_w, text_h);
        let mut right = rc.right - margin;
        for (id, label) in self.buttons() {
            let width = self.button_width(label);
            right -= width;
            place(self.item(id), right, button_y, width, button_h);
            right -= self.px(8);
        }
    }

    unsafe fn paint(&self, hdc: HDC) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let palette = self.state.theme.palette();
        let scale = Scale::of(self.state.dpi.get());
        let background = palette.window;
        self.state
            .gfx
            .paint(hdc, &rc, Some(background), background, &|p| {
                let mut x = scale.px(22.0);
                let (top, height) = (scale.px(20.0), scale.px(28.0));
                let sign = match self.tone {
                    Tone::Info => Some((icon::INFO, palette.safe)),
                    Tone::Question => None,
                    Tone::Warning => Some((icon::WARNING, palette.review)),
                };
                if let Some((sign, color)) = sign {
                    let cell = Rect::new(x, top, scale.px(20.0), height);
                    let font = scale.icon(18.0);
                    p.text(&sign.to_string(), cell, font, Align::Center, color);
                    x += scale.px(30.0);
                }
                let title = Rect::new(x, top, rc.right as f32 - x - scale.px(22.0), height);
                p.text(
                    self.title,
                    title,
                    title_font(scale),
                    Align::Left,
                    palette.text,
                );
            });
    }

    unsafe fn close(&self, answer: Answer) {
        self.answer.set(answer);
        self.state.close_card(self.hwnd.get());
    }
}

unsafe extern "system" fn prompt_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let prompt = &*(create.lpCreateParams as *const Prompt);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        prompt.hwnd.set(hwnd);
        prompt.create_controls();
        return 0;
    }
    // `WindowState::prompt` keeps the value alive until WM_NCDESTROY.
    let Some(prompt) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Prompt).as_ref() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    let theme = &prompt.state.theme;
    match msg {
        WM_CARD_PLACE => {
            let card = &mut *(lparam as *mut CardPlace);
            card.size = prompt.wanted_size(card.space);
            0
        }
        WM_SIZE => {
            prompt.layout();
            0
        }
        WM_COMMAND => {
            match (wparam & 0xFFFF) as i32 {
                IDYES => prompt.close(Answer::Accepted),
                IDNO => prompt.close(Answer::Declined),
                IDRETRY => prompt.close(Answer::Other),
                IDCANCEL => prompt.close(Answer::Dismissed),
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            prompt.close(Answer::Dismissed);
            0
        }
        DM_GETDEFID => focused_button(hwnd),
        WM_ERASEBKGND => {
            prompt.paint(wparam as HDC);
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
            theme.control_color(WM_CTLCOLORBTN, wparam as HDC, lparam as HWND, false)
        }
        WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
            let cd = &*(lparam as *const NMCUSTOMDRAW);
            let kind = match (cd.hdr.idFrom as i32, prompt.tone) {
                (IDYES, Tone::Warning) => ButtonKind::Caution,
                (IDYES, _) => ButtonKind::Primary,
                _ if prompt.accept.is_none() => ButtonKind::Primary,
                _ => ButtonKind::Normal,
            };
            let background = Some(theme.palette().window);
            custom_draw::draw_button(cd, &prompt.state.gfx, theme, look(kind, None), background)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            prompt.hwnd.set(null_mut());
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layer_dims_the_window_and_draws_a_round_card() {
        let (width, height) = (200usize, 120usize);
        let mut pixels = vec![0u32; width * height];
        let frame = RECT {
            left: 60,
            top: 40,
            right: 140,
            bottom: 80,
        };
        let light = RECT {
            left: 10,
            top: 10,
            right: 50,
            bottom: 30,
        };
        let look = LayerLook {
            dim: 0.4,
            shadow: 0.3,
            fill: 0x0010_2030,
            line: 0x0040_5060,
            radius: 8.0,
            line_width: 1.0,
            shadow_size: 12.0,
            spotlight: Some((light, 0x0000_00FF, 2.0)),
        };
        paint_layer(&mut pixels, width, &frame, &look);
        let at = |x: usize, y: usize| pixels[y * width + x];
        assert_eq!(at(0, 0), 0x6600_0000);
        // The bright part still takes the clicks.
        assert_eq!(at(30, 20), 0x0100_0000);
        assert_eq!(at(30, 9), 0xFFFF_0000);
        // The color order changes from BGR to RGB.
        assert_eq!(at(100, 60), 0xFF30_2010);
        assert_eq!(at(100, 40), 0xFF60_5040);
        // The corner is not covered, but the shadow is on it.
        assert!(at(60, 40) >> 24 < 0xFF && at(60, 40) >> 24 > 0x66);
        // The window of the card has square corners inside the round frame.
        let inside = CARD_INSET as usize;
        assert_eq!(at(60 + inside, 40 + inside) >> 24, 0xFF);
        for pixel in &pixels {
            let alpha = pixel >> 24;
            assert!([0, 8, 16].iter().all(|s| (pixel >> s) & 0xFF <= alpha));
        }
    }
}
