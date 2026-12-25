//! The form for one rule. It asks plain questions, and shows a problem next to its field.
//!
//! The form keeps the complete rule and changes only the fields that the user changed. So a field
//! that it does not show is never lost.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, GetObjectW, InvalidateRect, SetTextColor, HDC, HFONT,
    LOGFONTW,
};
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::{
    SetScrollInfo, BST_CHECKED, DRAWITEMSTRUCT, EM_SETLIMITTEXT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::custom_draw::{self, look, ButtonKind, HeaderStyle};
use super::dialogs::{edit_lines, pick_folder, show_text};
use super::gfx::{mix, Align, Rect, Scale};
use super::modal::{self, title_font, Answer, CardPlace, Tone, WM_CARD_PLACE};
use super::win::{
    create_control, instance, measure_text, place, place_quietly, scale, set_text, to_wide,
    window_text,
};
use super::{dropdown, fill_combo, scroll, WindowState};
use crate::core::engine::{format_bytes, test_rule, ScanItem};
use crate::core::personal_rule::new_rule_id;
use crate::core::rule_check::{
    check_age, check_content, check_keep, check_rule, plain_age, Field, Finding, Level,
    MAX_AGE_HOURS,
};
use crate::core::rule_store::{Origin, RuleEntry, RuleOverride, StoreError};
use crate::core::rules::{escape_env, ResolverKind, Rule};

const CLASS: &str = "WgdRuleEditorClass";
const PANEL_CLASS: &str = "WgdRuleFormClass";
/// A check or a test has an answer.
const WM_ANSWER: u32 = WM_APP + 61;
const CHECK_TIMER: usize = 1;
/// The check waits until the user stops typing.
const CHECK_DELAY_MS: u32 = 300;
const CONTENT_LIMIT: Duration = Duration::from_millis(1500);

const IDE_SAVE: usize = 3201;
const IDE_TEST: usize = 3202;
const IDE_ADVANCED: usize = 3203;
const IDE_RESET: usize = 3204;
const IDE_STATUS: usize = 3205;
const IDE_ADD_TARGET: usize = 3206;
const IDE_ADD_KEEP: usize = 3207;
const IDE_PANEL: usize = 3208;
const IDE_CLOSE: usize = IDCANCEL as usize;
/// Each part gets four ids: question, help, control, message.
const PART_IDS: usize = 3300;

const AGES: [u32; 6] = [0, 1, 6, 24, 72, 168];
const RESOLVERS: [(ResolverKind, &str); 5] = [
    (ResolverKind::GlobPath, "Clean the content of the folders"),
    (
        ResolverKind::KeepNewest,
        "Keep the newest version, clean the older ones",
    ),
    (
        ResolverKind::SignatureDiscovery,
        "Find cache folders by their names",
    ),
    (
        ResolverKind::ProjectBuilds,
        "Find build folders in projects",
    ),
    (ResolverKind::WslReport, "Only measure Linux disks"),
];

/// One question of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Name,
    /// The folders of a built-in rule, only to read.
    Folders,
    Targets,
    Keep,
    Age,
    Hours,
    Tier,
    Programs,
    Id,
    Category,
    Resolver,
    Admin,
    Shared,
    Services,
    Summary,
    Notes,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Line,
    /// Lines of text, and how many are visible.
    Lines(i32),
    /// Text that the user can only read.
    Info(i32),
    Choice,
    Check,
}

const SIMPLE: [Part; 7] = [
    Part::Name,
    Part::Targets,
    Part::Keep,
    Part::Age,
    Part::Hours,
    Part::Tier,
    Part::Programs,
];
const ADVANCED: [Part; 8] = [
    Part::Id,
    Part::Category,
    Part::Resolver,
    Part::Admin,
    Part::Shared,
    Part::Services,
    Part::Summary,
    Part::Notes,
];
const BUILT_IN: [Part; 4] = [Part::Keep, Part::Age, Part::Hours, Part::Folders];

impl Part {
    fn ids(self) -> [usize; 4] {
        let first = PART_IDS + self as usize * 4;
        [first, first + 1, first + 2, first + 3]
    }

    fn control(self) -> usize {
        self.ids()[2]
    }

    fn of_control(id: usize) -> Option<Self> {
        let all = [Part::Folders].into_iter().chain(SIMPLE).chain(ADVANCED);
        let mut all = all;
        all.find(|part| part.control() == id)
    }

    fn kind(self) -> Kind {
        match self {
            Part::Name | Part::Hours | Part::Programs => Kind::Line,
            Part::Category | Part::Services | Part::Summary => Kind::Line,
            Part::Targets | Part::Keep => Kind::Lines(3),
            Part::Notes => Kind::Lines(4),
            Part::Folders => Kind::Info(5),
            Part::Id => Kind::Info(1),
            Part::Age | Part::Tier | Part::Resolver => Kind::Choice,
            Part::Admin | Part::Shared => Kind::Check,
        }
    }

    /// The question, and one line of help.
    fn texts(self) -> (&'static str, &'static str) {
        match self {
            Part::Name => ("What do you want to call it?", "The list shows this name."),
            Part::Folders => (
                "Which folders does this rule clean?",
                "wgd brings these folders with it. You cannot change them here.",
            ),
            Part::Targets => (
                "Which folders can wgd clean?",
                "One folder in each line. wgd cleans everything inside them and keeps the folders.",
            ),
            Part::Keep => (
                "Is there anything inside to keep?",
                "One file or folder in each line. wgd never deletes them.",
            ),
            Part::Age => (
                "Keep files newer than...",
                "New files are often still in use. wgd leaves them alone until they are older.",
            ),
            Part::Hours => ("How many hours?", "A whole number. 24 hours are one day."),
            Part::Tier => (
                "Select it automatically?",
                "Items to review go to the Recycle Bin, and you select them yourself.",
            ),
            Part::Programs => (
                "Skip it while these programs are open",
                "Names of program files with commas, for example chrome.exe, code.exe",
            ),
            Part::Id => (
                "Id",
                "The fixed name of the rule in the file. It never changes.",
            ),
            Part::Category => (
                "Category",
                "Decides the group in the list, for example Browser or Dev.",
            ),
            Part::Resolver => ("How it cleans", "Leave this as it is if you are not sure."),
            Part::Admin => ("Only as administrator", ""),
            Part::Shared => ("The files can be shared with projects", ""),
            Part::Services => (
                "Windows services to pause",
                "Only wuauserv, bits, and dosvc are possible.",
            ),
            Part::Summary => ("Short description", "One sentence that the list shows."),
            Part::Notes => ("Notes", "Everything else that is good to know."),
        }
    }

