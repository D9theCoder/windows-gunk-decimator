//! Custom drawing of standard controls: buttons, list rows, list header, and the filter hint. The
//! controls stay real Win32 controls, so keyboard, focus, and screen readers work without more code.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, ExcludeClipRect, FillRect, GetDC, GetWindowDC, InvalidateRect, OffsetRect,
    RedrawWindow, ReleaseDC, SelectObject, SetBkMode, SetTextColor, UpdateWindow, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HFONT, RDW_ALLCHILDREN, RDW_ERASE,
    RDW_INVALIDATE, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::{
    ImageList_AddMasked, ImageList_Create, ImageList_Destroy, BST_CHECKED, CDDS_ITEMPREPAINT,
    CDDS_POSTPAINT, CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED,
    CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, CDRF_SKIPDEFAULT, DRAWITEMSTRUCT,
    EM_GETRECT, HDF_RIGHT, HDF_SORTDOWN, HDF_SORTUP, HDITEMW, HDI_FORMAT, HDI_TEXT,
    HDM_GETITEMRECT, HDM_GETITEMW, ILC_COLOR24, ILC_MASK, LVIS_FOCUSED, LVIS_SELECTED,
    LVM_GETCOLUMNWIDTH, LVM_GETHEADER, LVM_GETITEMCOUNT, LVM_GETITEMRECT, LVM_GETITEMSTATE,
    LVM_SETIMAGELIST, LVSIL_SMALL, LVSIL_STATE, NMCUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW, NM_CUSTOMDRAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, GetWindowTextLengthW, SendMessageW, BM_GETCHECK, HTCLIENT,
    UISF_HIDEFOCUS, WM_ENABLE, WM_GETFONT, WM_KILLFOCUS, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCPAINT, WM_NOTIFY, WM_PAINT, WM_QUERYUISTATE, WM_SETFOCUS,
};

use super::gfx::{faded, mix, Align, Font, Graphics, Painter, Rect, Scale};
use super::groups::{Check, GroupLine};
use super::theme::{Palette, Theme};
use super::win::{scale, window_dpi, window_text};
use super::{UiRow, COLUMNS, COL_NAME, COL_NOTE, COL_SAFETY, COL_SIZE};
use crate::core::engine::format_bytes;

pub const ROW_HEIGHT: i32 = 32;
const CHECK_CELL_WIDTH: i32 = 30;
const CHECK_SIZE: f32 = 16.0;
const RADIUS: f32 = 4.0;

/// Code points of Segoe Fluent Icons and Segoe MDL2 Assets.
pub mod icon {
    pub const SEARCH: char = '\u{E721}';
    pub const DELETE: char = '\u{E74D}';
    pub const PREVIEW: char = '\u{E890}';
    pub const STOP: char = '\u{E71A}';
    pub const SHIELD: char = '\u{EA18}';
    pub const LOCK: char = '\u{E72E}';
    pub const CHECK: char = '\u{E73E}';
    pub const UP: char = '\u{E74A}';
    pub const REFRESH: char = '\u{E72C}';
    pub const CHEVRON_DOWN: char = '\u{E70D}';
    pub const CHEVRON_UP: char = '\u{E70E}';
    pub const CHEVRON_RIGHT: char = '\u{E76C}';
    pub const DOWNLOAD: char = '\u{E896}';
    pub const HELP: char = '\u{E897}';
    pub const INFO: char = '\u{E946}';
    pub const WARNING: char = '\u{E7BA}';
}

pub unsafe fn redraw(hwnd: HWND) {
    InvalidateRect(hwnd, null(), 0);
}

/// Does not wait until the message queue is empty. For frames of a motion.
pub unsafe fn redraw_now(hwnd: HWND) {
    redraw(hwnd);
    UpdateWindow(hwnd);
}

