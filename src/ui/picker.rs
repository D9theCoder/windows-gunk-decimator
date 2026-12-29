//! A card with a list of two-line rows. The parts of an item, the changes of the Disk map, large
//! files, duplicates, the space of Windows, and the cleanup history all use it.

use std::cell::{Cell, RefCell};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW, ODS_SELECTED, ODT_COMBOBOX,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, VK_SPACE};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetDlgCtrlID, GetDlgItem, GetWindowLongPtrW, SendMessageW,
    SetWindowLongPtrW, CBN_SELCHANGE, CBS_DROPDOWNLIST, CBS_HASSTRINGS, CBS_OWNERDRAWFIXED,
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CREATESTRUCTW, DM_GETDEFID, GWLP_USERDATA, IDCANCEL,
    LBN_DBLCLK, LBN_KILLFOCUS, LBN_SELCHANGE, LBN_SETFOCUS, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT,
    LBS_NOTIFY, LBS_OWNERDRAWFIXED, LBS_WANTKEYBOARDINPUT, LB_ADDSTRING, LB_GETCURSEL,
    LB_GETITEMRECT, LB_GETTOPINDEX, LB_ITEMFROMPOINT, LB_RESETCONTENT, LB_SETCURSEL,
    LB_SETITEMHEIGHT, LB_SETTOPINDEX, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DRAWITEM, WM_ERASEBKGND,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_NCDESTROY, WM_NOTIFY, WM_SETREDRAW, WM_SIZE,
    WM_VKEYTOITEM, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use super::custom_draw::{self, focus_frame, icon, look, shows_focus, ButtonKind, HeaderStyle};
use super::gfx::{Align, Rect, Scale};
use super::modal::{self, title_font, CardPlace, WM_CARD_PLACE};
use super::win::{create_control, measure_text, place, scale, set_text, to_wide, window_text};
use super::{create_name, dropdown, scroll, WindowState};

pub const CLASS: &str = "WgdPickerClass";
const IDK_HEADER: usize = 3201;
pub const IDK_COMBO: usize = 3202;
pub const IDK_LIST: usize = 3203;
const IDK_FOOTER: usize = 3204;
/// The buttons have the numbers after this one, in their order.
pub const IDK_BUTTON: usize = 3210;
const IDK_CLOSE: usize = IDCANCEL as usize;
/// Enter in a control that is not a button.
const IDK_OK: usize = 1;

const ROW_HEIGHT: i32 = 48;
/// Width of the part of a row with the box or the arrow.
const MARK_WIDTH: i32 = 44;
const CHART_HEIGHT: i32 = 104;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    None,
    Off,
    On,
    /// The user cannot choose this row.
    Locked,
    Closed,
    Open,
}

impl Mark {
    pub fn check(on: bool) -> Self {
        if on {
            Self::On
        } else {
            Self::Off
        }
    }

    fn can_toggle(self) -> bool {
        !matches!(self, Self::None | Self::Locked)
    }

    fn spoken(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Off => ", not selected",
            Self::On => ", selected",
            Self::Locked => ", protected",
            Self::Closed => ", closed",
            Self::Open => ", open",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Good,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub title: String,
    pub detail: String,
    /// At the right end, for example a size.
    pub amount: String,
    pub tone: Tone,
    pub mark: Mark,
    pub heading: bool,
    pub indent: bool,
}

impl Row {
    pub fn new(title: impl Into<String>, detail: impl Into<String>, amount: String) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            amount,
            tone: Tone::Normal,
            mark: Mark::None,
            heading: false,
            indent: false,
        }
    }

    pub fn heading(title: impl Into<String>, amount: String) -> Self {
        Self {
            heading: true,
            ..Self::new(title, "", amount)
        }
    }

    /// For screen readers. The painted row shows the same.
    fn spoken(&self) -> String {
        let mut text = format!("{}{}", self.title, self.mark.spoken());
        for part in [&self.amount, &self.detail] {
            if !part.is_empty() {
                text.push_str(", ");
                text.push_str(part);
            }
        }
        text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The box, the arrow, or the space bar.
    Toggle(usize),
    /// Double click or Enter.
    Open(usize),
    /// Another row is the current one.
    Select,
    /// Another line of the combo box.
    Filter(usize),
    /// Position in `buttons`.
    Button(usize),
}