    fn field(self) -> Option<Field> {
        Some(match self {
            Part::Name => Field::Name,
            Part::Targets => Field::Targets,
            Part::Keep => Field::Keep,
            Part::Age => Field::Age,
            Part::Tier => Field::Tier,
            Part::Programs => Field::Programs,
            Part::Services => Field::Services,
            _ => return None,
        })
    }
}

fn split_lines(text: &str) -> Vec<String> {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    // People often copy a path with quotes.
    lines.map(|l| l.trim_matches('"').to_string()).collect()
}

fn split_commas(text: &str) -> Vec<String> {
    let parts = text.split([',', ';', '\r', '\n']).map(str::trim);
    parts
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// What the user can type or choose, without the window.
#[derive(Debug, Clone, PartialEq)]
struct Form {
    name: String,
    targets: String,
    keep: String,
    age: usize,
    hours: String,
    tier: usize,
    programs: String,
    category: String,
    resolver: usize,
    admin: bool,
    shared: bool,
    services: String,
    summary: String,
    notes: String,
}

impl Form {
    fn of(rule: &Rule, keep: &[String]) -> Self {
        let age = AGES.iter().position(|h| *h == rule.min_age_hours);
        let resolver = RESOLVERS.iter().position(|r| r.0 == rule.resolver);
        Self {
            name: rule.name.clone(),
            targets: edit_lines(&rule.targets.join("\n")),
            keep: edit_lines(&keep.join("\n")),
            age: age.unwrap_or(AGES.len()),
            hours: rule.min_age_hours.to_string(),
            tier: usize::from(rule.tier == 1),
            programs: rule.process_check.join(", "),
            category: rule.category.clone(),
            resolver: resolver.unwrap_or(0),
            admin: rule.requires_admin,
            shared: rule.shared_files,
            services: rule.service_hook.join(", "),
            summary: rule.summary.clone(),
            notes: edit_lines(&rule.notes),
        }
    }

    /// `u32::MAX` if the text is not a number. The check refuses it.
    fn min_age_hours(&self) -> u32 {
        let typed = || self.hours.trim().parse().unwrap_or(u32::MAX);
        AGES.get(self.age).copied().unwrap_or_else(typed)
    }

    /// `base` with the fields that are different from `before`, which is the form of `base`.
    fn apply(&self, base: &Rule, before: &Self) -> Rule {
        let mut rule = base.clone();
        macro_rules! take {
            ($field:ident, $target:ident, $value:expr) => {
                if self.$field != before.$field {
                    rule.$target = $value;
                }
            };
        }
        take!(name, name, self.name.trim().to_string());
        take!(targets, targets, split_lines(&self.targets));
        take!(keep, exclude, split_lines(&self.keep));
        take!(tier, tier, if self.tier == 1 { 1 } else { 2 });
        take!(programs, process_check, split_commas(&self.programs));
        take!(category, category, self.category.trim().to_string());
        take!(resolver, resolver, RESOLVERS[self.resolver].0);
        take!(admin, requires_admin, self.admin);
        take!(shared, shared_files, self.shared);
        take!(services, service_hook, split_commas(&self.services));
        take!(summary, summary, self.summary.trim().to_string());
        take!(notes, notes, self.notes.replace("\r\n", "\n"));
        rule.min_age_hours = self.min_age_hours();
        rule
    }
}

enum Reply {
    /// Number of the check, and what it found in the folders.
    Content(u32, Vec<Finding>),
    Test(Result<Vec<ScanItem>, String>),
}

enum Mode {
    /// `opened` is the rule in the file, or `None` for a new rule.
    Own {
        opened: Option<Rule>,
    },
    BuiltIn {
        base: Rule,
        opened: RuleOverride,
    },
}

struct Editor<'a> {
    state: &'a WindowState,
    title: String,
    mode: Mode,
    /// The rule that the form started with.
    base: Rule,
    before: Form,
    hwnd: Cell<HWND>,
    panel: Cell<HWND>,
    strong: Cell<HFONT>,
    advanced: Cell<bool>,
    scroll: Cell<i32>,
    /// Highest useful value of `scroll`.
    scroll_end: Cell<i32>,
    /// Height below the last question that is still free. The folders of a built-in rule use it.
    spare: Cell<i32>,
    /// Places of the frames around the text boxes in the panel, and the ids of the boxes.
    frames: RefCell<Vec<(RECT, usize)>>,
    findings: RefCell<Vec<Finding>>,
    content: RefCell<Vec<Finding>>,
    check: Cell<u32>,
    /// The answer for this check is still open.
    checking: Cell<bool>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    /// Stops the running test.
    test: RefCell<Option<Arc<AtomicBool>>>,
    ready: Cell<bool>,
    saved: RefCell<Option<String>>,
}

/// Opens the form for a rule in the list. Returns the id if something was saved.
pub unsafe fn edit(state: &WindowState, entry: &RuleEntry) -> Option<String> {
    let (title, mode, keep) = match &entry.origin {
        Origin::Own { .. } => {
            let opened = Some(entry.rule.clone());
            let keep = entry.rule.exclude.clone();
            ("Edit Rule".to_string(), Mode::Own { opened }, keep)
        }
        Origin::BuiltIn { base, change } => {
            let mode = Mode::BuiltIn {
                base: (**base).clone(),
                opened: change.clone(),
            };
            (entry.rule.name.clone(), mode, change.keep.clone())
        }
    };
    run(state, title, mode, entry.rule.clone(), &keep)
}

/// Opens the form for a new rule, or for a copy of `template`. Returns the id if it was saved.
pub unsafe fn create(state: &WindowState, template: Option<&Rule>) -> Option<String> {
    let (title, rule) = match template {
        Some(rule) => {
            let name = format!("{} (copy)", rule.name);
            (
                "Duplicate Rule",
                Rule {
                    name,
                    enabled: true,
                    ..rule.clone()
                },
            )
        }
        None => ("New Rule", empty_rule()),
    };
    let keep = rule.exclude.clone();
    run(
        state,
        title.to_string(),
        Mode::Own { opened: None },
        rule,
        &keep,
    )
}

fn empty_rule() -> Rule {
    Rule {
        id: String::new(),
        name: String::new(),
        tier: 2,
        category: "Custom".to_string(),
        targets: Vec::new(),
        exclude: Vec::new(),
        requires_admin: false,
        process_check: Vec::new(),
        service_hook: Vec::new(),
        resolver: ResolverKind::GlobPath,
        summary: String::new(),
        notes: String::new(),
        min_age_hours: 0,
        shared_files: false,
        enabled: true,
    }
}

