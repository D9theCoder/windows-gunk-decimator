//! Tools > My Rules: all rules with an on/off switch, and the actions for them.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW, ODS_SELECTED,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, VK_SPACE};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetDlgItem, GetWindowLongPtrW, SendMessageW, SetWindowLongPtrW,
    CREATESTRUCTW, DM_GETDEFID, EN_CHANGE, GWLP_USERDATA, IDCANCEL, LBN_DBLCLK, LBN_KILLFOCUS,
    LBN_SELCHANGE, LBN_SETFOCUS, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY,
    LBS_OWNERDRAWFIXED, LBS_WANTKEYBOARDINPUT, LB_ADDSTRING, LB_GETCURSEL, LB_GETITEMRECT,
    LB_GETTOPINDEX, LB_ITEMFROMPOINT, LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMHEIGHT,
    LB_SETTOPINDEX, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DRAWITEM, WM_ERASEBKGND, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_NCDESTROY, WM_NOTIFY, WM_SETREDRAW, WM_SIZE, WM_VKEYTOITEM, WS_CHILD,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use super::custom_draw::{self, focus_frame, look, shows_focus, ButtonKind, HeaderStyle};
use super::gfx::{faded, Align, Rect, Scale};
use super::modal::{self, title_font, Answer, CardPlace, Tone, WM_CARD_PLACE};
use super::win::{create_control, measure_text, place, scale, set_text, to_wide, window_text};
use super::{create_name, dialogs, rule_editor, scroll, WindowState};
use crate::core::rule_check::plain_age;
use crate::core::rule_store::{Origin, RuleEntry, StoreError};
use crate::core::rules::{rule_pack_toml, Rule};

const CLASS: &str = "WgdRulesClass";
const IDR_SEARCH: usize = 3101;
const IDR_LIST: usize = 3102;
const IDR_NEW: usize = 3103;
const IDR_IMPORT: usize = 3104;
const IDR_EXPORT: usize = 3105;
const IDR_EDIT: usize = 3106;
const IDR_DUPLICATE: usize = 3107;
const IDR_DELETE: usize = 3108;
const IDR_RESET: usize = 3109;
const IDR_HELP: usize = 3110;
const IDR_CLOSE: usize = IDCANCEL as usize;
/// Enter in a control that is not a button.
const IDR_OK: usize = 1;

const ROW_HEIGHT: i32 = 50;
/// Width of the part of a row that turns the rule on or off.
const SWITCH_WIDTH: i32 = 62;
const HELP: &str = "A rule tells wgd which files it can clean. Turn off a rule to leave its files alone. A change here deletes nothing.";