pub struct Button {
    pub label: String,
    pub width: i32,
    pub primary: bool,
}

pub fn button(label: &str, width: i32) -> Button {
    Button {
        label: label.to_string(),
        width,
        primary: false,
    }
}

pub fn primary(label: &str, width: i32) -> Button {
    Button {
        primary: true,
        ..button(label, width)
    }
}

type OnEvent<'a> = Box<dyn Fn(&Picker, Event) + 'a>;

pub struct Picker<'a> {
    pub state: &'a WindowState,
    title: String,
    header: String,
    footer: RefCell<String>,
    filters: Vec<String>,
    filter: Cell<usize>,
    buttons: Vec<Button>,
    rows: RefCell<Vec<Row>>,
    /// Label and bytes of each bar.
    chart: Vec<(String, u64)>,
    on_event: OnEvent<'a>,
    hwnd: Cell<HWND>,
    frame: Cell<RECT>,
    chart_top: Cell<i32>,
}

impl<'a> Picker<'a> {
    pub fn new(
        state: &'a WindowState,
        title: &str,
        header: &str,
        rows: Vec<Row>,
        buttons: Vec<Button>,
        on_event: impl Fn(&Picker, Event) + 'a,
    ) -> Self {
        Self {
            state,
            title: title.to_string(),
            header: header.to_string(),
            footer: RefCell::default(),
            filters: Vec::new(),
            filter: Cell::new(0),
            buttons,
            rows: RefCell::new(rows),
            chart: Vec::new(),
            on_event: Box::new(on_event),
            hwnd: Cell::new(null_mut()),
            frame: Cell::default(),
            chart_top: Cell::new(0),
        }
    }

    pub fn with_filters(self, filters: Vec<String>, current: usize) -> Self {
        self.filter.set(current);
        Self { filters, ..self }
    }

    pub fn with_chart(self, chart: Vec<(String, u64)>) -> Self {
        Self { chart, ..self }
    }

    pub fn with_footer(self, footer: String) -> Self {
        self.footer.replace(footer);
        self
    }

    /// Shows the card and returns after it is closed.
    pub unsafe fn run(self) {
        modal::register_class(CLASS, window_proc);
        let data = (&raw const self).cast();
        let first = IDK_LIST as i32;
        self.state
            .run_card(CLASS, &self.title, &self.header, data, &self.hwnd, first);
    }