unsafe fn run(
    state: &WindowState,
    title: String,
    mode: Mode,
    base: Rule,
    keep: &[String],
) -> Option<String> {
    modal::register_class(CLASS, editor_proc);
    modal::register_class(PANEL_CLASS, panel_proc);
    let editor = Editor {
        state,
        title: title.clone(),
        mode,
        before: Form::of(&base, keep),
        base,
        hwnd: Cell::new(null_mut()),
        panel: Cell::new(null_mut()),
        strong: Cell::new(null_mut()),
        advanced: Cell::new(false),
        scroll: Cell::new(0),
        scroll_end: Cell::new(0),
        spare: Cell::new(0),
        frames: RefCell::default(),
        findings: RefCell::default(),
        content: RefCell::default(),
        check: Cell::new(0),
        checking: Cell::new(false),
        replies: Arc::default(),
        test: RefCell::default(),
        ready: Cell::new(false),
        saved: RefCell::default(),
    };
    let data = (&raw const editor).cast::<c_void>();
    // The panel passes the focus on to its first control.
    state.run_card(CLASS, &title, "", data, &editor.hwnd, IDE_PANEL as i32);
    if let Some(cancel) = editor.test.borrow().as_ref() {
        cancel.store(true, Ordering::Relaxed);
    }
    DeleteObject(editor.strong.get());
    editor.saved.take()
}