/// Draws `hwnd` and its controls again, with the background.
pub unsafe fn redraw_all(hwnd: HWND) {
    const FLAGS: u32 = RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN;
    RedrawWindow(hwnd, null(), null_mut(), FLAGS);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ButtonKind {
    /// The next step. Only one button on the screen has this look.
    Primary,
    /// The next step deletes files or stops something.
    Caution,
    Normal,
    /// No frame until the pointer is on it.
    Quiet,
    /// Radio button that switches the view.
    Tab,
    /// Check box with the look of an on/off switch.
    Switch,
    CheckBox,
}

#[derive(Debug, Clone, Copy)]
pub struct ButtonLook {
    pub kind: ButtonKind,
    pub icon: Option<char>,
    /// The button opens a menu.
    pub menu: bool,
}

pub const fn look(kind: ButtonKind, icon: Option<char>) -> ButtonLook {
    ButtonLook {
        kind,
        icon,
        menu: false,
    }
}

/// `true` if the focus frame must be visible. Windows hides it while the user works with a mouse.
pub unsafe fn shows_focus(hwnd: HWND) -> bool {
    GetFocus() == hwnd
        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as usize & UISF_HIDEFOCUS as usize == 0
}

/// Handles `NM_CUSTOMDRAW` of a button. `background` is `None` on Mica.
pub unsafe fn draw_button(
    cd: &NMCUSTOMDRAW,
    gfx: &Graphics,
    theme: &Theme,
    look: ButtonLook,
    background: Option<u32>,
) -> LRESULT {
    if cd.dwDrawStage & CDDS_PREPAINT == 0 {
        return CDRF_DODEFAULT as LRESULT;
    }
    let hwnd = cd.hdr.hwndFrom;
    let state = ButtonState {
        label: window_text(hwnd).replace('&', ""),
        checked: SendMessageW(hwnd, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT,
        disabled: cd.uItemState & CDIS_DISABLED != 0,
        hot: cd.uItemState & CDIS_HOT != 0,
        pressed: cd.uItemState & CDIS_SELECTED != 0,
        focused: cd.uItemState & CDIS_FOCUS != 0 && shows_focus(hwnd),
    };
    let scale = Scale::of(window_dpi(hwnd));
    let palette = theme.palette();
    let size = Rect::of(&cd.rc);
    let bounds = Rect::new(0.0, 0.0, size.w, size.h);
    gfx.paint(cd.hdc, &cd.rc, background, palette.window, &|p| {
        paint_button(p, bounds, &state, look, &palette, scale)
    });
    CDRF_SKIPDEFAULT as LRESULT
}

struct ButtonState {
    label: String,
    checked: bool,
    disabled: bool,
    hot: bool,
    pressed: bool,
    focused: bool,
}

fn paint_button(
    p: &Painter,
    bounds: Rect,
    state: &ButtonState,
    look: ButtonLook,
    palette: &Palette,
    scale: Scale,
) {
    let radius = scale.px(RADIUS);
    let enabled = !state.disabled;
    let body = bounds.inset(scale.px(1.0), scale.px(1.0));
    let mut text_color = if enabled {
        faded(palette.text, 1.0)
    } else {
        faded(palette.muted, 0.6)
    };
    // Translucent steel looks right on Mica and on solid backgrounds.
    let layer = |alpha: f32| faded(palette.steel, alpha);
    match look.kind {
        ButtonKind::Switch | ButtonKind::CheckBox => {
            return paint_toggle(p, bounds, state, look.kind, palette, scale);
        }
        ButtonKind::Tab => {
            if state.hot || state.pressed {
                p.fill_round(body, radius, layer(0.18));
            }
            if state.checked {
                let width = scale.px(20.0);
                let mark = Rect::new(
                    (bounds.w - width) / 2.0,
                    bounds.h - scale.px(4.0),
                    width,
                    scale.px(3.0),
                );
                p.fill_round(mark, scale.px(1.5), palette.safe);
            } else {
                text_color = faded(palette.muted, 1.0);
            }
        }
        ButtonKind::Primary | ButtonKind::Caution if enabled => {
            let (fill, on_fill) = if look.kind == ButtonKind::Primary {
                (palette.safe, palette.on_safe)
            } else {
                (palette.review, palette.on_review)
            };
            let shade = match (state.pressed, state.hot) {
                (true, _) => mix(fill, palette.text, 0.18),
                (_, true) => mix(fill, palette.text, 0.09),
                _ => fill,
            };
            p.fill_round(body, radius, shade);
            text_color = faded(on_fill, 1.0);
        }
        ButtonKind::Primary | ButtonKind::Caution | ButtonKind::Normal => {
            let alpha = match (enabled, state.pressed, state.hot) {
                (false, ..) => 0.08,
                (_, true, _) => 0.36,
                (_, _, true) => 0.28,
                _ => 0.16,
            };
            p.fill_round(body, radius, layer(alpha));
            p.stroke_round(body, radius, 1.0, layer(if enabled { 0.45 } else { 0.2 }));
        }
        ButtonKind::Quiet => {
            if enabled && (state.hot || state.pressed) {
                p.fill_round(body, radius, layer(if state.pressed { 0.3 } else { 0.18 }));
            }
        }
    }

    let font = if state.checked || matches!(look.kind, ButtonKind::Primary | ButtonKind::Caution) {
        scale.strong()
    } else {
        scale.body()
    };
    let icon_font = scale.icon(14.0);
    let gap = scale.px(8.0);
    let icon_w = if look.icon.is_some() {
        scale.px(16.0)
    } else {
        0.0
    };
    let arrow_w = if look.menu { scale.px(12.0) } else { 0.0 };
    let text_w = p.text_width(&state.label, font);
    let gaps = [icon_w > 0.0 && text_w > 0.0, arrow_w > 0.0];
    let gaps = gaps.iter().filter(|g| **g).count() as f32 * gap;
    let content = (icon_w + arrow_w + text_w + gaps).min(bounds.w - scale.px(8.0));
    let mut x = ((bounds.w - content) / 2.0).round();
    let end = x + content;
    if let Some(icon) = look.icon {
        let cell = Rect::new(x, 0.0, icon_w, bounds.h);
        p.text(
            &icon.to_string(),
            cell,
            icon_font,
            Align::Center,
            text_color,
        );
        x += icon_w + gap;
    }
    let text_end = end - if look.menu { arrow_w + gap } else { 0.0 };
    let label = Rect::new(x, 0.0, text_end - x, bounds.h);
    p.text(&state.label, label, font, Align::Left, text_color);
    if look.menu {
        let cell = Rect::new(end - arrow_w, 0.0, arrow_w, bounds.h);
        let arrow = icon::CHEVRON_DOWN.to_string();
        p.text(&arrow, cell, scale.icon(9.0), Align::Center, text_color);
    }
    if state.focused {
        focus_frame(p, bounds, radius, palette, scale);
    }
}

pub fn focus_frame(p: &Painter, bounds: Rect, radius: f32, palette: &Palette, scale: Scale) {
    p.stroke_round(bounds, radius, scale.px(2.0), palette.text);
}

fn paint_toggle(
    p: &Painter,
    bounds: Rect,
    state: &ButtonState,
    kind: ButtonKind,
    palette: &Palette,
    scale: Scale,
) {
    let strength = if state.disabled { 0.5 } else { 1.0 };
    let left = scale.px(4.0);
    let text_x = if kind == ButtonKind::Switch {
        let (w, h) = (scale.px(36.0), scale.px(18.0));
        let track = Rect::new(left, ((bounds.h - h) / 2.0).round(), w, h);
        let knob = scale.px(if state.hot { 13.0 } else { 12.0 });
        let margin = (h - knob) / 2.0;
        let (knob_x, knob_ink) = if state.checked {
            p.fill_round(track, h / 2.0, faded(palette.safe, strength));
            (track.right() - margin - knob, palette.on_safe)
        } else {
            p.stroke_round(track, h / 2.0, 1.0, faded(palette.muted, strength));
            (track.x + margin, palette.muted)
        };
        let knob = Rect::new(knob_x, track.y + margin, knob, knob);
        p.fill_round(knob, knob.w / 2.0, faded(knob_ink, strength));
        track.right() + scale.px(8.0)
    } else {
        let size = scale.px(CHECK_SIZE);
        let outer = Rect::new(left, ((bounds.h - size) / 2.0).round(), size, size);
        check_box(p, outer, single_check(state.checked), palette, scale);
        outer.right() + scale.px(8.0)
    };
    let label = Rect::new(text_x, 0.0, bounds.w - text_x, bounds.h);
    let ink = faded(palette.text, strength);
    p.text(&state.label, label, scale.body(), Align::Left, ink);
    if state.focused {
        focus_frame(p, bounds, scale.px(RADIUS), palette, scale);
    }
}

fn check_box(p: &Painter, outer: Rect, check: Check, palette: &Palette, scale: Scale) {
    let radius = scale.px(3.0);
    match check {
        Check::None => {}
        Check::Empty => p.stroke_round(outer, radius, 1.0, palette.muted),
        Check::Partly => {
            p.fill_round(outer, radius, palette.safe);
            let mark = outer.inset(scale.px(4.0), scale.px(7.0));
            p.fill_rect(mark, palette.on_safe);
        }
        Check::Full => {
            p.fill_round(outer, radius, palette.safe);
            let mark = icon::CHECK.to_string();
            p.text(
                &mark,
                outer,
                scale.icon(11.0),
                Align::Center,
                palette.on_safe,
            );
        }
    }
}

fn single_check(checked: bool) -> Check {
    if checked {
        Check::Full
    } else {
        Check::Empty
    }
}

/// Largest visible row of each kind. Read-only rows (for example a 100 GB `.vhdx`) have their own
/// scale, because they would shrink every cleanable bar to nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BarScale {
    pub cleanable: u64,
    pub read_only: u64,
}

impl BarScale {
    pub fn of<'a>(rows: impl Iterator<Item = &'a UiRow>) -> Self {
        let mut result = Self::default();
        for row in rows {
            let slot = if row.read_only {
                &mut result.read_only
            } else {
                &mut result.cleanable
            };
            *slot = (*slot).max(row.bytes);
        }
        result
    }

    /// A row has the same scale as its group, so its bar is a part of the bar of the group.
    pub fn include(&mut self, line: &GroupLine) {
        let slot = if line.is_read_only() {
            &mut self.read_only
        } else {
            &mut self.cleanable
        };
        *slot = (*slot).max(line.bytes());
    }

    pub fn bar_width(&self, bytes: u64, read_only: bool, full_width: f32) -> f32 {
        let max = if read_only {
            self.read_only
        } else {
            self.cleanable
        };
        proportional_width(bytes, max, full_width)
    }
}