#[derive(Debug, Clone, PartialEq)]
enum Line {
    Heading(&'static str),
    /// Position in `entries`.
    Rule(usize),
    /// Text for an empty section.
    Empty(&'static str),
}

struct RulesWindow<'a> {
    state: &'a WindowState,
    hwnd: Cell<HWND>,
    entries: RefCell<Vec<RuleEntry>>,
    lines: RefCell<Vec<Line>>,
    /// Why the rules cannot be shown.
    problem: RefCell<Option<String>>,
    frame: Cell<RECT>,
}

pub unsafe fn show(state: &WindowState) {
    modal::register_class(CLASS, window_proc);
    let window = RulesWindow {
        state,
        hwnd: Cell::new(null_mut()),
        entries: RefCell::default(),
        lines: RefCell::default(),
        problem: RefCell::default(),
        frame: Cell::default(),
    };
    let data = (&raw const window).cast::<c_void>();
    state.run_card(CLASS, "My Rules", HELP, data, &window.hwnd, IDR_LIST as i32);
}

/// Own rules first. `search` finds names, sentences, and folders.
fn lines_of(entries: &[RuleEntry], search: &str) -> Vec<Line> {
    let search = search.trim().to_lowercase();
    let fits = |rule: &Rule| {
        let mut texts = [&rule.name, &rule.summary, &rule.category, &rule.id]
            .into_iter()
            .chain(&rule.targets);
        search.is_empty() || texts.any(|t| t.to_lowercase().contains(&search))
    };
    let mut lines = Vec::new();
    for (own, heading, empty) in [
        (
            true,
            "Your rules",
            "You have no rules yet. Click New Rule to clean a folder of your own.",
        ),
        (false, "Built-in rules", ""),
    ] {
        let mut found: Vec<usize> = (0..entries.len())
            .filter(|&i| entries[i].is_own() == own && fits(&entries[i].rule))
            .collect();
        found.sort_by_key(|&i| entries[i].rule.name.to_lowercase());
        let none = found.is_empty();
        if none && !search.is_empty() {
            continue;
        }
        lines.push(Line::Heading(heading));
        if none {
            lines.push(Line::Empty(empty));
        }
        lines.extend(found.into_iter().map(Line::Rule));
    }
    if lines.is_empty() {
        lines.push(Line::Empty("No rule fits your search."));
    }
    lines
}

fn detail(entry: &RuleEntry) -> String {
    let rule = &entry.rule;
    let mut text = rule.plain_summary();
    if text.is_empty() {
        text = match rule.targets.as_slice() {
            [one] => one.clone(),
            many => format!("{} folders.", many.len()),
        };
    }
    if rule.min_age_hours > 0 {
        let age = plain_age(rule.min_age_hours);
        text = format!("{text} Files newer than {age} stay.");
    }
    text
}

fn tag(entry: &RuleEntry) -> &'static str {
    match &entry.origin {
        Origin::Own {
            replaces_built_in: true,
        } => "Replaces a built-in rule",
        _ if entry.is_changed() => "Changed",
        _ => "",
    }
}

/// For screen readers. The painted row shows the same.
fn spoken(entry: &RuleEntry) -> String {
    let on = if entry.rule.enabled { "on" } else { "off" };
    let tag = match tag(entry) {
        "" => String::new(),
        tag => format!(", {tag}"),
    };
    format!("{}, {on}{tag}. {}", entry.rule.name, detail(entry))
}

/// The file name of an exported pack.
fn export_name(rules: &[Rule]) -> String {
    match rules {
        [one] => format!("{}.toml", one.id.replace(['\\', '/', ':'], "-")),
        _ => "my-wgd-rules.toml".to_string(),
    }
}