impl Editor<'_> {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.state.dpi.get())
    }

    fn is_own(&self) -> bool {
        matches!(self.mode, Mode::Own { .. })
    }

    /// The questions of this form in their order, also those that are not visible now.
    fn parts(&self) -> Vec<Part> {
        match self.mode {
            Mode::Own { .. } => SIMPLE.into_iter().chain(ADVANCED).collect(),
            Mode::BuiltIn { .. } => BUILT_IN.to_vec(),
        }
    }

    unsafe fn is_shown(&self, part: Part) -> bool {
        match part {
            Part::Hours => self.choice(Part::Age) == AGES.len(),
            _ => self.advanced.get() || !ADVANCED.contains(&part),
        }
    }

    /// A control of the panel or of the window.
    unsafe fn item(&self, id: usize) -> HWND {
        let inside = GetDlgItem(self.panel.get(), id as i32);
        if inside.is_null() {
            GetDlgItem(self.hwnd.get(), id as i32)
        } else {
            inside
        }
    }

    unsafe fn text(&self, part: Part) -> String {
        window_text(self.item(part.control()))
    }

    unsafe fn choice(&self, part: Part) -> usize {
        SendMessageW(self.item(part.control()), CB_GETCURSEL, 0, 0).max(0) as usize
    }

    unsafe fn is_on(&self, part: Part) -> bool {
        SendMessageW(self.item(part.control()), BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT
    }

    unsafe fn form(&self) -> Form {
        let mut form = self.before.clone();
        form.keep = self.text(Part::Keep);
        form.age = self.choice(Part::Age);
        form.hours = self.text(Part::Hours);
        if self.is_own() {
            form.name = self.text(Part::Name);
            form.targets = self.text(Part::Targets);
            form.tier = self.choice(Part::Tier);
            form.programs = self.text(Part::Programs);
            form.category = self.text(Part::Category);
            form.resolver = self.choice(Part::Resolver);
            form.admin = self.is_on(Part::Admin);
            form.shared = self.is_on(Part::Shared);
            form.services = self.text(Part::Services);
            form.summary = self.text(Part::Summary);
            form.notes = self.text(Part::Notes);
        }
        form
    }

    unsafe fn change(&self, base: &Rule) -> RuleOverride {
        let form = self.form();
        let hours = form.min_age_hours();
        let enabled = match &self.mode {
            Mode::BuiltIn { opened, .. } => opened.enabled,
            Mode::Own { .. } => None,
        };
        RuleOverride {
            id: base.id.clone(),
            enabled,
            min_age_hours: (hours != base.min_age_hours).then_some(hours),
            keep: split_lines(&form.keep),
        }
    }

    /// The rule as the form describes it now.
    unsafe fn rule(&self) -> Rule {
        match &self.mode {
            Mode::Own { .. } => self.form().apply(&self.base, &self.before),
            Mode::BuiltIn { base, .. } => {
                let mut rule = base.clone();
                self.change(base).apply(&mut rule);
                rule
            }
        }
    }

    unsafe fn create_controls(&self) {
        let hwnd = self.hwnd.get();
        let font = self.state.font.get();
        let mut strong: LOGFONTW = std::mem::zeroed();
        let size = size_of::<LOGFONTW>() as i32;
        GetObjectW(font, size, (&raw mut strong).cast());
        strong.lfWeight = 600;
        self.strong.set(CreateFontIndirectW(&strong));
        let class = to_wide(PANEL_CLASS);
        let panel = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            hwnd,
            IDE_PANEL as *mut c_void,
            instance(),
            (self as *const Self).cast(),
        );
        self.panel.set(panel);
        let style = self.style();
        scroll::install(panel, style, |palette| palette.window);
        for part in self.parts() {
            self.create_part(part);
        }
        let stop = WS_CHILD | WS_VISIBLE | WS_TABSTOP;
        if self.is_own() {
            create_control("BUTTON", "Ad&vanced", stop, panel, IDE_ADVANCED, font);
        }
        create_control("STATIC", "", WS_CHILD | WS_VISIBLE, hwnd, IDE_STATUS, font);
        create_control("BUTTON", "&Save", stop, hwnd, IDE_SAVE, font);
        create_control("BUTTON", "&Test", stop, hwnd, IDE_TEST, font);
        if let Mode::BuiltIn { opened, .. } = &self.mode {
            let reset = create_control("BUTTON", "&Reset", stop, hwnd, IDE_RESET, font);
            EnableWindow(reset, i32::from(!opened.is_empty()));
        }
        create_control("BUTTON", "Cancel", stop, hwnd, IDE_CLOSE, font);
        self.fill();
        self.ready.set(true);
        self.check_now();
    }

    fn style(&self) -> HeaderStyle {
        HeaderStyle {
            gfx: &self.state.gfx,
            theme: &self.state.theme,
        }
    }

    unsafe fn create_part(&self, part: Part) {
        let (panel, font) = (self.panel.get(), self.state.font.get());
        let [question_id, help_id, id, message_id] = part.ids();
        let (question, help) = part.texts();
        let label = WS_CHILD | SS_NOPREFIX;
        let stop = WS_CHILD | WS_TABSTOP;
        // The text right before a control is its name for screen readers.
        create_control("STATIC", help, label, panel, help_id, font);
        if part.kind() != Kind::Check {
            create_control(
                "STATIC",
                question,
                label,
                panel,
                question_id,
                self.strong.get(),
            );
        }
        let edit = |style: i32| {
            let edit = create_control("EDIT", "", stop | style as u32, panel, id, font);
            SendMessageW(edit, EM_SETLIMITTEXT, 64 * 1024, 0);
            edit
        };
        let many = ES_MULTILINE | ES_AUTOVSCROLL;
        match part.kind() {
            Kind::Line => {
                edit(ES_AUTOHSCROLL);
            }
            Kind::Lines(_) => {
                let edit = edit(many | ES_WANTRETURN | WS_VSCROLL as i32);
                scroll::install(edit, self.style(), |palette| palette.surface);
            }
            Kind::Info(_) => {
                let edit = edit(many | ES_READONLY | WS_VSCROLL as i32);
                scroll::install(edit, self.style(), |palette| palette.surface);
            }
            Kind::Choice => {
                let style = (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32;
                let combo = create_control("COMBOBOX", "", stop | style, panel, id, font);
                dropdown::install(combo, self.style());
            }
            Kind::Check => {
                let style = stop | (BS_AUTOCHECKBOX | BS_NOTIFY) as u32;
                create_control("BUTTON", question, style, panel, id, font);
            }
        }
        create_control("STATIC", "", label, panel, message_id, font);
        let add = match part {
            Part::Targets => IDE_ADD_TARGET,
            Part::Keep => IDE_ADD_KEEP,
            _ => return,
        };
        let style = stop | BS_NOTIFY as u32;
        create_control("BUTTON", "Add Folder...", style, panel, add, font);
    }

    unsafe fn fill(&self) {
        let form = &self.before;
        let set = |part: Part, text: &str| set_text(self.item(part.control()), text);
        let choose = |part: Part, items: &[String], index: usize| {
            let combo = self.item(part.control());
            fill_combo(combo, items.iter().map(String::as_str));
            SendMessageW(combo, CB_SETCURSEL, index, 0);
        };
        set(Part::Keep, &form.keep);
        let standard = match &self.mode {
            Mode::BuiltIn { base, .. } => Some(base.min_age_hours),
            Mode::Own { .. } => None,
        };
        let mut ages: Vec<String> = AGES
            .iter()
            .map(|&hours| {
                let text = match hours {
                    0 => "No limit".to_string(),
                    hours => plain_age(hours),
                };
                let mark = if standard == Some(hours) {
                    " (standard)"
                } else {
                    ""
                };
                text + mark
            })
            .collect();
        ages.push("Another time...".to_string());
        choose(Part::Age, &ages, form.age);
        set(Part::Hours, &form.hours);
        if let Mode::BuiltIn { base, .. } = &self.mode {
            let mut text = base.targets.join("\n");
            if !base.exclude.is_empty() {
                text.push_str("\n\nwgd always keeps:\n");
                text.push_str(&base.exclude.join("\n"));
            }
            if !base.notes.is_empty() {
                text.push_str(&format!("\n\n{}", base.notes));
            }
            set(Part::Folders, &edit_lines(&text));
            return;
        }
        set(Part::Name, &form.name);
        set(Part::Targets, &form.targets);
        let tiers = ["No, I want to review it first", "Yes, it is always safe"];
        choose(Part::Tier, &tiers.map(String::from), form.tier);
        set(Part::Programs, &form.programs);
        let id = match self.base.id.as_str() {
            "" => "wgd makes it from the name when you save.",
            id if self.is_new() => &format!("wgd makes a new one. The original has {id}"),
            id => id,
        };
        set(Part::Id, id);
        set(Part::Category, &form.category);
        choose(
            Part::Resolver,
            &RESOLVERS.map(|r| r.1.to_string()),
            form.resolver,
        );
        for (part, on) in [(Part::Admin, form.admin), (Part::Shared, form.shared)] {
            SendMessageW(self.item(part.control()), BM_SETCHECK, usize::from(on), 0);
        }
        set(Part::Services, &form.services);
        set(Part::Summary, &form.summary);
        set(Part::Notes, &form.notes);
    }

    fn is_new(&self) -> bool {
        matches!(self.mode, Mode::Own { opened: None })
    }

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let px = |v: i32| self.px(v);
        let (margin, gap, button_h) = (px(18), px(8), px(32));
        let inner = rc.right - 2 * margin;
        let button_y = rc.bottom - margin - button_h;
        let mut x = margin;
        for (id, width) in [(IDE_SAVE, 88), (IDE_TEST, 88), (IDE_RESET, 76)] {
            let button = self.item(id);
            if !button.is_null() {
                place(button, x, button_y, px(width), button_h);
                x += px(width) + gap;
            }
        }
        let close_x = rc.right - margin - px(88);
        place(self.item(IDE_CLOSE), close_x, button_y, px(88), button_h);
        let status_h = px(18);
        let status_y = button_y + (button_h - status_h) / 2;
        place(
            self.item(IDE_STATUS),
            x + gap,
            status_y,
            (close_x - x - 2 * gap).max(0),
            status_h,
        );
        let top = margin + px(36);
        let panel_h = (button_y - px(12) - top).max(0);
        place(self.panel.get(), margin, top, inner, panel_h);
        self.layout_panel();
        custom_draw::redraw_all(self.hwnd.get());
    }

    /// Places the questions below each other. The panel scrolls if they need more space. The caller
    /// must draw the panel again.
    unsafe fn layout_panel(&self) {
        let panel = self.panel.get();
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(panel, &mut rc);
        if rc.right <= 0 || rc.bottom <= 0 {
            return;
        }
        let mut height = 0;
        place_quietly(|| {
            self.spare.set(0);
            height = self.place_parts(rc.right);
            if height < rc.bottom && !self.is_own() {
                self.spare.set(rc.bottom - height);
                height = self.place_parts(rc.right);
            }
            self.scroll_end.set((height - rc.bottom).max(0));
            let scroll = self.scroll.get().min(self.scroll_end.get());
            if scroll != self.scroll.replace(scroll) {
                self.place_parts(rc.right);
            }
        });
        let mut info: SCROLLINFO = std::mem::zeroed();
        info.cbSize = size_of::<SCROLLINFO>() as u32;
        // The bar must not disappear, because the width of the questions would change.
        info.fMask = SIF_ALL | SIF_DISABLENOSCROLL;
        info.nMax = height - 1;
        info.nPage = rc.bottom as u32;
        info.nPos = self.scroll.get();
        SetScrollInfo(panel, SB_VERT, &info, 1);
        scroll::follow(panel);
    }

    /// Returns the height of all questions.
    unsafe fn place_parts(&self, width: i32) -> i32 {
        let px = |v: i32| self.px(v);
        let (font, strong) = (self.state.font.get(), self.strong.get());
        // Space for the focus frames.
        let left = px(3);
        let width = width - px(12) - left;
        let mut y = px(3) - self.scroll.get();
        let mut frames = Vec::new();
        for part in self.parts() {
            if self.is_own() && part == ADVANCED[0] {
                place(self.item(IDE_ADVANCED), left, y, px(150), px(30));
                y += px(30) + px(14);
            }
            let shown = self.is_shown(part);
            let ids = part.ids();
            let show = if shown { SW_SHOWNA } else { SW_HIDE };
            for id in ids {
                ShowWindow(self.item(id), show);
            }
            if !shown {
                continue;
            }
            let (question, help) = part.texts();
            if part.kind() != Kind::Check {
                let h = measure_text(strong, question, width).1;
                place(self.item(ids[0]), left, y, width, h);
                y += h + px(1);
            }
            if !help.is_empty() {
                let h = measure_text(font, help, width).1;
                place(self.item(ids[1]), left, y, width, h);
                y += h + px(5);
            }
            let control = self.item(ids[2]);
            let row = |lines: i32| lines * measure_text(font, "Ag", 0).1 + px(14);
            let mut framed = |x: i32, w: i32, h: i32| {
                let frame = RECT {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                };
                frames.push((frame, ids[2]));
                place(control, x + px(10), y + px(7), w - px(14), h - px(14));
                h
            };
            y += match part.kind() {
                Kind::Line if part == Part::Hours => framed(left, px(110), row(1)),
                Kind::Line => framed(left, width, row(1)),
                Kind::Lines(lines) => {
                    let add = match part {
                        Part::Targets => IDE_ADD_TARGET,
                        Part::Keep => IDE_ADD_KEEP,
                        _ => 0,
                    };
                    let add_w = if add == 0 { 0 } else { px(118) };
                    if add != 0 {
                        let button = self.item(add);
                        ShowWindow(button, SW_SHOWNA);
                        place(button, left + width - px(110), y, px(110), px(30));
                    }
                    framed(left, width - add_w, row(lines))
                }
                Kind::Info(lines) => framed(left, width, row(lines) + self.spare.get()),
                Kind::Choice => {
                    dropdown::place_combo(control, left, y, width.min(px(380)), px(30));
                    px(30)
                }
                Kind::Check => {
                    place(control, left - px(4), y, width, px(28));
                    px(28)
                }
            };
            let message = window_text(self.item(ids[3]));
            let h = measure_text(font, &message, width).1;
            place(self.item(ids[3]), left, y + px(4), width, h);
            y += if h > 0 { h + px(4) } else { 0 } + px(16);
        }
        self.frames.replace(frames);
        y + self.scroll.get()
    }

    unsafe fn scroll_to(&self, y: i32) {
        let y = y.clamp(0, self.scroll_end.get());
        if self.scroll.replace(y) != y {
            self.layout_panel();
            custom_draw::redraw_all(self.panel.get());
        }
    }

    /// Scrolls until the control with the focus is visible.
    unsafe fn show_control(&self, id: usize) {
        let panel = self.panel.get();
        let (mut item, mut view): (RECT, RECT) = std::mem::zeroed();
        GetWindowRect(self.item(id), &mut item);
        GetWindowRect(panel, &mut view);
        // The question above belongs to the control.
        let (above, below) = (self.px(50), self.px(24));
        let y = self.scroll.get();
        if item.top - above < view.top {
            self.scroll_to(y - (view.top - item.top + above));
        } else if item.bottom + below > view.bottom {
            let more = item.bottom + below - view.bottom;
            self.scroll_to(y + more.min(item.top - above - view.top));
        }
    }

    unsafe fn on_scroll(&self, code: i32, position: i32) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.panel.get(), &mut rc);
        let now = self.scroll.get();
        self.scroll_to(match code {
            SB_LINEUP => now - self.px(40),
            SB_LINEDOWN => now + self.px(40),
            SB_PAGEUP => now - rc.bottom,
            SB_PAGEDOWN => now + rc.bottom,
            SB_THUMBPOSITION | SB_THUMBTRACK => position,
            _ => return,
        });
    }

    unsafe fn problems(&self, rule: &Rule) -> Vec<Finding> {
        let ctx = &self.state.ctx;
        let mut findings = match &self.mode {
            Mode::Own { .. } => check_rule(rule, ctx),
            Mode::BuiltIn { base, .. } => {
                let mut found =
                    check_keep(&split_lines(&self.text(Part::Keep)), &base.targets, ctx);
                found.extend(check_age(rule, ctx));
                found
            }
        };
        if rule.min_age_hours == u32::MAX {
            findings.retain(|f| f.field != Field::Age);
            findings.push(Finding {
                field: Field::Age,
                level: Level::Error,
                text: format!("Write a number from 0 to {MAX_AGE_HOURS}."),
            });
        }
        findings
    }

    /// Checks everything that needs no look into the folders, and starts the rest.
    unsafe fn check_now(&self) {
        KillTimer(self.hwnd.get(), CHECK_TIMER);
        let rule = self.rule();
        let ctx = &self.state.ctx;
        let mut findings = self.problems(&rule);
        // An empty new form is not a mistake yet.
        if self.is_new() && self.form() == self.before && self.base.id.is_empty() {
            findings.clear();
        }
        self.findings.replace(findings);
        self.show_findings();
        if !self.is_own() {
            return;
        }
        let number = self.check.get().wrapping_add(1);
        self.check.set(number);
        self.checking.set(true);
        let ctx = ctx.clone();
        let reply = self.reply();
        thread::spawn(move || {
            reply(Reply::Content(
                number,
                check_content(&rule, &ctx, CONTENT_LIMIT),
            ));
        });
    }

    /// Sends an answer from another thread to this window.
    fn reply(&self) -> impl FnOnce(Reply) + Send + 'static {
        let (replies, hwnd) = (Arc::clone(&self.replies), self.hwnd.get() as isize);
        move |reply| {
            let mut queue = replies.lock().unwrap_or_else(PoisonError::into_inner);
            queue.push_back(reply);
            unsafe {
                PostMessageW(hwnd as HWND, WM_ANSWER, 0, 0);
            }
        }
    }

    unsafe fn on_answer(&self) {
        loop {
            let mut queue = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(reply) = queue.pop_front() else {
                return;
            };
            // A message box below pumps messages, and this lock must be free then.
            drop(queue);
            match reply {
                Reply::Content(number, found) => {
                    if number == self.check.get() {
                        self.checking.set(false);
                        self.content.replace(found);
                        self.show_findings();
                    }
                }
                Reply::Test(result) => self.show_test(result),
            }
        }
    }

    unsafe fn show_findings(&self) {
        let mut changed = false;
        for part in self.parts() {
            let text = {
                let (findings, content) = (self.findings.borrow(), self.content.borrow());
                let mut found: Vec<&Finding> = findings
                    .iter()
                    .chain(content.iter())
                    .filter(|f| Some(f.field) == part.field())
                    .collect();
                found.sort_by_key(|f| std::cmp::Reverse(f.level));
                let texts: Vec<&str> = found.iter().take(4).map(|f| f.text.as_str()).collect();
                edit_lines(&texts.join("\n"))
            };
            let message = self.item(part.ids()[3]);
            if window_text(message) != text {
                set_text(message, &text);
                changed = true;
            }
        }
        if changed {
            self.layout_panel();
            custom_draw::redraw_all(self.panel.get());
        }
    }

    unsafe fn set_status(&self, text: &str) {
        set_text(self.item(IDE_STATUS), text);
        custom_draw::redraw_all(self.hwnd.get());
    }

    unsafe fn on_command(&self, id: usize, code: u32) {
        if !self.ready.get() {
            return;
        }
        if let Some(part) = Part::of_control(id) {
            let focus = match part.kind() {
                Kind::Choice => CBN_SETFOCUS,
                Kind::Check => BN_SETFOCUS,
                _ => EN_SETFOCUS,
            };
            let is_box = !matches!(part.kind(), Kind::Choice | Kind::Check);
            if is_box && (code == EN_SETFOCUS || code == EN_KILLFOCUS) {
                // The panel draws the frame of the box.
                InvalidateRect(self.panel.get(), std::ptr::null(), 1);
            }
            if code == focus {
                return self.show_control(id);
            }
            let is_choice = part.kind() == Kind::Choice && code == CBN_SELCHANGE;
            let is_text = is_box && code == EN_CHANGE;
            if is_choice {
                if part == Part::Age {
                    self.layout_panel();
                    custom_draw::redraw_all(self.panel.get());
                }
                self.check_now();
            } else if is_text {
                SetTimer(self.hwnd.get(), CHECK_TIMER, CHECK_DELAY_MS, None);
            }
            return;
        }
        match (id, code) {
            (IDE_ADD_TARGET | IDE_ADD_KEEP, BN_SETFOCUS) => self.show_control(id),
            (IDE_ADD_TARGET, BN_CLICKED) => self.add_folder(Part::Targets),
            (IDE_ADD_KEEP, BN_CLICKED) => self.add_folder(Part::Keep),
            (IDE_ADVANCED, BN_CLICKED) => {
                self.advanced.set(!self.advanced.get());
                self.layout_panel();
                custom_draw::redraw_all(self.panel.get());
            }
            (IDE_SAVE, BN_CLICKED) => self.save(),
            (IDE_TEST, BN_CLICKED) => self.start_test(),
            (IDE_RESET, BN_CLICKED) => self.reset(),
            (IDE_CLOSE, BN_CLICKED) => self.cancel(),
            _ => {}
        }
    }

    unsafe fn add_folder(&self, part: Part) {
        let title = match part {
            Part::Targets => "Choose a folder whose content can be deleted",
            _ => "Choose a folder to keep",
        };
        let Some(folder) = pick_folder(self.state.hwnd.get(), title) else {
            return;
        };
        let mut lines = split_lines(&self.text(part));
        lines.push(escape_env(&folder.display().to_string()));
        set_text(self.item(part.control()), &edit_lines(&lines.join("\n")));
        self.check_now();
    }

    unsafe fn cancel(&self) {
        let title = "Discard your changes?";
        let changed = self.form() != self.before;
        let text = "You did not save the changes to this rule.";
        if !changed || self.state.confirm(title, text, Tone::Question, "Discard") {
            self.state.close_card(self.hwnd.get());
        }
    }

    unsafe fn save(&self) {
        self.check_now();
        let rule = self.rule();
        let findings = self.problems(&rule);
        if let Some(first) = findings.iter().find(|f| f.level == Level::Error) {
            self.findings.replace(findings.clone());
            self.show_findings();
            let mut parts = self.parts().into_iter();
            if let Some(part) = parts.find(|p| p.field() == Some(first.field)) {
                if ADVANCED.contains(&part) && !self.advanced.replace(true) {
                    self.layout_panel();
                    custom_draw::redraw_all(self.panel.get());
                }
                let hours = self.is_shown(Part::Hours) && part == Part::Age;
                let part = if hours { Part::Hours } else { part };
                SetFocus(self.item(part.control()));
            }
            // The reason is next to the field, which has the focus now.
            return self.set_status("Not saved. Correct the marked field.");
        }
        let result = match &self.mode {
            Mode::Own { opened } => {
                if !self.confirm_content(&rule) {
                    return;
                }
                self.save_own(rule, opened.as_ref())
            }
            Mode::BuiltIn { base, opened } => {
                let change = self.change(base);
                let store = self.state.rule_store();
                let saved = store.save_override(change, opened, &self.state.ctx);
                saved.map(|()| base.id.clone())
            }
        };
        match result {
            Ok(id) => self.finish(id),
            Err(StoreError::Changed) => self.on_changed_outside(),
            Err(StoreError::Failed(e)) => self.show_problem(&e),
        }
    }

    /// Asks once more if the folders do not look like a cache.
    unsafe fn confirm_content(&self, rule: &Rule) -> bool {
        // The last answer can be for another text.
        let found = if self.checking.get() {
            check_content(rule, &self.state.ctx, CONTENT_LIMIT)
        } else {
            self.content.borrow().clone()
        };
        let serious: Vec<String> = found
            .into_iter()
            .filter(|f| f.text.contains("does not look like a cache"))
            .map(|f| f.text)
            .collect();
        if serious.is_empty() || rule.targets == self.base.targets && !self.is_new() {
            return true;
        }
        let text = format!("{}\n\nSave the rule anyway?", serious.join("\n"));
        let title = "Check the folders";
        self.state
            .confirm(title, &text, Tone::Warning, "Save anyway")
    }

    unsafe fn save_own(&self, mut rule: Rule, opened: Option<&Rule>) -> Result<String, StoreError> {
        let store = self.state.rule_store();
        if opened.is_none() {
            let entries = store.load()?;
            rule.id = new_rule_id(&rule.name, entries.iter().map(|e| e.rule.id.as_str()));
        }
        store.save_rule(&rule, opened, &self.state.ctx)?;
        Ok(rule.id)
    }

    unsafe fn finish(&self, id: String) {
        self.state.log(&format!("The rule \"{id}\" is saved."));
        self.saved.replace(Some(id));
        self.state.close_card(self.hwnd.get());
    }

    /// Nothing is lost: the version in the file stays, and the form can become a second rule.
    unsafe fn on_changed_outside(&self) {
        let title = "The rule has changed";
        if !self.is_own() {
            let text = "Another program or window changed this rule while the form was open. Close the form and open it again to see the new values.";
            return self.state.tell(title, text, Tone::Warning);
        }
        let text = "Another program or window changed or deleted this rule while the form was open. wgd did not write over it.\n\nYou can save your version as a second rule.";
        let (copy, back) = ("Save as a copy", "Back to the form");
        if self.state.ask(title, text, Tone::Warning, copy, back) != Answer::Accepted {
            return;
        }
        match self.save_own(self.rule(), None) {
            Ok(id) => self.finish(id),
            Err(e) => self.show_problem(&e.to_string()),
        }
    }

    unsafe fn show_problem(&self, reason: &str) {
        self.state.log(&format!("The rule was not saved: {reason}"));
        let text = format!("{reason}\n\nNothing was saved, and the file is unchanged.");
        self.state
            .tell("The rule was not saved", &text, Tone::Warning);
    }

    unsafe fn reset(&self) {
        let Mode::BuiltIn { base, .. } = &self.mode else {
            return;
        };
        let text = "wgd forgets your changes to this rule and uses it as it came with wgd.";
        let state = self.state;
        if !state.confirm("Reset this rule?", text, Tone::Question, "Reset") {
            return;
        }
        match state.rule_store().reset(&base.id) {
            Ok(()) => self.finish(base.id.clone()),
            Err(e) => self.show_problem(&e),
        }
    }

    /// The button stops a running test.
    unsafe fn start_test(&self) {
        if let Some(cancel) = self.test.borrow().as_ref() {
            cancel.store(true, Ordering::Relaxed);
            return self.set_status("Stopping...");
        }
        self.check_now();
        let rule = self.rule();
        let blocked = self
            .findings
            .borrow()
            .iter()
            .any(|f| f.level == Level::Error);
        if blocked || rule.targets.is_empty() {
            return self.set_status("Correct the fields first.");
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.test.replace(Some(Arc::clone(&cancel)));
        set_text(self.item(IDE_TEST), "S&top");
        self.set_status("Looking for files. Nothing is deleted.");
        let (ctx, reply) = (self.state.ctx.clone(), self.reply());
        let ignored = self.state.ignore_list.borrow().clone();
        let store = self.state.rule_store();
        thread::spawn(move || {
            // A broken rule file has its own message. The test then has no other rules.
            let entries = store.load().unwrap_or_default();
            let rules: Vec<Rule> = entries.into_iter().map(|entry| entry.rule).collect();
            reply(Reply::Test(test_rule(
                &ctx, &rule, &rules, &ignored, &cancel,
            )));
        });
    }

    unsafe fn show_test(&self, result: Result<Vec<ScanItem>, String>) {
        let cancel = self.test.take();
        set_text(self.item(IDE_TEST), "&Test");
        self.set_status("");
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return self.set_status("The test was stopped.");
        }
        let (header, body) = test_text(&result);
        show_text(self.state, "What this rule finds now", &header, &body);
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
                &self.title,
                title,
                title_font(scale),
                Align::Left,
                palette.text,
            );
        });
    }

    unsafe fn paint_panel(&self, hdc: HDC) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.panel.get(), &mut rc);
        let palette = self.state.theme.palette();
        let scale = Scale::of(self.state.dpi.get());
        let back = palette.window;
        let frames = self.frames.borrow();
        let focused = GetDlgCtrlID(GetFocus()) as usize;
        self.state.gfx.paint(hdc, &rc, Some(back), back, &|p| {
            for (frame, id) in frames.iter() {
                let frame = Rect::of(frame);
                let (width, color) = if *id == focused {
                    (scale.px(2.0), palette.safe)
                } else {
                    (1.0, mix(palette.line, palette.muted, 0.5))
                };
                p.fill_round(frame, scale.px(4.0), palette.surface);
                p.stroke_round(frame, scale.px(4.0), width, color);
            }
        });
    }

    /// Messages of the controls, from the window and from the panel.
    unsafe fn on_message(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        Some(match msg {
            WM_COMMAND => {
                self.on_command(wparam & 0xFFFF, ((wparam >> 16) & 0xFFFF) as u32);
                0
            }
            WM_DRAWITEM => {
                let item = &*(lparam as *const DRAWITEMSTRUCT);
                dropdown::draw_row(item, &self.state.gfx, &self.state.theme);
                1
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => {
                let (hdc, control) = (wparam as HDC, lparam as HWND);
                let theme = &self.state.theme;
                let brush = theme.control_color(msg, hdc, control, false);
                let id = GetDlgCtrlID(control) as usize;
                if id >= PART_IDS && msg == WM_CTLCOLORSTATIC {
                    let palette = theme.palette();
                    match (id - PART_IDS) % 4 {
                        1 => SetTextColor(hdc, palette.muted),
                        3 => SetTextColor(hdc, palette.review),
                        _ => 0,
                    };
                }
                brush
            }
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                let cd = &*(lparam as *const NMCUSTOMDRAW);
                let part = Part::of_control(cd.hdr.idFrom);
                let kind = match cd.hdr.idFrom {
                    IDE_SAVE => ButtonKind::Primary,
                    IDE_ADVANCED => ButtonKind::Quiet,
                    _ if part.is_some_and(|p| p.kind() == Kind::Check) => ButtonKind::CheckBox,
                    _ => ButtonKind::Normal,
                };
                let icon = if self.advanced.get() {
                    super::custom_draw::icon::CHEVRON_UP
                } else {
                    super::custom_draw::icon::CHEVRON_DOWN
                };
                let icon = (cd.hdr.idFrom == IDE_ADVANCED).then_some(icon);
                let (gfx, theme) = (&self.state.gfx, &self.state.theme);
                let back = Some(theme.palette().window);
                custom_draw::draw_button(cd, gfx, theme, look(kind, icon), back)
            }
            _ => return None,
        })
    }
}