/// Values above zero always get at least 2 px, so they stay visible.
pub fn proportional_width(value: u64, max: u64, full_width: f32) -> f32 {
    if value == 0 || max == 0 || full_width <= 0.0 {
        return 0.0;
    }
    let width = (value as f64 / max as f64 * f64::from(full_width)) as f32;
    width.round().clamp(2f32.min(full_width), full_width)
}

pub fn tier_color(row: &UiRow, palette: &Palette) -> u32 {
    if row.read_only {
        palette.steel
    } else if row.tier == 1 {
        palette.safe
    } else {
        palette.review
    }
}

/// The visual style of the list draws column lines below and beside the rows.
unsafe fn clear_empty_area(cd: &NMLVCUSTOMDRAW, color: u32) {
    let list = cd.nmcd.hdr.hwndFrom;
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(list, &mut client);
    let mut header: RECT = std::mem::zeroed();
    GetClientRect(SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND, &mut header);
    // `left` selects the bounds of the full row.
    let mut row: RECT = std::mem::zeroed();
    let last = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) - 1;
    let found = last >= 0
        && SendMessageW(
            list,
            LVM_GETITEMRECT,
            last as WPARAM,
            &mut row as *mut _ as LPARAM,
        ) != 0;
    let (right, bottom) = if found {
        (row.right, row.bottom.max(header.bottom))
    } else {
        (client.right, header.bottom)
    };
    let brush = CreateSolidBrush(color);
    for area in [
        RECT {
            top: bottom,
            ..client
        },
        RECT {
            left: right,
            top: header.bottom,
            ..client
        },
    ] {
        if area.left < area.right && area.top < area.bottom {
            FillRect(cd.nmcd.hdc, &area, brush);
        }
    }
    DeleteObject(brush);
}