    unsafe fn item(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd.get(), id as i32)
    }

    fn px(&self, value: i32) -> i32 {
        scale(value, self.state.dpi.get())
    }

    pub unsafe fn close(&self) {
        self.state.close_card(self.hwnd.get());
    }

    pub unsafe fn selected(&self) -> Option<usize> {
        let index = SendMessageW(self.item(IDK_LIST), LB_GETCURSEL, 0, 0);
        let index = usize::try_from(index).ok()?;
        (index < self.rows.borrow().len()).then_some(index)
    }

    pub unsafe fn set_footer(&self, text: &str) {
        self.footer.replace(text.to_string());
        set_text(self.item(IDK_FOOTER), text);
        custom_draw::redraw(self.item(IDK_FOOTER));
    }

    pub unsafe fn enable(&self, button: usize, on: bool) {
        let hwnd = self.item(IDK_BUTTON + button);
        // The keyboard does not work while a disabled control has the focus.
        if !on && GetFocus() == hwnd {
            SetFocus(self.item(IDK_LIST));
        }
        EnableWindow(hwnd, i32::from(on));
    }

    pub unsafe fn set_label(&self, button: usize, label: &str) {
        let hwnd = self.item(IDK_BUTTON + button);
        if window_text(hwnd) != label {
            set_text(hwnd, label);
            custom_draw::redraw(hwnd);
        }
    }

    /// Shows other rows and keeps the place in the list.
    pub unsafe fn set_rows(&self, rows: Vec<Row>) {
        let list = self.item(IDK_LIST);
        let top = SendMessageW(list, LB_GETTOPINDEX, 0, 0).max(0);
        let selected = self.selected().unwrap_or(0);
        self.rows.replace(rows);
        self.fill();
        SendMessageW(list, LB_SETTOPINDEX, top as WPARAM, 0);
        let last = self.rows.borrow().len().saturating_sub(1);
        SendMessageW(list, LB_SETCURSEL, selected.min(last), 0);
        SendMessageW(list, LB_SETTOPINDEX, top as WPARAM, 0);
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        custom_draw::redraw(list);
    }

    /// The caller turns the drawing of the list on again.
    unsafe fn fill(&self) {
        let list = self.item(IDK_LIST);
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        let spoken: Vec<String> = self.rows.borrow().iter().map(Row::spoken).collect();
        for text in spoken {
            SendMessageW(list, LB_ADDSTRING, 0, to_wide(&text).as_ptr() as LPARAM);
        }
    }

    unsafe fn send(&self, event: Event) {
        (self.on_event)(self, event);
    }

    unsafe fn toggle(&self, index: usize) {
        let mark = self.rows.borrow().get(index).map(|r| r.mark);
        if mark.is_some_and(Mark::can_toggle) {
            self.send(Event::Toggle(index));
        }
    }

    unsafe fn create_controls(&self) {
        let hwnd = self.hwnd.get();
        let font = self.state.font.get();
        let base = WS_CHILD | WS_VISIBLE;
        let stop = base | WS_TABSTOP;
        let style = HeaderStyle {
            gfx: &self.state.gfx,
            theme: &self.state.theme,
        };
        let label = base | SS_NOPREFIX;
        create_control("STATIC", &self.header, label, hwnd, IDK_HEADER, font);
        if !self.filters.is_empty() {
            create_name(hwnd, "Show");
            let combo_style = (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32;
            let combo_style = stop | WS_VSCROLL | combo_style;
            let combo = create_control("COMBOBOX", "", combo_style, hwnd, IDK_COMBO, font);
            dropdown::install(combo, style);
            for filter in &self.filters {
                SendMessageW(combo, CB_ADDSTRING, 0, to_wide(filter).as_ptr() as LPARAM);
            }
            SendMessageW(combo, CB_SETCURSEL, self.filter.get(), 0);
        }
        create_name(hwnd, &self.title);
        let list_style = LBS_NOTIFY
            | LBS_OWNERDRAWFIXED
            | LBS_HASSTRINGS
            | LBS_NOINTEGRALHEIGHT
            | LBS_WANTKEYBOARDINPUT;
        let list_style = stop | WS_VSCROLL | list_style as u32;
        let list = create_control("LISTBOX", "", list_style, hwnd, IDK_LIST, font);
        scroll::install(list, style, |palette| palette.surface);
        SetWindowSubclass(list, Some(list_subclass), 7, self as *const Self as usize);
        create_control(
            "STATIC",
            &self.footer.borrow(),
            label,
            hwnd,
            IDK_FOOTER,
            font,
        );
        for (index, button) in self.buttons.iter().enumerate() {
            create_control(
                "BUTTON",
                &button.label,
                stop,
                hwnd,
                IDK_BUTTON + index,
                font,
            );
        }
        create_control("BUTTON", "Close", stop, hwnd, IDK_CLOSE, font);
        self.fill();
        SendMessageW(list, LB_SETCURSEL, 0, 0);
        SendMessageW(list, WM_SETREDRAW, 1, 0);
    }

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let px = |v: i32| self.px(v);
        let (margin, gap) = (px(18), px(8));
        let inner = rc.right - 2 * margin;
        let mut y = margin + px(34);
        let header_h = measure_text(self.state.font.get(), &self.header, inner).1;
        place(self.item(IDK_HEADER), margin, y, inner, header_h);
        y += header_h + px(12);

        let button_h = px(32);
        let button_y = rc.bottom - margin - button_h;
        let footer_h = px(20);
        let footer_y = button_y - px(12) - footer_h;
        self.chart_top.set(-1);
        // In a small window, the list is more important.
        if !self.chart.is_empty() && footer_y - y > px(CHART_HEIGHT + 180) {
            self.chart_top.set(y);
            y += px(CHART_HEIGHT) + px(10);
        }
        if !self.filters.is_empty() {
            let width = px(300).min(inner);
            dropdown::place_combo(self.item(IDK_COMBO), margin, y, width, px(30));
            y += px(30) + gap;
        }
        let frame = RECT {
            left: margin,
            top: y,
            right: margin + inner,
            bottom: (footer_y - px(8)).max(y + px(40)),
        };
        let is_first = self.frame.replace(frame).bottom == 0;
        let list = self.item(IDK_LIST);
        SendMessageW(list, LB_SETITEMHEIGHT, 0, px(ROW_HEIGHT) as LPARAM);
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        let list_h = (h - px(12)).max(0);
        place(list, margin + px(1), y + px(6), w - px(3), list_h);
        // The new list had no height, so the selection of its first row scrolled it.
        if is_first {
            SendMessageW(list, LB_SETTOPINDEX, 0, 0);
        }
        place(self.item(IDK_FOOTER), margin, footer_y, inner, footer_h);

        let close_w = px(76);
        let close_x = rc.right - margin - close_w;
        place(self.item(IDK_CLOSE), close_x, button_y, close_w, button_h);
        let mut x = margin;
        for (index, button) in self.buttons.iter().enumerate() {
            let width = px(button.width);
            place(self.item(IDK_BUTTON + index), x, button_y, width, button_h);
            x += width + gap;
        }
        custom_draw::redraw_all(self.hwnd.get());
    }

    unsafe fn paint(&self, hdc: HDC) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let palette = self.state.theme.palette();
        let scale = Scale::of(self.state.dpi.get());
        let back = palette.window;
        self.state.gfx.paint(hdc, &rc, Some(back), back, &|p| {
            let margin = scale.px(18.0);
            let width = rc.right as f32 - 2.0 * margin;
            let title = Rect::new(margin, margin, width, scale.px(28.0));
            let font = title_font(scale);
            p.text(&self.title, title, font, Align::Left, palette.text);
            let frame = Rect::of(&self.frame.get());
            p.fill_round(frame, scale.px(6.0), palette.surface);
            p.stroke_round(frame, scale.px(6.0), 1.0, palette.line);

            if self.chart_top.get() < 0 {
                return;
            }
            let top = self.chart_top.get() as f32;
            let (label_h, value_h) = (scale.px(18.0), scale.px(18.0));
            let bars_h = scale.px(CHART_HEIGHT as f32) - label_h - value_h;
            let base = top + value_h + bars_h;
            let largest = self.chart.iter().map(|c| c.1).max().unwrap_or(0);
            let step = width / self.chart.len() as f32;
            for (index, (label, bytes)) in self.chart.iter().enumerate() {
                let x = margin + step * index as f32;
                let bar_w = (step * 0.6).min(scale.px(44.0));
                let height = custom_draw::proportional_width(*bytes, largest, bars_h);
                let left = x + (step - bar_w) / 2.0;
                let bar = Rect::new(left, base - height, bar_w, height);
                if height > 0.0 {
                    let radius = scale.px(3.0).min(height / 2.0);
                    p.fill_round(bar, radius, palette.safe);
                    let value = Rect::new(x, bar.y - value_h, step, value_h);
                    let text = super::format_bytes(*bytes);
                    p.text(&text, value, scale.small(), Align::Center, palette.text);
                }
                let place = Rect::new(x, base, step, label_h);
                p.text(label, place, scale.small(), Align::Center, palette.muted);
            }
            let line = Rect::new(margin, base, width, 1.0);
            p.fill_rect(line, palette.line);
        });
    }

    unsafe fn on_command(&self, id: usize, code: u32) {
        let current = || self.selected();
        match (id, code) {
            (IDK_LIST, LBN_SELCHANGE) => self.send(Event::Select),
            (IDK_LIST, LBN_DBLCLK) => {
                if let Some(index) = current() {
                    self.send(Event::Open(index));
                }
            }
            (IDK_LIST, LBN_SETFOCUS | LBN_KILLFOCUS) => custom_draw::redraw(self.item(IDK_LIST)),
            (IDK_OK, 0) if GetFocus() == self.item(IDK_LIST) => {
                if let Some(index) = current() {
                    self.send(Event::Open(index));
                }
            }
            (IDK_COMBO, CBN_SELCHANGE) => {
                let index = SendMessageW(self.item(IDK_COMBO), CB_GETCURSEL, 0, 0);
                if let Ok(index) = usize::try_from(index) {
                    self.filter.set(index);
                    self.send(Event::Filter(index));
                }
            }
            (IDK_CLOSE, 0) => self.close(),
            (id, 0) if (IDK_BUTTON..IDK_BUTTON + self.buttons.len()).contains(&id) => {
                self.send(Event::Button(id - IDK_BUTTON));
            }
            _ => {}
        }
    }

    unsafe fn draw_row(&self, dis: &DRAWITEMSTRUCT) {
        let palette = self.state.theme.palette();
        let rows = self.rows.borrow();
        let Some(row) = rows.get(dis.itemID as usize) else {
            return;
        };
        let selected = dis.itemState & ODS_SELECTED != 0;
        let focused = selected && shows_focus(dis.hwndItem);
        let scale = Scale::of(self.state.dpi.get());
        let size = Rect::of(&dis.rcItem);
        let back = palette.surface;
        let gfx = &self.state.gfx;
        gfx.paint(dis.hDC, &dis.rcItem, Some(back), back, &|p| {
            let bounds = Rect::new(0.0, 0.0, size.w, size.h);
            let body = bounds.inset(scale.px(5.0), scale.px(1.0));
            if selected {
                p.fill_round(body, scale.px(4.0), palette.selection.0);
            }
            let color = |normal: u32| {
                if selected {
                    palette.selection_text
                } else {
                    normal
                }
            };
            let (ink, muted) = (color(palette.text), color(palette.muted));
            let start = scale.px(if row.indent { 40.0 } else { 16.0 });
            let mut x = start;
            if row.mark != Mark::None {
                let side = scale.px(18.0);
                let square = Rect::new(start, ((size.h - side) / 2.0).round(), side, side);
                let symbol = |sign: char, ink: u32| {
                    let font = scale.icon(12.0);
                    p.text(&sign.to_string(), square, font, Align::Center, ink);
                };
                match row.mark {
                    Mark::On => {
                        p.fill_round(square, scale.px(4.0), palette.safe);
                        symbol(icon::CHECK, palette.on_safe);
                    }
                    Mark::Off => p.stroke_round(square, scale.px(4.0), scale.px(1.0), muted),
                    Mark::Locked => symbol(icon::LOCK, muted),
                    Mark::Closed => symbol(icon::CHEVRON_RIGHT, muted),
                    Mark::Open => symbol(icon::CHEVRON_DOWN, muted),
                    Mark::None => {}
                }
                x += side + scale.px(12.0);
            } else if row.indent {
                x += scale.px(24.0);
            }
            let end = size.w - scale.px(18.0);
            let amount_w = p.text_width(&row.amount, scale.strong());
            let amount_ink = color(match row.tone {
                Tone::Normal => palette.text,
                Tone::Good => palette.safe,
                Tone::Warning => palette.review,
            });
            let one_line = row.detail.is_empty();
            let line_y = if one_line {
                (size.h - scale.px(21.0)) / 2.0
            } else {
                scale.px(4.0)
            };
            let amount = Rect::new(end - amount_w, line_y, amount_w, scale.px(21.0));
            p.text(&row.amount, amount, scale.strong(), Align::Left, amount_ink);
            let title_w = (end - x - amount_w - scale.px(12.0)).max(0.0);
            let title = Rect::new(x, line_y, title_w, scale.px(21.0));
            let title_ink = if row.heading {
                color(palette.safe)
            } else {
                ink
            };
            p.text(&row.title, title, scale.strong(), Align::Left, title_ink);
            let detail = Rect::new(x, scale.px(25.0), (end - x).max(0.0), scale.px(18.0));
            p.text(&row.detail, detail, scale.small(), Align::Left, muted);
            if focused {
                focus_frame(p, body, scale.px(4.0), &palette, scale);
            }
        });
    }

    unsafe fn draw_button(&self, cd: &NMCUSTOMDRAW) -> LRESULT {
        let index = cd.hdr.idFrom.wrapping_sub(IDK_BUTTON);
        let kind = match self.buttons.get(index) {
            Some(button) if button.primary => ButtonKind::Primary,
            _ => ButtonKind::Normal,
        };
        let (gfx, theme) = (&self.state.gfx, &self.state.theme);
        let back = Some(theme.palette().window);
        custom_draw::draw_button(cd, gfx, theme, look(kind, None), back)
    }

    /// The row whose box is at this place.
    unsafe fn mark_at(&self, list: HWND, lparam: LPARAM) -> Option<usize> {
        let at = POINT {
            x: i32::from(lparam as i16),
            y: i32::from((lparam >> 16) as i16),
        };
        let index = SendMessageW(list, LB_ITEMFROMPOINT, 0, lparam) as usize & 0xFFFF;
        let mut rc: RECT = std::mem::zeroed();
        SendMessageW(list, LB_GETITEMRECT, index, &raw mut rc as LPARAM);
        let rows = self.rows.borrow();
        let row = rows.get(index)?;
        let width = self.px(MARK_WIDTH + if row.indent { 24 } else { 0 });
        let hit = at.x < width && at.y >= rc.top && at.y < rc.bottom;
        (hit && row.mark.can_toggle()).then_some(index)
    }
}