fn test_text(result: &Result<Vec<ScanItem>, String>) -> (String, String) {
    const MAX_PATHS: usize = 200;
    let items = match result {
        Ok(items) => items,
        Err(e) => return ("wgd found a problem.".to_string(), e.clone()),
    };
    let bytes: u64 = items.iter().map(|i| i.bytes).sum();
    let files: u64 = items.iter().map(|i| i.files).sum();
    let new: u64 = items.iter().map(|i| i.too_new_bytes).sum();
    let kept = match items.iter().find(|i| i.too_new_files > 0) {
        Some(item) => format!(
            " {} is newer than {} and stays.",
            format_bytes(new),
            plain_age(item.min_age_hours)
        ),
        None => String::new(),
    };
    let header = format!(
        "{} in {files} file(s) can be cleaned.{kept} This was only a test, and nothing was deleted.",
        format_bytes(bytes)
    );
    let mut found: Vec<(u64, String)> = items
        .iter()
        .flat_map(|item| {
            let sizes = item.path_bytes.iter().copied().chain(std::iter::repeat(0));
            let paths = item.paths.iter().map(|p| p.display().to_string());
            sizes.zip(paths).collect::<Vec<_>>()
        })
        .collect();
    found.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
    if found.is_empty() {
        return (header, "Nothing was found on this PC.".to_string());
    }
    let mut body = String::new();
    for (size, path) in found.iter().take(MAX_PATHS) {
        body.push_str(&format!("{}\t{path}\n", format_bytes(*size)));
    }
    if found.len() > MAX_PATHS {
        body.push_str(&format!("(+{} more)\n", found.len() - MAX_PATHS));
    }
    (header, body)
}