#[derive(Clone, Copy)]
pub enum Content<'a> {
    Group(&'a GroupLine),
    Row(&'a UiRow),
}

/// Handles `NM_CUSTOMDRAW` of the results list. Draws each line completely, with its check box.
pub unsafe fn draw_list_row(
    cd: &NMLVCUSTOMDRAW,
    content: Option<Content>,
    bars: BarScale,
    elevated: bool,
    gfx: &Graphics,
    theme: &Theme,
) -> LRESULT {
    match (cd.nmcd.dwDrawStage, content) {
        (CDDS_PREPAINT, _) => return (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
        (CDDS_POSTPAINT, _) => {
            clear_empty_area(cd, theme.palette().surface);
            return CDRF_DODEFAULT as LRESULT;
        }
        (CDDS_ITEMPREPAINT, Some(_)) => {}
        _ => return CDRF_DODEFAULT as LRESULT,
    }
    let Some(content) = content else {
        return CDRF_DODEFAULT as LRESULT;
    };
    let list = cd.nmcd.hdr.hwndFrom;
    let state = SendMessageW(
        list,
        LVM_GETITEMSTATE,
        cd.nmcd.dwItemSpec,
        (LVIS_SELECTED | LVIS_FOCUSED) as LPARAM,
    ) as u32;
    let list_focused = GetFocus() == list;
    let selected = state & LVIS_SELECTED != 0;
    let focus_ring = state & LVIS_FOCUSED != 0 && shows_focus(list);
    let hot = cd.nmcd.uItemState & CDIS_HOT != 0;

    let mut x = 0.0;
    let columns: [Rect; COLUMNS.len()] = std::array::from_fn(|index| {
        let width = SendMessageW(list, LVM_GETCOLUMNWIDTH, index, 0) as f32;
        let cell = Rect::new(x, 0.0, width, (cd.nmcd.rc.bottom - cd.nmcd.rc.top) as f32);
        x += width;
        cell
    });
    let scale = Scale::of(window_dpi(list));
    let palette = theme.palette();
    let (background, text) = match (selected, list_focused) {
        (true, true) => (palette.selection.0, palette.selection_text),
        (true, false) => (palette.selection.1, palette.selection_text),
        _ if hot => (palette.hover, palette.text),
        _ => (palette.surface, palette.text),
    };
    gfx.paint(
        cd.nmcd.hdc,
        &cd.nmcd.rc,
        Some(background),
        background,
        &|p| {
            let ink = RowInk {
                text,
                muted: if selected && theme.is_high_contrast() {
                    text
                } else {
                    palette.muted
                },
            };
            let line = LinePainter {
                p,
                columns: &columns,
                bars,
                ink,
                palette: &palette,
                scale,
            };
            match content {
                Content::Group(group) => line.paint_group(group),
                Content::Row(row) => line.paint_row(row, elevated),
            }
            if focus_ring {
                let width = (cd.nmcd.rc.right - cd.nmcd.rc.left) as f32;
                let bounds = Rect::new(0.0, 0.0, width, columns[0].h);
                focus_frame(p, bounds, scale.px(RADIUS), &palette, scale);
            }
        },
    );
    CDRF_SKIPDEFAULT as LRESULT
}

struct RowInk {
    text: u32,
    muted: u32,
}

struct LinePainter<'a> {
    p: &'a Painter<'a>,
    columns: &'a [Rect],
    bars: BarScale,
    ink: RowInk,
    palette: &'a Palette,
    scale: Scale,
}

impl LinePainter<'_> {
    fn px(&self, value: f32) -> f32 {
        self.scale.px(value)
    }

    fn cell(&self, index: usize) -> Rect {
        self.columns[index].inset(self.px(6.0), 0.0)
    }

    fn middle(&self, x: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, ((self.columns[COL_NAME].h - h) / 2.0).round(), w, h)
    }

    /// Space for a name that starts `indent` after the check box.
    fn name_cell(&self, indent: f32) -> Rect {
        let name = self.columns[COL_NAME];
        let x = self.px(CHECK_CELL_WIDTH as f32 + indent);
        Rect::new(x, 0.0, name.right() - x - self.px(6.0), name.h)
    }

    fn check(&self, check: Check) {
        let size = self.px(CHECK_SIZE);
        let outer = self.middle(self.px(8.0), size, size);
        check_box(self.p, outer, check, self.palette, self.scale);
    }

    fn icon(&self, icon: char, cell: Rect, size: f32) {
        let font = self.scale.icon(size);
        let text = icon.to_string();
        self.p
            .text(&text, cell, font, Align::Center, self.ink.muted);
    }

    /// One square for each color, and the word.
    fn safety(&self, colors: &[u32], word: &str) {
        let cell = self.cell(COL_SAFETY);
        if cell.w <= 0.0 {
            return;
        }
        let key = self.px(8.0);
        let square = self.middle(cell.x, key, key);
        self.p.fill_round(square, self.px(2.0), colors[0]);
        if let Some(color) = colors.get(1) {
            let half = Rect {
                x: square.x + square.w / 2.0,
                w: square.w / 2.0,
                ..square
            };
            self.p.fill_rect(half, *color);
        }
        let x = square.right() + self.px(6.0);
        let label = Rect::new(x, 0.0, cell.right() - x, cell.h);
        let body = self.scale.body();
        self.p.text(word, label, body, Align::Left, self.ink.text);
    }

    /// `parts` are drawn one after the other in one bar.
    fn size(&self, parts: &[(u64, u32)], read_only: bool, font: Font) {
        let cell = self.cell(COL_SIZE);
        let total = parts.iter().map(|part| part.0).sum();
        let text = format_bytes(total);
        self.p.text(&text, cell, font, Align::Right, self.ink.text);
        let track = cell.w - self.px(72.0);
        let bar = self.middle(
            cell.x,
            self.bars.bar_width(total, read_only, track),
            self.px(6.0),
        );
        let mut x = bar.x;
        for &(bytes, color) in parts.iter().filter(|part| part.0 > 0) {
            let w = (bytes as f64 / total as f64) as f32 * bar.w;
            self.p.fill_rect(Rect { x, w, ..bar }, color);
            x += w;
        }
    }

    fn paint_group(&self, group: &GroupLine) {
        let palette = self.palette;
        let line = Rect::new(0.0, 0.0, self.columns[COL_NOTE].right(), 1.0);
        self.p.fill_rect(line, palette.line);
        self.check(group.check);
        let arrow = if group.open {
            icon::CHEVRON_DOWN
        } else {
            icon::CHEVRON_RIGHT
        };
        let arrow_x = self.px(CHECK_CELL_WIDTH as f32 + 2.0);
        let arrow_cell = Rect::new(arrow_x, 0.0, self.px(16.0), self.columns[COL_NAME].h);
        self.icon(arrow, arrow_cell, 10.0);

        let name = self.name_cell(22.0);
        let end = self
            .p
            .run(group.group.name(), name, self.scale.strong(), self.ink.text);
        let mut count = group.count();
        if group.checked > 0 {
            count.push_str(&format!(", {} selected", group.checked));
        }
        let x = end + self.px(8.0);
        let rest = Rect::new(x, 0.0, (name.right() - x).max(0.0), name.h);
        let body = self.scale.body();
        // A cut number, for example 1 instead of 16, would be wrong.
        if self.p.text_width(&count, body) > rest.w {
            count = group.count();
        }
        if self.p.text_width(&count, body) <= rest.w {
            self.p.text(&count, rest, body, Align::Left, self.ink.muted);
        }

        let figures = self.scale.figures(14.0, 600);
        if group.is_read_only() {
            self.safety(&[palette.steel], group.safety());
            self.size(&[(group.read_only, palette.steel)], true, figures);
        } else {
            let mut colors = Vec::new();
            if group.safe > 0 || group.review == 0 {
                colors.push(palette.safe);
            }
            if group.review > 0 {
                colors.push(palette.review);
            }
            self.safety(&colors, group.safety());
            let parts = [(group.safe, palette.safe), (group.review, palette.review)];
            self.size(&parts, false, figures);
        }
        let note = self.cell(COL_NOTE);
        let text = group.group.summary();
        self.p.text(text, note, body, Align::Left, self.ink.muted);
    }

    fn paint_row(&self, row: &UiRow, elevated: bool) {
        let body = self.scale.body();
        if row.read_only {
            let size = self.px(CHECK_SIZE);
            self.icon(icon::LOCK, self.middle(self.px(8.0), size, size), 12.0);
        } else {
            self.check(single_check(row.checked));
        }

        let mut name = self.name_cell(34.0);
        let shield = self.px(18.0);
        let needs_admin = row.requires_admin && !elevated;
        if needs_admin {
            name.w -= shield;
        }
        let end = self.p.run(&row.name, name, body, self.ink.text);
        if needs_admin {
            let cell = Rect::new(end + self.px(4.0), 0.0, shield, name.h);
            self.icon(icon::SHIELD, cell, 12.0);
        }

        let color = tier_color(row, self.palette);
        self.safety(&[color], row.safety());
        let figures = self.scale.figures(14.0, 400);
        self.size(&[(row.bytes, color)], row.read_only, figures);

        let mut note = self.cell(COL_NOTE);
        if note.w <= 0.0 {
            return;
        }
        if !row.status.is_empty() {
            let end = self.p.run(&row.status, note, body, self.ink.text) + self.px(5.0);
            note = Rect::new(end, 0.0, (note.right() - end).max(0.0), note.h);
        }
        self.p
            .text(&row.summary, note, body, Align::Left, self.ink.muted);
    }
}