impl RulesWindow<'_> {
    unsafe fn item(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd.get(), id as i32)
    }

    fn px(&self, value: i32) -> i32 {
        scale(value, self.state.dpi.get())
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
        create_control("STATIC", HELP, base, hwnd, IDR_HELP, font);
        create_name(hwnd, "Search the rules");
        let search = create_control("EDIT", "", stop | 0x80, hwnd, IDR_SEARCH, font);
        custom_draw::install_filter_style(search, style, "Search the rules");
        let button = |id: usize, label: &str| {
            create_control("BUTTON", label, stop, hwnd, id, font);
        };
        button(IDR_NEW, "&New Rule...");
        button(IDR_IMPORT, "&Import...");
        button(IDR_EXPORT, "E&xport...");
        create_name(hwnd, "Rules. Press Space to turn a rule on or off.");
        let list_style = LBS_NOTIFY
            | LBS_OWNERDRAWFIXED
            | LBS_HASSTRINGS
            | LBS_NOINTEGRALHEIGHT
            | LBS_WANTKEYBOARDINPUT;
        let list_style = stop | WS_VSCROLL | list_style as u32;
        let list = create_control("LISTBOX", "", list_style, hwnd, IDR_LIST, font);
        scroll::install(list, style, |palette| palette.surface);
        let data = self as *const Self as usize;
        SetWindowSubclass(list, Some(list_subclass), 7, data);
        button(IDR_EDIT, "&Edit...");
        button(IDR_DUPLICATE, "D&uplicate");
        button(IDR_DELETE, "&Delete...");
        button(IDR_RESET, "&Reset");
        button(IDR_CLOSE, "Close");
    }

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let px = |v: i32| self.px(v);
        let (margin, gap) = (px(18), px(8));
        let inner = rc.right - 2 * margin;
        let mut y = margin + px(34);
        let help_h = measure_text(self.state.font.get(), HELP, inner).1;
        place(self.item(IDR_HELP), margin, y, inner, help_h);
        y += help_h + px(12);

        let button_h = px(32);
        let mut right = rc.right - margin;
        for (id, width) in [(IDR_EXPORT, 86), (IDR_IMPORT, 86), (IDR_NEW, 104)] {
            right -= px(width);
            place(self.item(id), right, y, px(width), button_h);
            right -= gap;
        }
        let search_w = (right - margin).max(px(60));
        place(self.item(IDR_SEARCH), margin, y + px(1), search_w, px(30));
        y += button_h + px(10);

        let button_y = rc.bottom - margin - button_h;
        let frame = RECT {
            left: margin,
            top: y,
            right: margin + inner,
            bottom: (button_y - px(14)).max(y + px(40)),
        };
        self.frame.set(frame);
        let list = self.item(IDR_LIST);
        SendMessageW(list, LB_SETITEMHEIGHT, 0, px(ROW_HEIGHT) as LPARAM);
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        place(
            list,
            margin + px(1),
            y + px(6),
            w - px(3),
            (h - px(12)).max(0),
        );

        let mut x = margin;
        for (id, width) in [
            (IDR_EDIT, 84),
            (IDR_DUPLICATE, 92),
            (IDR_DELETE, 84),
            (IDR_RESET, 76),
        ] {
            place(self.item(id), x, button_y, px(width), button_h);
            x += px(width) + gap;
        }
        let close_w = px(88);
        let close_x = rc.right - margin - close_w;
        place(self.item(IDR_CLOSE), close_x, button_y, close_w, button_h);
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
            let title = Rect::new(
                margin,
                margin,
                rc.right as f32 - 2.0 * margin,
                scale.px(28.0),
            );
            p.text(
                "My Rules",
                title,
                title_font(scale),
                Align::Left,
                palette.text,
            );
            let frame = Rect::of(&self.frame.get());
            p.fill_round(frame, scale.px(6.0), palette.surface);
            p.stroke_round(frame, scale.px(6.0), 1.0, palette.line);
        });
    }

    /// Reads the files again and keeps the place in the list. `select` is the `id` of a rule.
    unsafe fn reload(&self, select: Option<&str>) {
        let before = self.selected().map(|e| e.rule.id);
        match self.state.rule_store().load() {
            Ok(entries) => {
                self.entries.replace(entries);
                self.problem.replace(None);
            }
            Err(e) => {
                self.entries.replace(Vec::new());
                self.state.log(&format!("The rules cannot be loaded: {e}"));
                self.problem.replace(Some(e));
            }
        }
        self.fill(select.or(before.as_deref()));
    }

    unsafe fn fill(&self, select: Option<&str>) {
        let list = self.item(IDR_LIST);
        let top = SendMessageW(list, LB_GETTOPINDEX, 0, 0);
        let entries = self.entries.borrow();
        let lines = if self.problem.borrow().is_some() {
            vec![Line::Empty("The rules cannot be shown.")]
        } else {
            lines_of(&entries, &window_text(self.item(IDR_SEARCH)))
        };
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for line in &lines {
            let text = match line {
                Line::Heading(text) | Line::Empty(text) => text.to_string(),
                Line::Rule(index) => spoken(&entries[*index]),
            };
            SendMessageW(list, LB_ADDSTRING, 0, to_wide(&text).as_ptr() as LPARAM);
        }
        let position = |wanted: &dyn Fn(usize) -> bool| {
            let mut lines = lines.iter();
            lines.position(|l| matches!(l, Line::Rule(i) if wanted(*i)))
        };
        let selected = select
            .and_then(|id| position(&|i| entries[i].rule.id == id))
            .or_else(|| position(&|_| true));
        self.lines.replace(lines);
        drop(entries);
        SendMessageW(list, LB_SETTOPINDEX, top.max(0) as WPARAM, 0);
        if let Some(selected) = selected {
            SendMessageW(list, LB_SETCURSEL, selected, 0);
            // The heading above the first rule of a section stays visible.
            let first = SendMessageW(list, LB_GETTOPINDEX, 0, 0) as usize;
            let heading = selected.saturating_sub(1);
            let is_heading = matches!(self.lines.borrow().get(heading), Some(Line::Heading(_)));
            if top <= 0 && selected < 6 {
                SendMessageW(list, LB_SETTOPINDEX, 0, 0);
            } else if first == selected && is_heading {
                SendMessageW(list, LB_SETTOPINDEX, heading, 0);
            }
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        custom_draw::redraw(list);
        self.update_buttons();
    }

    unsafe fn selected(&self) -> Option<RuleEntry> {
        let index = SendMessageW(self.item(IDR_LIST), LB_GETCURSEL, 0, 0);
        self.entry_at(usize::try_from(index).ok()?)
    }

    fn entry_at(&self, line: usize) -> Option<RuleEntry> {
        match self.lines.borrow().get(line)? {
            Line::Rule(index) => self.entries.borrow().get(*index).cloned(),
            _ => None,
        }
    }

    unsafe fn update_buttons(&self) {
        let selected = self.selected();
        let own = selected.as_ref().is_some_and(RuleEntry::is_own);
        let has_own = self.entries.borrow().iter().any(RuleEntry::is_own);
        let works = self.problem.borrow().is_none();
        for (id, on) in [
            (IDR_NEW, works),
            (IDR_IMPORT, works),
            (IDR_EXPORT, has_own),
            (IDR_EDIT, selected.is_some()),
            (IDR_DUPLICATE, own),
            (IDR_DELETE, own),
            (
                IDR_RESET,
                selected.as_ref().is_some_and(RuleEntry::is_changed),
            ),
        ] {
            let button = self.item(id);
            // The keyboard does not work while a disabled control has the focus.
            if !on && GetFocus() == button {
                SetFocus(self.item(IDR_LIST));
            }
            EnableWindow(button, i32::from(on));
        }
    }

    unsafe fn toggle(&self, line: usize) {
        let Some(entry) = self.entry_at(line) else {
            return;
        };
        let on = !entry.rule.enabled;
        let done = self.state.rule_store().set_enabled(&entry.rule.id, on);
        self.finish(done.map_err(StoreError::Failed), Some(&entry.rule.id));
    }

    /// Shows a problem, and always shows what the files hold now.
    unsafe fn finish(&self, result: Result<(), StoreError>, select: Option<&str>) {
        self.reload(select);
        if let Err(e) = result {
            let text = format!("{e}\n\nNothing was changed.");
            self.state.log(&format!("My Rules: {e}"));
            self.state.tell("My Rules", &text, Tone::Warning);
        }
    }

    unsafe fn edit(&self) {
        let Some(entry) = self.selected() else {
            return;
        };
        let saved = rule_editor::edit(self.state, &entry);
        self.reload(saved.as_deref());
    }

    unsafe fn delete(&self) {
        let Some(entry) = self.selected().filter(RuleEntry::is_own) else {
            return;
        };
        let mut text = format!(
            "wgd forgets the rule \"{}\". The files in its folders stay as they are.",
            entry.rule.name
        );
        if let Origin::Own {
            replaces_built_in: true,
        } = entry.origin
        {
            text.push_str("\n\nThe built-in rule with the same id is used again.");
        }
        let state = self.state;
        if state.confirm("Delete this rule?", &text, Tone::Warning, "Delete rule") {
            self.finish(state.rule_store().delete_rule(&entry.rule), None);
        }
    }

    unsafe fn export(&self) {
        let own: Vec<Rule> = {
            let entries = self.entries.borrow();
            entries
                .iter()
                .filter(|e| e.is_own())
                .map(|e| e.rule.clone())
                .collect()
        };
        let mut rules = own.clone();
        if let (Some(entry), true) = (self.selected().filter(RuleEntry::is_own), own.len() > 1) {
            let text = format!(
                "You can save \"{}\" alone, or all {} of your rules in one file.",
                entry.rule.name,
                own.len()
            );
            let (one, all) = ("Only this rule", "All my rules");
            match self
                .state
                .ask("Export rules", &text, Tone::Question, one, all)
            {
                Answer::Accepted => rules = vec![entry.rule],
                Answer::Declined => {}
                Answer::Dismissed | Answer::Other => return,
            }
        }
        let result = self.export_to_file(rules);
        match result {
            Ok(None) => {}
            Ok(Some(text)) => {
                self.state.log(&text);
                self.state.tell("Rules exported", &text, Tone::Info);
            }
            Err(e) => {
                self.state.log(&e);
                self.state.tell("Export rules", &e, Tone::Warning);
            }
        }
    }

    unsafe fn export_to_file(&self, rules: Vec<Rule>) -> Result<Option<String>, String> {
        let (count, name) = (rules.len(), export_name(&rules));
        let text = rule_pack_toml(rules)?;
        let owner = self.state.hwnd.get();
        let Some(path) = dialogs::pick_new_file(owner, "Export Rules", &name)? else {
            return Ok(None);
        };
        dialogs::write_export(&path, &text, &self.state.rule_store())?;
        let noun = if count == 1 { "rule is" } else { "rules are" };
        Ok(Some(format!("{count} {noun} saved in {}.", path.display())))
    }

    unsafe fn on_command(&self, id: usize, code: u32) {
        match (id, code) {
            (IDR_SEARCH, EN_CHANGE) => {
                let before = self.selected().map(|e| e.rule.id);
                self.fill(before.as_deref());
            }
            (IDR_LIST, LBN_SELCHANGE) => self.update_buttons(),
            (IDR_LIST, LBN_DBLCLK) => self.edit(),
            (IDR_LIST, LBN_SETFOCUS | LBN_KILLFOCUS) => custom_draw::redraw(self.item(IDR_LIST)),
            (IDR_OK, 0) if GetFocus() == self.item(IDR_LIST) => self.edit(),
            (IDR_NEW, 0) => {
                let saved = rule_editor::create(self.state, None);
                if saved.is_some() {
                    // The new rule must be visible.
                    set_text(self.item(IDR_SEARCH), "");
                }
                self.reload(saved.as_deref());
            }
            (IDR_DUPLICATE, 0) => {
                if let Some(entry) = self.selected() {
                    let saved = rule_editor::create(self.state, Some(&entry.rule));
                    self.reload(saved.as_deref());
                }
            }
            (IDR_IMPORT, 0) => {
                dialogs::import_rule_pack(self.state);
                self.reload(None);
            }
            (IDR_EXPORT, 0) => self.export(),
            (IDR_EDIT, 0) => self.edit(),
            (IDR_DELETE, 0) => self.delete(),
            (IDR_RESET, 0) => {
                if let Some(entry) = self.selected() {
                    let done = self.state.rule_store().reset(&entry.rule.id);
                    self.finish(done.map_err(StoreError::Failed), Some(&entry.rule.id));
                }
            }
            (IDR_CLOSE, 0) => self.state.close_card(self.hwnd.get()),
            _ => {}
        }
    }

    unsafe fn draw_line(&self, dis: &DRAWITEMSTRUCT) {
        let palette = self.state.theme.palette();
        let lines = self.lines.borrow();
        let entries = self.entries.borrow();
        let line = lines.get(dis.itemID as usize);
        let selected = dis.itemState & ODS_SELECTED != 0;
        let focused = selected && shows_focus(dis.hwndItem);
        let scale = Scale::of(self.state.dpi.get());
        let size = Rect::of(&dis.rcItem);
        let back = palette.surface;
        let gfx = &self.state.gfx;
        gfx.paint(dis.hDC, &dis.rcItem, Some(back), back, &|p| {
            let bounds = Rect::new(0.0, 0.0, size.w, size.h);
            let body = bounds.inset(scale.px(5.0), scale.px(1.0));
            let left = scale.px(16.0);
            if selected {
                p.fill_round(body, scale.px(4.0), palette.selection.0);
            }
            match line {
                Some(Line::Heading(text)) => {
                    let label = Rect::new(left, scale.px(18.0), size.w - left, scale.px(24.0));
                    p.text(text, label, scale.strong(), Align::Left, palette.safe);
                }
                Some(Line::Empty(text)) => {
                    let label = Rect::new(left, 0.0, size.w - 2.0 * left, size.h);
                    p.text(text, label, scale.body(), Align::Left, palette.muted);
                }
                Some(Line::Rule(index)) => {
                    let entry = &entries[*index];
                    let on = entry.rule.enabled;
                    let ink = if selected {
                        palette.selection_text
                    } else {
                        palette.text
                    };
                    let muted = if selected {
                        palette.selection_text
                    } else {
                        palette.muted
                    };
                    let (w, h) = (scale.px(36.0), scale.px(18.0));
                    let y = ((size.h - h) / 2.0).round();
                    let track = Rect::new(left, y, w, h);
                    let knob = scale.px(12.0);
                    let inset = (h - knob) / 2.0;
                    let x = if on {
                        p.fill_round(track, h / 2.0, palette.safe);
                        track.right() - inset - knob
                    } else {
                        p.stroke_round(track, h / 2.0, 1.0, muted);
                        track.x + inset
                    };
                    let knob_ink = if on { palette.on_safe } else { muted };
                    p.fill_round(Rect::new(x, y + inset, knob, knob), knob / 2.0, knob_ink);

                    let x = scale.px(SWITCH_WIDTH as f32);
                    let tag = tag(entry);
                    let tag_w = p.text_width(tag, scale.small());
                    let end = size.w - scale.px(18.0);
                    let tag_place = Rect::new(end - tag_w, scale.px(6.0), tag_w, scale.px(20.0));
                    p.text(tag, tag_place, scale.small(), Align::Left, muted);
                    let faint = !on && !self.state.theme.is_high_contrast();
                    let strength = if faint { 0.65 } else { 1.0 };
                    let name_w = end - x - tag_w - scale.px(12.0);
                    let name = Rect::new(x, scale.px(5.0), name_w, scale.px(21.0));
                    p.text(
                        &entry.rule.name,
                        name,
                        scale.strong(),
                        Align::Left,
                        faded(ink, strength),
                    );
                    let more = Rect::new(x, scale.px(26.0), end - x, scale.px(18.0));
                    p.text(&detail(entry), more, scale.small(), Align::Left, muted);
                }
                None => {}
            }
            if focused {
                focus_frame(p, body, scale.px(4.0), &palette, scale);
            }
        });
    }

    unsafe fn draw_button(&self, cd: &NMCUSTOMDRAW) -> LRESULT {
        let kind = match cd.hdr.idFrom {
            IDR_NEW => ButtonKind::Primary,
            _ => ButtonKind::Normal,
        };
        let (gfx, theme) = (&self.state.gfx, &self.state.theme);
        let back = Some(theme.palette().window);
        custom_draw::draw_button(cd, gfx, theme, look(kind, None), back)
    }
}