unsafe fn editor_of<'a>(hwnd: HWND) -> Option<&'a Editor<'a>> {
    (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Editor).as_ref()
}

unsafe extern "system" fn editor_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let editor = &*(create.lpCreateParams as *const Editor);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        editor.hwnd.set(hwnd);
        editor.create_controls();
        return 0;
    }
    // `run` keeps the value alive until WM_NCDESTROY.
    let Some(editor) = editor_of(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    if let Some(result) = editor.on_message(msg, wparam, lparam) {
        return result;
    }
    match msg {
        WM_SIZE => {
            editor.layout();
            0
        }
        WM_CARD_PLACE => {
            let card = &mut *(lparam as *mut CardPlace);
            let height = if editor.is_own() { 680 } else { 600 };
            card.size = (editor.px(720), editor.px(height));
            0
        }
        DM_GETDEFID => modal::focused_button(hwnd),
        WM_TIMER if wparam == CHECK_TIMER => {
            editor.check_now();
            0
        }
        WM_ANSWER => {
            editor.on_answer();
            0
        }
        WM_MOUSEWHEEL => SendMessageW(editor.panel.get(), msg, wparam, lparam),
        WM_CLOSE => {
            editor.cancel();
            0
        }
        WM_ERASEBKGND => {
            editor.paint(wparam as HDC);
            1
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            editor.hwnd.set(null_mut());
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return 0;
    }
    let Some(editor) = editor_of(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    if let Some(result) = editor.on_message(msg, wparam, lparam) {
        return result;
    }
    match msg {
        WM_SETFOCUS => {
            SetFocus(editor.item(editor.parts()[0].control()));
            0
        }
        WM_VSCROLL => {
            let position = (wparam >> 16) & 0xFFFF;
            editor.on_scroll((wparam & 0xFFFF) as i32, position as i32);
            0
        }
        WM_MOUSEWHEEL => {
            let turn = i32::from((wparam >> 16) as i16);
            editor.scroll_to(editor.scroll.get() - turn * editor.px(80) / WHEEL_DELTA as i32);
            0
        }
        WM_ERASEBKGND => {
            editor.paint_panel(wparam as HDC);
            1
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The message of a question has the id after its control.
#[cfg(test)]
pub(super) mod test_ids {
    use super::{Part, PART_IDS};

    const fn control(part: Part) -> usize {
        PART_IDS + part as usize * 4 + 2
    }
    pub const PANEL: usize = super::IDE_PANEL;
    pub const SAVE: usize = super::IDE_SAVE;
    pub const TEST: usize = super::IDE_TEST;
    pub const ADVANCED: usize = super::IDE_ADVANCED;
    pub const NAME: usize = control(Part::Name);
    pub const TARGETS: usize = control(Part::Targets);
    pub const KEEP: usize = control(Part::Keep);
    pub const AGE: usize = control(Part::Age);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::rules::{parse_rules_toml, EMBEDDED_RULES_TOML};

    #[test]
    fn a_form_without_changes_gives_the_same_rule() {
        let mut rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
        // Values that the form cannot show as they are.
        rules[0].tier = 3;
        rules[0].min_age_hours = 5;
        rules[0].process_check = vec!["a b.exe".into(), "c,d.exe".into()];
        rules[0].notes = " one\ntwo ".into();
        rules[0].targets.push(" spaces ".into());
        for rule in rules {
            let form = Form::of(&rule, &rule.exclude);
            assert_eq!(form.apply(&rule, &form), rule);
        }
    }

    #[test]
    fn only_the_changed_fields_change() {
        let base = Rule {
            service_hook: vec!["bits".into()],
            shared_files: true,
            enabled: false,
            ..empty_rule()
        };
        let before = Form::of(&base, &[]);
        let form = Form {
            name: "  Old logs ".into(),
            targets: "\"C:\\Logs\"\r\n\r\n D:\\More \r\n".into(),
            keep: "C:\\Logs\\keep".into(),
            age: AGES.len(),
            hours: " 36 ".into(),
            programs: "a.exe; b.exe,".into(),
            ..before.clone()
        };
        let expected = Rule {
            name: "Old logs".into(),
            targets: vec![r"C:\Logs".into(), r"D:\More".into()],
            exclude: vec![r"C:\Logs\keep".into()],
            min_age_hours: 36,
            process_check: vec!["a.exe".into(), "b.exe".into()],
            ..base.clone()
        };
        assert_eq!(form.apply(&base, &before), expected);
        let wrong = Form {
            hours: "soon".into(),
            ..form
        };
        assert_eq!(wrong.min_age_hours(), u32::MAX);
    }

    #[test]
    fn each_question_has_its_own_ids_and_a_plain_text() {
        let parts: Vec<Part> = [Part::Folders]
            .into_iter()
            .chain(SIMPLE)
            .chain(ADVANCED)
            .collect();
        let mut ids: Vec<usize> = parts.iter().flat_map(|p| p.ids()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), parts.len() * 4);
        for part in parts {
            assert_eq!(Part::of_control(part.control()), Some(part));
            let (question, help) = part.texts();
            let text = format!("{question} {help}").to_lowercase();
            for word in ["tier", "resolver", "glob", "toml"] {
                assert!(!text.contains(word), "{part:?}: {word}");
            }
        }
    }
}