/// Empty images: the small image sets the row height, and the state image reserves the space where
/// a click changes the check. `draw_list_row` draws the visible box.
pub unsafe fn install_row_images(listview: HWND, dpi: u32) {
    let height = scale(ROW_HEIGHT, dpi);
    for (kind, width, count) in [
        (LVSIL_SMALL, 1, 1),
        (LVSIL_STATE, scale(CHECK_CELL_WIDTH, dpi), 2),
    ] {
        const KEY: u32 = 0x00FF_00FF;
        let images = ImageList_Create(width, height, ILC_COLOR24 | ILC_MASK, count, 0);
        if images == 0 {
            return;
        }
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width * count, height);
        let old = SelectObject(dc, bitmap);
        let brush = CreateSolidBrush(KEY);
        let all = RECT {
            left: 0,
            top: 0,
            right: width * count,
            bottom: height,
        };
        FillRect(dc, &all, brush);
        DeleteObject(brush);
        SelectObject(dc, old);
        ImageList_AddMasked(images, bitmap, KEY);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(null_mut(), screen);
        let previous = SendMessageW(listview, LVM_SETIMAGELIST, kind as WPARAM, images as LPARAM);
        if previous != 0 {
            ImageList_Destroy(previous);
        }
    }
}

struct FilterStyle {
    style: HeaderStyle,
    hint: &'static str,
}