/// The line whose switch is at this place.
unsafe fn switch_at(list: HWND, lparam: LPARAM, width: i32) -> Option<usize> {
    let at = POINT {
        x: i32::from(lparam as i16),
        y: i32::from((lparam >> 16) as i16),
    };
    let index = SendMessageW(list, LB_ITEMFROMPOINT, 0, lparam) as usize & 0xFFFF;
    let mut rc: RECT = std::mem::zeroed();
    SendMessageW(list, LB_GETITEMRECT, index, &raw mut rc as LPARAM);
    (at.x < width && at.y >= rc.top && at.y < rc.bottom).then_some(index)
}

unsafe extern "system" fn list_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let window = &*(data as *const RulesWindow);
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(list_subclass), id);
    }
    if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK {
        if let Some(line) = switch_at(hwnd, lparam, window.px(SWITCH_WIDTH - 4)) {
            SetFocus(hwnd);
            SendMessageW(hwnd, LB_SETCURSEL, line, 0);
            window.update_buttons();
            window.toggle(line);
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
        let window = &*(create.lpCreateParams as *const RulesWindow);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        window.hwnd.set(hwnd);
        window.create_controls();
        window.reload(None);
        return 0;
    }
    // `show` keeps the value alive until WM_NCDESTROY.
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RulesWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let window = &*ptr;
    match msg {
        WM_SIZE => {
            window.layout();
            0
        }
        WM_CARD_PLACE => {
            let card = &mut *(lparam as *mut CardPlace);
            card.size = (window.px(820), window.px(620));
            0
        }
        DM_GETDEFID => modal::focused_button(hwnd),
        WM_DRAWITEM => {
            window.draw_line(&*(lparam as *const DRAWITEMSTRUCT));
            1
        }
        WM_VKEYTOITEM => {
            if wparam & 0xFFFF == VK_SPACE as usize {
                window.toggle((wparam >> 16) & 0xFFFF);
                return -2;
            }
            -1
        }
        WM_COMMAND => {
            window.on_command(wparam & 0xFFFF, ((wparam >> 16) & 0xFFFF) as u32);
            0
        }
        WM_CLOSE => {
            window.state.close_card(hwnd);
            0
        }
        WM_ERASEBKGND => {
            window.paint(wparam as HDC);
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => window
            .state
            .theme
            .control_color(msg, wparam as HDC, lparam as HWND, false),
        WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
            window.draw_button(&*(lparam as *const NMCUSTOMDRAW))
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            window.hwnd.set(null_mut());
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
pub(super) mod test_ids {
    pub const SEARCH: usize = super::IDR_SEARCH;
    pub const LIST: usize = super::IDR_LIST;
    pub const NEW: usize = super::IDR_NEW;
    pub const EDIT: usize = super::IDR_EDIT;
    pub const RESET: usize = super::IDR_RESET;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::rule_store::RuleOverride;
    use crate::core::rules::{parse_rules_toml, EMBEDDED_RULES_TOML};

    fn built_in() -> Vec<RuleEntry> {
        let rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
        let entry = |rule: Rule| RuleEntry {
            origin: Origin::BuiltIn {
                base: Box::new(rule.clone()),
                change: RuleOverride::new(&rule.id),
            },
            rule,
        };
        rules.into_iter().map(entry).collect()
    }

    #[test]
    fn the_list_has_two_sections_and_a_search() {
        let mut entries = built_in();
        let lines = lines_of(&entries, "");
        assert_eq!(lines[0], Line::Heading("Your rules"));
        assert!(matches!(lines[1], Line::Empty(_)));
        assert_eq!(lines[2], Line::Heading("Built-in rules"));
        assert_eq!(lines.len(), entries.len() + 3);

        let last = entries.len() - 1;
        entries[last].origin = Origin::Own {
            replaces_built_in: true,
        };
        assert_eq!(lines_of(&entries, "")[1], Line::Rule(last));
        assert_eq!(tag(&entries[last]), "Replaces a built-in rule");

        let found = lines_of(&entries, " WINDOWS-user-temp ");
        assert_eq!(found[0], Line::Heading("Built-in rules"));
        let Line::Rule(index) = found[1] else {
            panic!("{found:?}");
        };
        assert_eq!(entries[index].rule.id, "windows-user-temp");
        assert!(spoken(&entries[index]).contains(" Files newer than 24 hours stay."));
        assert!(matches!(lines_of(&entries, "zzzz")[..], [Line::Empty(_)]));
    }

    #[test]
    fn an_exported_file_gets_a_valid_name() {
        let rule = built_in().remove(0).rule;
        assert_eq!(
            export_name(std::slice::from_ref(&rule)),
            format!("{}.toml", rule.id)
        );
        assert_eq!(export_name(&[rule.clone(), rule]), "my-wgd-rules.toml");
    }
}