unsafe extern "system" fn list_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let picker = &*(data as *const Picker);
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(list_subclass), id);
    }
    if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK {
        if let Some(index) = picker.mark_at(hwnd, lparam) {
            SetFocus(hwnd);
            SendMessageW(hwnd, LB_SETCURSEL, index, 0);
            picker.toggle(index);
            return 0;
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let picker = &*(create.lpCreateParams as *const Picker);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        picker.hwnd.set(hwnd);
        picker.create_controls();
        picker.send(Event::Select);
        return 0;
    }
    // `Picker::run` keeps the value alive until WM_NCDESTROY.
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Picker;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let picker = &*ptr;
    match msg {
        WM_SIZE => {
            picker.layout();
            0
        }
        WM_CARD_PLACE => {
            let card = &mut *(lparam as *mut CardPlace);
            card.size = (picker.px(820), picker.px(620));
            0
        }
        DM_GETDEFID => modal::focused_button(hwnd),
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            let is_list = GetDlgCtrlID(dis.hwndItem) as usize == IDK_LIST;
            if dis.CtlType == ODT_COMBOBOX || !is_list {
                dropdown::draw_row(dis, &picker.state.gfx, &picker.state.theme);
            } else {
                picker.draw_row(dis);
            }
            1
        }
        WM_VKEYTOITEM => {
            if wparam & 0xFFFF == VK_SPACE as usize {
                picker.toggle((wparam >> 16) & 0xFFFF);
                return -2;
            }
            -1
        }
        WM_COMMAND => {
            picker.on_command(wparam & 0xFFFF, ((wparam >> 16) & 0xFFFF) as u32);
            0
        }
        WM_CLOSE => {
            picker.close();
            0
        }
        WM_ERASEBKGND => {
            picker.paint(wparam as HDC);
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => picker
            .state
            .theme
            .control_color(msg, wparam as HDC, lparam as HWND, false),
        WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
            picker.draw_button(&*(lparam as *const NMCUSTOMDRAW))
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            picker.hwnd.set(null_mut());
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