/// Gives the filter box a frame, an icon, and a hint. The standard cue banner is almost unreadable
/// in dark mode, and an EDIT control always writes at the top of its client area.
pub unsafe fn install_filter_style(edit: HWND, style: HeaderStyle, hint: &'static str) {
    let data = Box::into_raw(Box::new(FilterStyle { style, hint })) as usize;
    SetWindowSubclass(edit, Some(filter_subclass), 1, data);
}

/// Space around the text line of the filter box.
unsafe fn filter_text_rect(edit: HWND, rc: &mut RECT) {
    let scale = Scale::of(window_dpi(edit));
    let line = scale.px(19.0) as i32;
    rc.top += ((rc.bottom - rc.top - line) / 2).max(1);
    rc.bottom = (rc.top + line).min(rc.bottom);
    rc.left += scale.px(32.0) as i32;
    rc.right -= scale.px(6.0) as i32;
}

unsafe fn draw_filter_frame(edit: HWND, gfx: &Graphics, theme: &Theme) {
    let mut window: RECT = std::mem::zeroed();
    GetWindowRect(edit, &mut window);
    let mut text = window;
    filter_text_rect(edit, &mut text);
    let (dx, dy) = (-window.left, -window.top);
    OffsetRect(&mut window, dx, dy);
    OffsetRect(&mut text, dx, dy);
    let hdc = GetWindowDC(edit);
    ExcludeClipRect(hdc, text.left, text.top, text.right, text.bottom);
    let palette = theme.palette();
    let scale = Scale::of(window_dpi(edit));
    let focused = GetFocus() == edit;
    let surface = palette.surface;
    gfx.paint(hdc, &window, Some(surface), surface, &|p| {
        let half = scale.px(0.5);
        let frame = Rect::of(&window).inset(half, half);
        let (width, color) = if focused {
            (scale.px(2.0), palette.safe)
        } else {
            (scale.px(1.0), mix(palette.line, palette.muted, 0.5))
        };
        p.stroke_round(frame.inset(half, half), scale.px(4.0), width, color);
        let cell = Rect::new(scale.px(4.0), 0.0, scale.px(26.0), frame.bottom());
        let search = icon::SEARCH.to_string();
        p.text(
            &search,
            cell,
            scale.icon(13.0),
            Align::Center,
            palette.muted,
        );
    });
    ReleaseDC(edit, hdc);
}

unsafe extern "system" fn filter_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let data = data as *mut FilterStyle;
    let FilterStyle { style, hint } = &*data;
    let (gfx, theme) = (&*style.gfx, &*style.theme);
    match msg {
        // Both forms of `lparam` start with the window rectangle.
        WM_NCCALCSIZE => {
            filter_text_rect(hwnd, &mut *(lparam as *mut RECT));
            return 0;
        }
        WM_NCPAINT => {
            draw_filter_frame(hwnd, gfx, theme);
            return 0;
        }
        WM_NCHITTEST => return HTCLIENT as LRESULT,
        _ => {}
    }
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if matches!(msg, WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE) {
        draw_filter_frame(hwnd, gfx, theme);
    }
    if msg == WM_PAINT && GetWindowTextLengthW(hwnd) == 0 {
        let mut rc: RECT = std::mem::zeroed();
        SendMessageW(hwnd, EM_GETRECT, 0, &mut rc as *mut _ as LPARAM);
        let hdc = GetDC(hwnd);
        let old_font = SelectObject(hdc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT);
        let hint: Vec<u16> = hint.encode_utf16().collect();
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, theme.palette().muted);
        let format = DT_LEFT | DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        DrawTextW(hdc, hint.as_ptr(), hint.len() as i32, &mut rc, format);
        SelectObject(hdc, old_font);
        ReleaseDC(hwnd, hdc);
    } else if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(filter_subclass), id);
        drop(Box::from_raw(data));
    }
    result
}

/// What a control needs to draw itself. Both values must outlive the window.
#[derive(Clone, Copy)]
pub struct HeaderStyle {
    pub gfx: *const Graphics,
    pub theme: *const Theme,
}

/// The header control reports to the ListView, not to the main window. The tooltip does this too, and
/// must keep its own look.
pub unsafe fn install_header_style(listview: HWND, style: HeaderStyle) {
    let data = Box::into_raw(Box::new(style)) as usize;
    SetWindowSubclass(listview, Some(listview_subclass), 1, data);
}

unsafe extern "system" fn listview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let style = data as *mut HeaderStyle;
    let is_header_draw = msg == WM_NOTIFY && {
        let from = &*(lparam as *const NMHDR);
        from.code == NM_CUSTOMDRAW
            && from.hwndFrom == SendMessageW(hwnd, LVM_GETHEADER, 0, 0) as HWND
    };
    if is_header_draw {
        let (gfx, theme) = (&*(*style).gfx, &*(*style).theme);
        let cd = &*(lparam as *const NMCUSTOMDRAW);
        match cd.dwDrawStage {
            CDDS_PREPAINT => return (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
            CDDS_POSTPAINT => {
                draw_header_end(cd, gfx, theme);
                return CDRF_DODEFAULT as LRESULT;
            }
            CDDS_ITEMPREPAINT => {
                draw_header_item(cd, gfx, theme);
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            _ => {}
        }
    }
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(listview_subclass), id);
        drop(Box::from_raw(style));
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// The visual style has another color for the area after the last column.
unsafe fn draw_header_end(cd: &NMCUSTOMDRAW, gfx: &Graphics, theme: &Theme) {
    let header = cd.hdr.hwndFrom;
    let mut last: RECT = std::mem::zeroed();
    SendMessageW(
        header,
        HDM_GETITEMRECT,
        COLUMNS.len() - 1,
        &mut last as *mut _ as LPARAM,
    );
    let mut area: RECT = std::mem::zeroed();
    GetClientRect(header, &mut area);
    area.left = last.right;
    if area.left < area.right {
        let surface = theme.palette().surface;
        gfx.paint(cd.hdc, &area, Some(surface), surface, &|_| {});
    }
}

unsafe fn draw_header_item(cd: &NMCUSTOMDRAW, gfx: &Graphics, theme: &Theme) {
    let mut buffer = [0u16; 64];
    let mut item: HDITEMW = std::mem::zeroed();
    item.mask = HDI_TEXT | HDI_FORMAT;
    item.pszText = buffer.as_mut_ptr();
    item.cchTextMax = buffer.len() as i32;
    let header = cd.hdr.hwndFrom;
    SendMessageW(
        header,
        HDM_GETITEMW,
        cd.dwItemSpec,
        &mut item as *mut _ as LPARAM,
    );
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
    let title = String::from_utf16_lossy(&buffer[..len]);
    let arrow = if item.fmt & HDF_SORTUP != 0 {
        Some(icon::CHEVRON_UP)
    } else if item.fmt & HDF_SORTDOWN != 0 {
        Some(icon::CHEVRON_DOWN)
    } else {
        None
    };
    let hot = cd.uItemState & (CDIS_HOT | CDIS_SELECTED) != 0;
    let scale = Scale::of(window_dpi(header));
    let palette = theme.palette();
    let background = if hot { palette.hover } else { palette.surface };
    gfx.paint(cd.hdc, &cd.rc, Some(background), background, &|p| {
        let size = Rect::of(&cd.rc);
        let bounds = Rect::new(0.0, 0.0, size.w, size.h);
        let mut cell = bounds.inset(scale.px(6.0), 0.0);
        if cd.dwItemSpec == COL_NAME {
            let indent = scale.px(CHECK_CELL_WIDTH as f32 - 2.0);
            cell = Rect::new(cell.x + indent, 0.0, cell.w - indent, cell.h);
        }
        let color = if arrow.is_some() {
            palette.text
        } else {
            palette.muted
        };
        let right = item.fmt & HDF_RIGHT != 0;
        let arrow_w = if arrow.is_some() { scale.px(14.0) } else { 0.0 };
        let font = scale.small();
        let label = Rect {
            w: cell.w - arrow_w,
            ..cell
        };
        let align = if right { Align::Right } else { Align::Left };
        p.text(&title, label, font, align, color);
        if let Some(arrow) = arrow {
            let x = if right {
                label.right()
            } else {
                label.x + p.text_width(&title, font).min(label.w)
            };
            let place = Rect::new(x, 0.0, arrow_w, cell.h);
            p.text(
                &arrow.to_string(),
                place,
                scale.icon(8.0),
                Align::Right,
                color,
            );
        }
        let line = Rect::new(0.0, bounds.h - 1.0, bounds.w, 1.0);
        p.fill_rect(line, palette.line);
    });
}

/// Draws the text of an owner-drawn STATIC control in the content area.
pub unsafe fn draw_label(
    dis: &DRAWITEMSTRUCT,
    gfx: &Graphics,
    theme: &Theme,
    icon: Option<char>,
    align: Align,
) {
    let text = window_text(dis.hwndItem);
    let scale = Scale::of(window_dpi(dis.hwndItem));
    let palette = theme.palette();
    let size = Rect::of(&dis.rcItem);
    gfx.paint(
        dis.hDC,
        &dis.rcItem,
        Some(palette.surface),
        palette.surface,
        &|p| {
            let mut rect = Rect::new(0.0, 0.0, size.w, size.h);
            if let Some(icon) = icon {
                let width = p.text_width(&text, scale.small());
                let x = (size.w - width - scale.px(20.0)).max(0.0);
                let cell = Rect::new(x, 0.0, scale.px(14.0), size.h);
                let font = scale.icon(12.0);
                p.text(&icon.to_string(), cell, font, Align::Center, palette.muted);
                rect = Rect::new(x + scale.px(20.0), 0.0, width, size.h);
            }
            p.text(&text, rect, scale.small(), align, palette.muted);
        },
    );
}
