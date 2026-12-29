//! The Disk Map: a treemap of one folder. It only shows and opens folders. It has no function that
//! changes a file.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, PAINTSTRUCT};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_DOWN, VK_END,
    VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetParent, KillTimer, LoadCursorW, RegisterClassExW, SetCursor,
    SetTimer, CS_DBLCLKS, DLGC_WANTARROWS, DLGC_WANTMESSAGE, HTCLIENT, IDC_ARROW, IDC_HAND, MSG,
    WM_CONTEXTMENU, WM_ERASEBKGND, WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR,
    WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONUP, WNDCLASSEXW,
};

use super::access::{self, AccessTile, MapAccess};
use super::custom_draw::{focus_frame, icon, redraw, redraw_now, shows_focus};
use super::frames::{FrameClock, WM_FRAME};
use super::gfx::{faded, Align, Painter, Rect, Scale};
use super::summary::ease;
use super::theme::{animations_enabled, Palette};
use super::tree::{file_count, group_digits};
use super::treemap::{neighbor, readable_count, squarify, Direction};
use super::win::{instance, set_text, to_wide, window_dpi};
use super::{get_state, UiRow, WindowState};
use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::disk_map::{DiskMap, LiveMap, MapNode};
use crate::core::engine::format_bytes;
use crate::core::fs_win32::exclude_covers;
use crate::core::last_scan::plain_time;
use crate::core::system::UserState;

pub const MAP_CLASS: &str = "WgdDiskMap";
const TIMER_LIVE: usize = 1;
const MOTION: Duration = Duration::from_millis(220);
const LIVE_INTERVAL_MS: u32 = 400;

const CRUMB_HEIGHT: f32 = 32.0;
const LEGEND_HEIGHT: f32 = 30.0;
const TITLE_HEIGHT: f32 = 24.0;
/// Enough for a short name and a click.
const MIN_TILE_AREA: f32 = 46.0 * 26.0;
const MAX_INNER_TILES: usize = 24;

/// One level down from the measured folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Child(usize),
    /// The children from this index on, which are too small for the level above.
    Smaller(usize),
}

#[derive(Debug)]
struct Target {
    norm: String,
    /// Without the targets that follow it and are inside it.
    bytes: u64,
    review: bool,
    /// The rule cleans only files above a minimum age.
    old_files_only: bool,
}

/// Targets of the last scan, to show which part of a folder the rules can clean.
#[derive(Debug, Default)]
pub struct CleanIndex {
    /// Sorted. A target inside another one is only listed if it is safer than the outer one.
    targets: Vec<Target>,
    excludes: Vec<String>,
}

/// The part of a folder that rules can clean.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Share {
    pub safe: u64,
    pub review: u64,
    /// The rules can clean all of it.
    pub whole: bool,
    /// The folder is inside a target, but its rule cleans only old files.
    pub old_files_only: bool,
}

impl CleanIndex {
    pub fn of(rows: &[UiRow]) -> Self {
        let items = || {
            let rows = rows.iter().filter(|r| !r.read_only);
            rows.filter_map(|r| r.scan_item.as_ref())
        };
        let targets = items().flat_map(|item| {
            let paths = item.paths.iter().zip(&item.path_bytes);
            paths.map(|(path, &bytes)| Target {
                norm: normalize_for_match(path),
                bytes,
                review: item.tier > 1,
                old_files_only: item.min_age_hours > 0,
            })
        });
        let excludes = items().flat_map(|i| i.excludes.iter().cloned()).collect();
        Self::new(targets.collect(), excludes)
    }

    fn new(mut all: Vec<Target>, excludes: Vec<String>) -> Self {
        // The separator sorts first, so that all paths inside a folder follow it directly.
        all.sort_by(|a, b| {
            let order = a.norm.split('\\').cmp(b.norm.split('\\'));
            order.then(a.review.cmp(&b.review))
        });
        let mut targets: Vec<Target> = Vec::with_capacity(all.len());
        let mut outer = 0;
        for target in all {
            let inside = |t: &Target| is_inside(&target.norm, &t.norm);
            if targets.last().is_some_and(|t| !t.review && inside(t)) {
                continue;
            }
            match targets.get_mut(outer) {
                Some(parent) if inside(parent) => {
                    if !parent.review || target.review {
                        continue;
                    }
                    parent.bytes = parent.bytes.saturating_sub(target.bytes);
                }
                _ => outer = targets.len(),
            }
            targets.push(target);
        }
        Self { targets, excludes }
    }

    /// `complete` is false if wgd could not read all of the folder.
    fn share(&self, norm: &str, bytes: u64, complete: bool) -> Share {
        let mut share = Share::default();
        let mut is_target = false;
        let mut above = self.targets.iter().filter(|t| is_inside(norm, &t.norm));
        // The last one is the safest, as in `new`.
        if let Some(target) = above.next_back() {
            if self.excludes.iter().any(|ex| exclude_covers(ex, norm)) {
                return share;
            }
            if target.norm != norm {
                share.old_files_only = target.old_files_only;
                if !target.old_files_only {
                    share.whole = true;
                    *(if target.review {
                        &mut share.review
                    } else {
                        &mut share.safe
                    }) = bytes;
                }
                return share;
            }
            is_target = true;
        }
        for target in self.targets.iter().filter(|t| is_inside(&t.norm, norm)) {
            *(if target.review {
                &mut share.review
            } else {
                &mut share.safe
            }) += target.bytes;
        }
        share.safe = share.safe.min(bytes);
        share.review = share.review.min(bytes - share.safe);
        // The folder can change a little between the scan and the measurement.
        share.whole =
            (complete || is_target) && share.total() > 0 && share.total() >= bytes - bytes / 50;
        share
    }
}

impl Share {
    fn total(&self) -> u64 {
        self.safe.saturating_add(self.review)
    }

    fn words(&self) -> String {
        match (self.whole, self.total()) {
            (true, _) if self.review > self.safe => ", rules can clean it after a review".into(),
            (true, _) => ", safe to clean".into(),
            (false, 0) if self.old_files_only => ", rules clean only its old files".into(),
            (false, 0) => String::new(),
            (false, bytes) => format!(", rules can clean {} inside", format_bytes(bytes)),
        }
    }
}

fn is_inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\') || folder.ends_with('\\'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileKind {
    Folder,
    File,
    /// All entries that are too small for an own tile.
    Smaller,
}

#[derive(Debug, Clone)]
pub struct Tile {
    pub kind: TileKind,
    pub name: String,
    pub path: Option<PathBuf>,
    pub bytes: u64,
    pub files: u64,
    pub at_least: bool,
    pub protected: bool,
    pub share: Share,
    pub step: Option<Step>,
    pub rect: Rect,
    /// Start of the current motion.
    from: Rect,
    /// Preview of the level below.
    inner: Vec<InnerTile>,
}

#[derive(Debug, Clone)]
struct InnerTile {
    name: String,
    /// Parts of the area around it, from 0 to 1.
    part: Rect,
    bytes: u64,
    share: Share,
    /// Only for large parts.
    inner: Vec<InnerTile>,
}

impl Tile {
    pub fn size_label(&self) -> String {
        size_label(self.bytes, self.at_least)
    }

    /// A rule can still clean the content of a protected folder.
    fn shows_protection(&self) -> bool {
        self.protected && !self.share.whole
    }

    /// Text for the line below the map and for screen readers.
    pub fn details(&self) -> String {
        let mut out = format!("{}, {}", self.name, self.size_label());
        if self.kind == TileKind::Folder && self.files > 0 {
            out.push_str(&format!(", {}", file_count(self.files)));
        }
        out.push_str(&self.share.words());
        if self.shows_protection() {
            out.push_str(", protected");
        }
        out
    }
}

fn size_label(bytes: u64, at_least: bool) -> String {
    if at_least {
        format!("at least {}", format_bytes(bytes))
    } else {
        format_bytes(bytes)
    }
}

/// Everything on the screen for one folder.
#[derive(Default)]
struct Level {
    tiles: Vec<Tile>,
    bytes: u64,
    files: u64,
    at_least: bool,
    /// Path parts with the number of steps that lead to each of them.
    crumbs: Vec<(String, usize)>,
}

/// Follows `steps`. Returns the folder, its path, and the index of its first shown child.
fn resolve<'a>(root: &'a MapNode, path: &Path, steps: &[Step]) -> (&'a MapNode, PathBuf, usize) {
    let (mut node, mut path, mut first) = (root, path.to_path_buf(), 0);
    for step in steps {
        match *step {
            Step::Child(index) => {
                let Some(child) = node.children.get(index) else {
                    break;
                };
                node = child;
                path.push(&child.name);
                first = 0;
            }
            Step::Smaller(index) => first = index,
        }
    }
    (node, path, first)
}

struct LevelInput<'a> {
    root: &'a MapNode,
    path: &'a Path,
    steps: &'a [Step],
    clean: &'a CleanIndex,
    blocklist: &'a HardBlocklist,
    area: Rect,
    scale: Scale,
}

fn build_level(input: &LevelInput) -> Level {
    let (node, path, first) = resolve(input.root, input.path, input.steps);
    let children = &node.children[first.min(node.children.len())..];
    let bytes = if first == 0 {
        node.bytes
    } else {
        children.iter().map(|c| c.bytes).sum::<u64>() + node.rest.bytes
    };
    let min_area = MIN_TILE_AREA * input.scale.0 * input.scale.0;
    let area_px = input.area.w * input.area.h;
    let sizes: Vec<u64> = children.iter().map(|c| c.bytes).collect();
    let mut shown = readable_count(&sizes, bytes, area_px, min_area);
    if shown == 0 {
        // Many files of the same small size: show the first ones, or the level would have no end.
        shown = sizes.len().min((area_px / min_area / 2.0) as usize);
    }
    let hidden = &children[shown..];
    let hidden_count = hidden.len() as u64 + node.rest.count;
    let hidden_bytes = hidden.iter().map(|c| c.bytes).sum::<u64>() + node.rest.bytes;

    let mut weights: Vec<f64> = sizes[..shown].iter().map(|&s| s as f64).collect();
    if hidden_count > 0 {
        // The group stays large enough for a click, also if its real area is smaller.
        let minimum = bytes as f64 * f64::from(min_area / area_px.max(1.0));
        weights.push((hidden_bytes as f64).max(minimum));
    }
    let rects = squarify(&weights, input.area);

    let mut tiles: Vec<Tile> = Vec::with_capacity(rects.len());
    for (offset, (child, rect)) in children[..shown].iter().zip(&rects).enumerate() {
        let child_path = path.join(&child.name);
        let share = input.clean.share(
            &normalize_for_match(&child_path),
            child.bytes,
            !child.at_least,
        );
        let protected = input
            .blocklist
            .is_blocked_for_recursive_delete(&child_path)
            .is_some();
        tiles.push(Tile {
            kind: if child.is_dir {
                TileKind::Folder
            } else {
                TileKind::File
            },
            name: child.name.clone(),
            inner: preview(child, &child_path, inner_area(*rect, input.scale), 2, input),
            path: Some(child_path),
            bytes: child.bytes,
            files: child.files,
            at_least: child.at_least,
            protected,
            share,
            step: (!child.children.is_empty()).then_some(Step::Child(first + offset)),
            rect: *rect,
            from: *rect,
        });
    }
    if hidden_count > 0 {
        let rect = rects[shown];
        tiles.push(Tile {
            kind: TileKind::Smaller,
            name: format!(
                "{} smaller {}",
                group_digits(hidden_count),
                if hidden_count == 1 { "item" } else { "items" }
            ),
            path: None,
            bytes: hidden_bytes,
            files: 0,
            at_least: false,
            protected: false,
            share: Share::default(),
            step: (!hidden.is_empty() && shown > 0).then_some(Step::Smaller(first + shown)),
            rect,
            from: rect,
            inner: Vec::new(),
        });
    }

    let mut crumbs = vec![(input.path.display().to_string(), 0)];
    let mut current = input.root;
    for (index, step) in input.steps.iter().enumerate() {
        match *step {
            Step::Child(child) => {
                let Some(child) = current.children.get(child) else {
                    break;
                };
                current = child;
                crumbs.push((child.name.clone(), index + 1));
            }
            Step::Smaller(_) => crumbs.push(("Smaller items".to_string(), index + 1)),
        }
    }
    Level {
        tiles,
        bytes,
        files: node.files,
        at_least: node.at_least,
        crumbs,
    }
}

/// Area of a tile below its title.
fn inner_area(rect: Rect, scale: Scale) -> Rect {
    let margin = scale.px(5.0);
    Rect::new(
        rect.x + margin,
        rect.y + scale.px(TITLE_HEIGHT),
        rect.w - 2.0 * margin,
        rect.h - scale.px(TITLE_HEIGHT) - margin - scale.px(6.0),
    )
}

/// Area of a part of a preview below its name.
fn nested_area(cell: Rect, scale: Scale) -> Rect {
    let margin = scale.px(4.0);
    Rect::new(
        cell.x + margin,
        cell.y + scale.px(20.0),
        cell.w - 2.0 * margin,
        cell.h - scale.px(20.0) - 2.0 * margin,
    )
}

fn preview(
    node: &MapNode,
    path: &Path,
    area: Rect,
    levels: usize,
    input: &LevelInput,
) -> Vec<InnerTile> {
    let scale = input.scale;
    // The title of a narrower tile needs a second line for the size.
    if levels == 0
        || area.w < scale.px(120.0)
        || area.h < scale.px(36.0)
        || node.children.is_empty()
    {
        return Vec::new();
    }
    let sizes: Vec<u64> = node.children.iter().map(|c| c.bytes).collect();
    let min_area = scale.0 * scale.0 * 120.0;
    let shown = readable_count(&sizes, node.bytes, area.w * area.h, min_area).min(MAX_INNER_TILES);
    let mut weights: Vec<f64> = sizes[..shown].iter().map(|&s| s as f64).collect();
    let rest = node.bytes.saturating_sub(sizes[..shown].iter().sum());
    weights.push(rest as f64);
    let rects = squarify(&weights, Rect::new(0.0, 0.0, area.w, area.h));
    // The rest stays an empty area.
    node.children[..shown]
        .iter()
        .zip(rects)
        .map(|(child, r)| {
            let path = path.join(&child.name);
            InnerTile {
                name: child.name.clone(),
                part: Rect::new(r.x / area.w, r.y / area.h, r.w / area.w, r.h / area.h),
                bytes: child.bytes,
                share: input
                    .clean
                    .share(&normalize_for_match(&path), child.bytes, !child.at_least),
                inner: preview(child, &path, nested_area(r, scale), levels - 1, input),
            }
        })
        .collect()
}

pub struct DiskMapView {
    hwnd: Cell<HWND>,
    map: RefCell<Option<Rc<DiskMap>>>,
    live: RefCell<Option<(PathBuf, Arc<LiveMap>)>>,
    steps: RefCell<Vec<Step>>,
    level: RefCell<Level>,
    selected: Cell<usize>,
    hover: Cell<Option<usize>>,
    /// Clickable path parts of the last painted picture.
    crumb_rects: RefCell<Vec<(Rect, usize)>>,
    motion: Cell<Option<Instant>>,
    frames: FrameClock,
    access: Arc<MapAccess>,
}

pub unsafe fn register_class() {
    let class = to_wide(MAP_CLASS);
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.style = CS_DBLCLKS;
    wc.lpfnWndProc = Some(map_proc);
    wc.hInstance = instance();
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = class.as_ptr();
    RegisterClassExW(&wc);
}

unsafe extern "system" fn map_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    get_state(GetParent(hwnd))
        .and_then(|state| state.map.handle(&state, hwnd, msg, wparam, lparam))
        .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
}

fn point(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam & 0xFFFF) as u16 as i16;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16;
    (f32::from(x), f32::from(y))
}

impl DiskMapView {
    pub fn new() -> Self {
        Self {
            hwnd: Cell::new(null_mut()),
            map: RefCell::default(),
            live: RefCell::default(),
            steps: RefCell::default(),
            level: RefCell::default(),
            selected: Cell::new(0),
            hover: Cell::new(None),
            crumb_rects: RefCell::default(),
            motion: Cell::new(None),
            frames: FrameClock::default(),
            access: Arc::default(),
        }
    }

    pub fn set_window(&self, hwnd: HWND) {
        self.hwnd.set(hwnd);
        self.access.set_window(hwnd);
    }

    pub fn can_go_up(&self) -> bool {
        !self.steps.borrow().is_empty()
    }

    /// Shows the growing sizes of a running measurement.
    pub unsafe fn start_live(&self, state: &WindowState, root: PathBuf, live: Arc<LiveMap>) {
        self.map.replace(None);
        self.steps.borrow_mut().clear();
        self.live.replace(Some((root, live)));
        self.selected.set(0);
        self.level.replace(Level::default());
        self.rebuild(state);
        SetTimer(self.hwnd.get(), TIMER_LIVE, LIVE_INTERVAL_MS, None);
    }

    /// Shows the last map until the new measurement ends.
    pub unsafe fn show_saved(&self, state: &WindowState, map: DiskMap) {
        KillTimer(self.hwnd.get(), TIMER_LIVE);
        self.live.replace(None);
        self.map.replace(Some(Rc::new(map)));
        self.rebuild(state);
        state.sync_map_buttons();
    }

    /// Time of the map if it is not from this measurement.
    pub fn saved_at(&self) -> Option<String> {
        self.map.borrow().as_ref()?.saved_at.clone()
    }

    /// The user can already be some levels down in the saved map. The new one has another order.
    fn keep_level(&self, new: &MapNode) {
        let old = self.map.borrow();
        let mut steps = self.steps.borrow_mut();
        let (mut from, mut to) = match old.as_ref() {
            Some(old) => (&old.root, new),
            None => return steps.clear(),
        };
        let mut kept = Vec::new();
        for step in steps.iter() {
            let Step::Child(index) = *step else {
                break;
            };
            let Some(child) = from.children.get(index) else {
                break;
            };
            let Some(place) = to.children.iter().position(|c| c.name == child.name) else {
                break;
            };
            if to.children[place].children.is_empty() {
                break;
            }
            kept.push(Step::Child(place));
            (from, to) = (child, &to.children[place]);
        }
        *steps = kept;
    }

    pub unsafe fn finish(&self, state: &WindowState, map: Option<DiskMap>) {
        KillTimer(self.hwnd.get(), TIMER_LIVE);
        self.live.replace(None);
        if let Some(map) = map {
            self.keep_level(&map.root);
            self.map.replace(Some(Rc::new(map)));
        }
        self.rebuild_with_motion(state);
        state.sync_map_buttons();
    }

    fn content_area(&self) -> Option<(Rect, Scale)> {
        let hwnd = self.hwnd.get();
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetClientRect(hwnd, &mut rc);
        }
        let scale = Scale::of(unsafe { window_dpi(hwnd) });
        let top = scale.px(CRUMB_HEIGHT);
        let height = rc.bottom as f32 - top - scale.px(LEGEND_HEIGHT);
        (rc.right > 0 && height > 0.0)
            .then(|| (Rect::new(0.0, top, rc.right as f32, height), scale))
    }

    /// Calculates the tiles again, for example after a new size or a new scan.
    pub unsafe fn rebuild(&self, state: &WindowState) {
        let Some((area, scale)) = self.content_area() else {
            return;
        };
        // Sizes that still grow would give wrong parts.
        let clean = if self.live.borrow().is_some() {
            CleanIndex::default()
        } else {
            CleanIndex::of(&state.rows.borrow())
        };
        let steps = self.steps.borrow();
        let build = |root: &MapNode, path: &Path| {
            build_level(&LevelInput {
                root,
                path,
                steps: &steps,
                clean: &clean,
                blocklist: state.blocklist(),
                area,
                scale,
            })
        };
        let level = if let Some((path, live)) = self.live.borrow().as_ref() {
            build(&live.snapshot(), path)
        } else if let Some(map) = self.map.borrow().as_ref() {
            build(&map.root, &map.path)
        } else {
            Level::default()
        };
        drop(steps);
        if self.selected.get() >= level.tiles.len() {
            self.selected.set(0);
        }
        self.hover.set(None);
        self.level.replace(level);
        self.publish();
        redraw(self.hwnd.get());
    }

    /// Tiles with the same name move from their old place to the new one.
    unsafe fn rebuild_with_motion(&self, state: &WindowState) {
        let old: Vec<(String, Rect)> = {
            let level = self.level.borrow();
            let tiles = level.tiles.iter();
            tiles.map(|t| (t.name.clone(), t.rect)).collect()
        };
        self.rebuild(state);
        for tile in &mut self.level.borrow_mut().tiles {
            let before = old.iter().find(|(name, _)| *name == tile.name);
            tile.from = before.map_or(tile.rect, |(_, rect)| *rect);
        }
        self.start_motion();
    }

    unsafe fn start_motion(&self) {
        if animations_enabled() {
            self.motion.set(Some(Instant::now()));
            self.frames.start(self.hwnd.get());
        }
        redraw(self.hwnd.get());
    }

    /// Updates the text and the tiles for screen readers.
    unsafe fn publish(&self) {
        let level = self.level.borrow();
        let title = match level.crumbs.last() {
            Some((name, _)) => format!(
                "Disk Map of {name}, {}",
                size_label(level.bytes, level.at_least)
            ),
            None => "Disk Map, no folder measured".to_string(),
        };
        set_text(self.hwnd.get(), &title);
        let tiles = level.tiles.iter().map(|t| AccessTile {
            name: t.details(),
            rect: t.rect,
            can_open: t.step.is_some(),
        });
        self.access.update(title, tiles.collect());
    }

    unsafe fn select(&self, index: usize) {
        if index >= self.level.borrow().tiles.len() {
            return;
        }
        self.selected.set(index);
        self.access.select(index, GetFocus() == self.hwnd.get());
        redraw(self.hwnd.get());
    }

    /// Opens a folder tile: its area grows until it fills the map.
    pub unsafe fn open(&self, state: &WindowState, index: usize) {
        let target = {
            let level = self.level.borrow();
            level.tiles.get(index).map(|t| (t.step, t.rect))
        };
        let Some((Some(step), start)) = target else {
            return;
        };
        // Live sizes have only one level.
        if self.live.borrow().is_some() {
            return;
        }
        self.steps.borrow_mut().push(step);
        self.selected.set(0);
        self.rebuild(state);
        if let Some((area, _)) = self.content_area() {
            for tile in &mut self.level.borrow_mut().tiles {
                tile.from = map_rect(tile.rect, area, start);
            }
        }
        self.start_motion();
        self.select(0);
        state.sync_map_buttons();
    }

    /// Opens the folder that holds `path` and selects its box. Returns `false` if the map does not
    /// have it.
    pub unsafe fn show_path(&self, state: &WindowState, path: &Path) -> bool {
        let steps = {
            let map = self.map.borrow();
            let Some(map) = map.as_ref() else {
                return false;
            };
            let Ok(rest) = path.strip_prefix(&map.path) else {
                return false;
            };
            let mut node = &map.root;
            let mut steps = Vec::new();
            for part in rest.components() {
                let name = part.as_os_str().to_string_lossy().to_lowercase();
                let mut children = node.children.iter();
                let Some(index) = children.position(|c| c.name.to_lowercase() == name) else {
                    break;
                };
                node = &node.children[index];
                if node.children.is_empty() {
                    break;
                }
                steps.push(Step::Child(index));
            }
            steps
        };
        self.steps.replace(steps);
        self.selected.set(0);
        self.rebuild(state);
        let index = {
            let level = self.level.borrow();
            let mut tiles = level.tiles.iter();
            tiles.position(|t| t.path.as_deref() == Some(path))
        };
        self.select(index.unwrap_or(0));
        state.sync_map_buttons();
        SetFocus(self.hwnd.get());
        true
    }

    pub unsafe fn go_up(&self, state: &WindowState) {
        let depth = self.steps.borrow().len();
        if depth > 0 {
            self.go_to(state, depth - 1);
        }
    }

    /// Goes up to a level: the area of the closed folder shrinks to its place.
    unsafe fn go_to(&self, state: &WindowState, depth: usize) {
        let closed = {
            let mut steps = self.steps.borrow_mut();
            if depth >= steps.len() {
                return;
            }
            let closed = steps[depth];
            steps.truncate(depth);
            closed
        };
        self.rebuild(state);
        let index = {
            let level = self.level.borrow();
            level.tiles.iter().position(|t| t.step == Some(closed))
        };
        if let (Some(index), Some((area, _))) = (index, self.content_area()) {
            let mut level = self.level.borrow_mut();
            let place = level.tiles[index].rect;
            for tile in &mut level.tiles {
                tile.from = map_rect(tile.rect, place, area);
            }
        }
        self.start_motion();
        self.select(index.unwrap_or(0));
        state.sync_map_buttons();
    }

    fn tile_at(&self, x: f32, y: f32) -> Option<usize> {
        let level = self.level.borrow();
        level.tiles.iter().position(|t| t.rect.contains(x, y))
    }

    fn crumb_at(&self, x: f32, y: f32) -> Option<usize> {
        let crumbs = self.crumb_rects.borrow();
        let hit = crumbs.iter().find(|(rect, _)| rect.contains(x, y));
        hit.map(|(_, depth)| *depth)
    }

    unsafe fn handle(
        &self,
        state: &WindowState,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => return Some(1),
            WM_PAINT => {
                let mut paint: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut paint);
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let surface = state.theme.palette().surface;
                state
                    .gfx
                    .paint(hdc, &rc, Some(surface), surface, &|p| self.draw(state, p));
                EndPaint(hwnd, &paint);
            }
            WM_SIZE => self.rebuild(state),
            WM_FRAME => self.frames.tick(|_| {
                let moving = self.motion.get().is_some_and(|m| m.elapsed() < MOTION);
                if !moving {
                    self.motion.set(None);
                }
                redraw_now(hwnd);
                moving
            }),
            WM_TIMER if wparam == TIMER_LIVE => self.rebuild_with_motion(state),
            WM_GETDLGCODE => {
                let mut code = DLGC_WANTARROWS;
                if lparam != 0 {
                    let key = (*(lparam as *const MSG)).wParam as u16;
                    if matches!(key, VK_RETURN | VK_BACK | VK_SPACE) {
                        code |= DLGC_WANTMESSAGE;
                    }
                }
                return Some(code as LRESULT);
            }
            WM_KEYDOWN => return self.on_key(state, wparam as u16),
            WM_SYSKEYDOWN if wparam as u16 == VK_UP => self.go_up(state),
            WM_SETFOCUS => {
                self.access.select(self.selected.get(), true);
                redraw(hwnd);
            }
            WM_KILLFOCUS => redraw(hwnd),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                SetFocus(hwnd);
                let (x, y) = point(lparam);
                if let Some(index) = self.tile_at(x, y) {
                    self.select(index);
                }
            }
            WM_LBUTTONUP => {
                let (x, y) = point(lparam);
                if let Some(depth) = self.crumb_at(x, y) {
                    self.go_to(state, depth);
                } else if self.tile_at(x, y) == Some(self.selected.get()) {
                    self.open(state, self.selected.get());
                }
            }
            WM_XBUTTONUP if (wparam >> 16) & 0xFFFF == 1 => self.go_up(state),
            WM_CONTEXTMENU => self.on_context_menu(state, lparam),
            WM_MOUSEMOVE => {
                let (x, y) = point(lparam);
                let hover = self.tile_at(x, y);
                if hover != self.hover.replace(hover) {
                    redraw(hwnd);
                }
                let mut track: TRACKMOUSEEVENT = std::mem::zeroed();
                track.cbSize = size_of::<TRACKMOUSEEVENT>() as u32;
                track.dwFlags = TME_LEAVE;
                track.hwndTrack = hwnd;
                TrackMouseEvent(&mut track);
            }
            WM_MOUSELEAVE => {
                self.hover.set(None);
                redraw(hwnd);
            }
            WM_SETCURSOR if lparam as u32 & 0xFFFF == HTCLIENT => {
                let mut at = POINT { x: 0, y: 0 };
                super::win::cursor_in(hwnd, &mut at);
                let (x, y) = (at.x as f32, at.y as f32);
                let opens = self
                    .tile_at(x, y)
                    .is_some_and(|i| self.level.borrow().tiles[i].step.is_some());
                let hand = opens || self.crumb_at(x, y).is_some();
                let shape = if hand { IDC_HAND } else { IDC_ARROW };
                SetCursor(LoadCursorW(null_mut(), shape));
                return Some(1);
            }
            WM_GETOBJECT => return access::object(&self.access, hwnd, wparam, lparam),
            access::WM_ACCESS_SELECT => self.select(wparam),
            access::WM_ACCESS_OPEN => self.open(state, wparam),
            _ => return None,
        }
        Some(0)
    }

    unsafe fn on_key(&self, state: &WindowState, key: u16) -> Option<LRESULT> {
        let direction = match key {
            VK_LEFT => Direction::Left,
            VK_RIGHT => Direction::Right,
            VK_UP => Direction::Up,
            VK_DOWN => Direction::Down,
            VK_HOME => {
                self.select(0);
                return Some(0);
            }
            VK_END => {
                let count = self.level.borrow().tiles.len();
                self.select(count.saturating_sub(1));
                return Some(0);
            }
            VK_RETURN | VK_SPACE => {
                self.open(state, self.selected.get());
                return Some(0);
            }
            VK_BACK => {
                self.go_up(state);
                return Some(0);
            }
            _ => return None,
        };
        let rects: Vec<Rect> = self.level.borrow().tiles.iter().map(|t| t.rect).collect();
        if let Some(index) = neighbor(&rects, self.selected.get(), direction) {
            self.select(index);
        }
        Some(0)
    }

    unsafe fn on_context_menu(&self, state: &WindowState, lparam: LPARAM) {
        let (path, is_dir, rect, can_open) = {
            let level = self.level.borrow();
            let Some(tile) = level.tiles.get(self.selected.get()) else {
                return;
            };
            let Some(path) = tile.path.clone() else {
                return;
            };
            let is_dir = tile.kind == TileKind::Folder;
            (path, is_dir, tile.rect, tile.step.is_some())
        };
        // The keyboard sends -1. The menu then opens on the selected tile.
        let at = if lparam == -1 {
            let mut at = POINT {
                x: (rect.x + rect.w / 2.0) as i32,
                y: (rect.y + rect.h / 2.0) as i32,
            };
            ClientToScreen(self.hwnd.get(), &mut at);
            at
        } else {
            let (x, y) = point(lparam);
            POINT {
                x: x as i32,
                y: y as i32,
            }
        };
        let index = self.selected.get();
        if state.show_map_menu(&path, is_dir, can_open, at) {
            // The menu pumps messages, so the level can be another one now.
            let same = self
                .level
                .borrow()
                .tiles
                .get(index)
                .and_then(|t| t.path.clone());
            if same.as_deref() == Some(path.as_path()) {
                self.open(state, index);
            }
        }
    }

    unsafe fn draw(&self, state: &WindowState, p: &Painter) {
        let Some((area, scale)) = self.content_area() else {
            return;
        };
        let hwnd = self.hwnd.get();
        let palette = state.theme.palette();
        let level = self.level.borrow();
        let view = MapPainter {
            p,
            scale,
            palette: &palette,
            high_contrast: state.theme.is_high_contrast(),
        };
        self.draw_crumbs(&view, &level, area);
        if level.tiles.is_empty() {
            let text = if self.live.borrow().is_some() {
                "Measuring..."
            } else if self.map.borrow().is_some() {
                "This folder has no files that wgd can read."
            } else {
                "Choose a drive or folder above, then select Measure. wgd only reads the folders."
            };
            let size = Rect::new(0.0, area.y, area.w, area.h);
            p.text(text, size, scale.body(), Align::Center, palette.muted);
            return;
        }

        let live = self.live.borrow().is_some();
        let t = self.motion.get().map_or(1.0, |start| {
            ease((start.elapsed().as_secs_f32() / MOTION.as_secs_f32()).min(1.0))
        });
        p.clipped(area, || {
            for (index, tile) in level.tiles.iter().enumerate() {
                let hue = match tile.kind {
                    TileKind::Smaller => 3,
                    _ => index % 3,
                };
                view.tile(tile, hue, tile.from.lerp(&tile.rect, t), live || t >= 1.0);
            }
            if t < 1.0 {
                return;
            }
            let gap = scale.px(1.0);
            if let Some(tile) = self.hover.get().and_then(|i| level.tiles.get(i)) {
                let rect = tile.rect.snapped().inset(gap, gap);
                p.stroke_round(rect, scale.px(2.0), scale.px(1.0), palette.text);
            }
            if let Some(tile) = level.tiles.get(self.selected.get()) {
                let rect = tile.rect.snapped().inset(gap, gap);
                if shows_focus(hwnd) {
                    focus_frame(p, rect, scale.px(2.0), &palette, scale);
                }
            }
        });
        self.draw_legend(&view, &level, area, state);
    }

    fn draw_crumbs(&self, v: &MapPainter, level: &Level, area: Rect) {
        let mut rects = self.crumb_rects.borrow_mut();
        rects.clear();
        let height = v.scale.px(CRUMB_HEIGHT);
        let total = if level.crumbs.is_empty() {
            String::new()
        } else {
            let size = size_label(level.bytes, level.at_least);
            if level.files > 0 {
                format!("{size} in {}", file_count(level.files))
            } else {
                size
            }
        };
        let total = match self.saved_at() {
            Some(time) => {
                let when = plain_time(&time, &UserState::local_timestamp_iso());
                format!("{total}  ({when})")
            }
            None => total,
        };
        let figures = v.scale.figures(15.0, 400);
        let total_w = v.p.text_width(&total, figures);
        let total_rect = Rect::new(area.w - total_w, 0.0, total_w, height);
        v.p.text(&total, total_rect, figures, Align::Right, v.palette.text);

        let limit = area.w - total_w - v.scale.px(16.0);
        let gap = v.scale.px(18.0);
        let last = level.crumbs.len().saturating_sub(1);
        let font = |index: usize| {
            if index == last {
                v.scale.strong()
            } else {
                v.scale.body()
            }
        };
        let widths: Vec<f32> = level
            .crumbs
            .iter()
            .enumerate()
            .map(|(i, (name, _))| v.p.text_width(name, font(i)) + gap)
            .collect();
        // The end of a long path is more important than its start.
        let mut first = 0;
        while first < last && widths[first..].iter().sum::<f32>() > limit {
            first += 1;
        }
        let mut x = 0.0;
        for index in first..level.crumbs.len() {
            let (name, depth) = &level.crumbs[index];
            let width = (widths[index] - gap).min((limit - x).max(0.0));
            let rect = Rect::new(x, 0.0, width, height);
            let color = if index == last {
                v.palette.text
            } else {
                v.palette.muted
            };
            v.p.text(name, rect, font(index), Align::Left, color);
            x += width;
            if index < last {
                rects.push((rect, *depth));
                let cell = Rect::new(x, 0.0, gap, height);
                let arrow = icon::CHEVRON_RIGHT.to_string();
                v.p.text(
                    &arrow,
                    cell,
                    v.scale.icon(8.0),
                    Align::Center,
                    v.palette.muted,
                );
                x += gap;
            }
        }
    }

    fn draw_legend(&self, v: &MapPainter, level: &Level, area: Rect, state: &WindowState) {
        let top = area.bottom();
        let height = v.scale.px(LEGEND_HEIGHT);
        let small = v.scale.small();
        let key = v.scale.px(12.0);
        let mut x = 0.0;
        let keys = [
            ("Safe to clean", v.palette.safe),
            ("Review first", v.palette.review),
            ("Protected", v.palette.folders[3][0]),
            ("Other folders", v.palette.folders[0][1]),
        ];
        for (index, (label, color)) in keys.into_iter().enumerate() {
            let square = Rect::new(x, top + ((height - key) / 2.0).round(), key, key);
            v.p.fill_rect(square, color);
            if index == 2 {
                v.protection(square);
            }
            if index == 3 {
                let half = Rect {
                    w: key / 2.0,
                    ..square
                };
                v.p.fill_rect(half, v.palette.folders[1][1]);
            }
            if v.high_contrast {
                v.p.stroke_round(square, 0.0, 1.0, v.palette.line);
            }
            let text = Rect::new(square.right() + v.scale.px(6.0), top, area.w, height);
            x = v.p.run(label, text, small, v.palette.muted) + v.scale.px(16.0);
        }
        let shown = self.hover.get().unwrap_or(self.selected.get());
        let details = if self.live.borrow().is_some() {
            "Still measuring. The sizes grow until the end.".to_string()
        } else if state.has_scan.get() {
            level.tiles.get(shown).map_or(String::new(), Tile::details)
        } else {
            let tile = level.tiles.get(shown).map_or(String::new(), Tile::details);
            format!("{tile}. Scan to mark what rules can clean")
        };
        let rest = Rect::new(x, top, area.w - x, height);
        v.p.text(&details, rest, small, Align::Right, v.palette.text);
    }
}

/// Moves `rect` from the coordinates of `from` to those of `to`.
fn map_rect(rect: Rect, from: Rect, to: Rect) -> Rect {
    let (sx, sy) = (to.w / from.w.max(1.0), to.h / from.h.max(1.0));
    Rect::new(
        to.x + (rect.x - from.x) * sx,
        to.y + (rect.y - from.y) * sy,
        rect.w * sx,
        rect.h * sy,
    )
}

#[derive(Clone, Copy)]
struct InnerLook {
    hue: usize,
    depth: usize,
    outer_fill: u32,
    with_text: bool,
}

struct MapPainter<'a> {
    p: &'a Painter<'a>,
    scale: Scale,
    palette: &'a Palette,
    high_contrast: bool,
}

impl MapPainter<'_> {
    fn protection(&self, rect: Rect) {
        let alpha = if self.high_contrast { 1.0 } else { 0.32 };
        let ink = faded(self.palette.text, alpha);
        self.p.hatch(rect, self.scale.px(7.0), 1.0, ink);
    }

    /// Background and text color of a tile, or of a part of its preview at `depth`.
    fn colors(&self, share: &Share, hue: usize, depth: usize) -> (u32, u32) {
        let palette = self.palette;
        match share.whole {
            true if share.review > share.safe => (palette.review, palette.on_review),
            true => (palette.safe, palette.on_safe),
            false => {
                let tones = palette.folders[hue];
                (tones[depth.min(tones.len() - 1)], palette.tile_text)
            }
        }
    }

    /// The part that rules can clean, as a strip at the bottom.
    fn strip(&self, share: &Share, bytes: u64, rect: Rect) {
        let height = self.scale.px(4.0);
        if share.whole || share.total() == 0 || rect.h < self.scale.px(24.0) {
            return;
        }
        let mut x = rect.x;
        for (part, color) in [
            (share.safe, self.palette.safe),
            (share.review, self.palette.review),
        ] {
            if part > 0 {
                let width = (part as f64 / bytes.max(1) as f64) as f32 * rect.w;
                let width = width.max(self.scale.px(2.0)).min(rect.right() - x);
                let strip = Rect::new(x, rect.bottom() - height, width, height);
                self.p.fill_rect(strip, color);
                x += width;
            }
        }
    }

    fn tile(&self, tile: &Tile, hue: usize, rect: Rect, with_text: bool) {
        let (p, scale, palette) = (self.p, self.scale, self.palette);
        let rect = rect.snapped().inset(scale.px(1.0), scale.px(1.0));
        if rect.w < 1.0 || rect.h < 1.0 {
            return;
        }
        // Content has a stronger color than the frame around it.
        let depth = usize::from(tile.inner.is_empty());
        let (fill, ink) = self.colors(&tile.share, hue, depth);
        p.fill_rect(rect, fill);
        if tile.shows_protection() {
            self.protection(rect);
        }
        if self.high_contrast {
            p.stroke_round(rect, 0.0, 1.0, palette.line);
        }
        let look = InnerLook {
            hue,
            depth: 1,
            outer_fill: fill,
            with_text,
        };
        self.inner_tiles(&tile.inner, inner_area(rect, scale), look);
        self.strip(&tile.share, tile.bytes, rect);
        if with_text {
            self.title(tile, rect, fill, ink);
        }
    }

    fn inner_tiles(&self, tiles: &[InnerTile], area: Rect, look: InnerLook) {
        for tile in tiles {
            let part = tile.part;
            let cell = Rect::new(
                area.x + part.x * area.w,
                area.y + part.y * area.h,
                part.w * area.w,
                part.h * area.h,
            );
            self.inner_tile(tile, cell, look);
        }
    }

    fn inner_tile(&self, inner: &InnerTile, cell: Rect, look: InnerLook) {
        let (p, scale, palette) = (self.p, self.scale, self.palette);
        let depth = look.depth + usize::from(inner.inner.is_empty());
        let (fill, ink) = self.colors(&inner.share, look.hue, depth);
        // The gap shows the outer tile, which can be hatched.
        let cell = cell.snapped();
        p.fill_rect(cell, look.outer_fill);
        let cell = cell.inset(scale.px(1.0), scale.px(1.0));
        p.fill_rect(cell, fill);
        if self.high_contrast {
            p.stroke_round(cell, 0.0, 1.0, palette.line);
        }
        let area = nested_area(cell, scale);
        let inside = InnerLook {
            depth: look.depth + 1,
            outer_fill: fill,
            ..look
        };
        self.inner_tiles(&inner.inner, area, inside);
        self.strip(&inner.share, inner.bytes, cell);
        if look.with_text && cell.w > scale.px(44.0) && cell.h > scale.px(18.0) {
            let label = Rect::new(
                cell.x + scale.px(5.0),
                cell.y + scale.px(1.0),
                cell.w - scale.px(8.0),
                scale.px(17.0),
            );
            let font = scale.figures(12.5, 400);
            let end = p.run(&inner.name, label, scale.figures(12.5, 600), ink);
            let size = format_bytes(inner.bytes);
            let start = end + scale.px(6.0);
            if start + p.text_width(&size, font) <= label.right() {
                let place = Rect::new(start, label.y, label.right() - start, label.h);
                p.text(&size, place, font, Align::Left, ink);
            }
        }
    }

    fn title(&self, tile: &Tile, rect: Rect, fill: u32, ink: u32) {
        let (p, scale) = (self.p, self.scale);
        let pad = scale.px(6.0);
        if rect.w < scale.px(34.0) || rect.h < scale.px(16.0) {
            return;
        }
        let name_font = scale.figures(14.0, 600);
        let size_font = scale.figures(14.0, 400);
        let line_h = scale.px(TITLE_HEIGHT - 4.0).min(rect.h);
        let mut x = rect.x + pad;
        let y = rect.y + scale.px(2.0).min(rect.h - line_h);
        let full = rect.w - 2.0 * pad;
        let lock_w = scale.px(16.0);
        let lock = tile.shows_protection() && full > scale.px(60.0);
        let size = tile.size_label();
        let short = format_bytes(tile.bytes);
        let mut name = tile.name.as_str();
        if tile.kind == TileKind::Smaller && p.text_width(name, name_font) > full {
            name = name.split(' ').next().unwrap_or(name);
        }
        let name_w = p.text_width(name, name_font) + if lock { lock_w } else { 0.0 };
        let gap = scale.px(8.0);
        // The full text is best, but a cut size would be a wrong number.
        let size = if name_w + gap + p.text_width(&size, size_font) <= full {
            Some(size)
        } else if p.text_width(&short, size_font) + gap + scale.px(30.0) <= full {
            Some(if tile.at_least {
                format!("{short}+")
            } else {
                short.clone()
            })
        } else {
            None
        };
        let size_w = size
            .as_ref()
            .map_or(0.0, |s| p.text_width(s, size_font) + gap);
        if tile.shows_protection() {
            let band = (name_w + size_w + 2.0 * pad).min(rect.w);
            p.fill_rect(
                Rect::new(rect.x, rect.y, band, line_h + scale.px(4.0)),
                fill,
            );
        }
        if lock {
            let cell = Rect::new(x, y, scale.px(12.0), line_h);
            p.text(
                &icon::LOCK.to_string(),
                cell,
                scale.icon(11.0),
                Align::Left,
                faded(ink, 0.8),
            );
            x += lock_w;
        }
        let name_max = full - size_w - if lock { lock_w } else { 0.0 };
        let end = p.run(name, Rect::new(x, y, name_max, line_h), name_font, ink);
        if let Some(size) = size {
            let place = Rect::new(end + gap, y, size_w, line_h);
            p.text(&size, place, size_font, Align::Left, ink);
        } else if rect.h > 2.0 * line_h && p.text_width(&short, size_font) <= full {
            let place = Rect::new(rect.x + pad, y + line_h, full, line_h);
            p.text(&short, place, size_font, Align::Left, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::context::UserContext;

    fn node(name: &str, bytes: u64, children: Vec<MapNode>) -> MapNode {
        MapNode {
            name: name.into(),
            is_dir: true,
            bytes,
            files: 1,
            children,
            ..Default::default()
        }
    }

    fn level(root: &MapNode, steps: &[Step], clean: &CleanIndex) -> Level {
        let ctx = UserContext::synthetic_for_test(Path::new(r"C:\fixture"));
        build_level(&LevelInput {
            root,
            path: Path::new(r"C:\fixture\profile"),
            steps,
            clean,
            blocklist: &HardBlocklist::from_context(&ctx),
            area: Rect::new(0.0, 32.0, 600.0, 400.0),
            scale: Scale(1.0),
        })
    }

    fn index(targets: &[(&str, u64, u8)]) -> CleanIndex {
        let targets = targets.iter().map(|&(norm, bytes, tier)| Target {
            norm: norm.into(),
            bytes,
            review: tier > 1,
            old_files_only: false,
        });
        CleanIndex::new(targets.collect(), vec![r"c:\a\keep".into()])
    }

    #[test]
    fn overlapping_targets_count_once_and_for_the_safer_rule() {
        let clean = index(&[
            (r"c:\a\safe\deep", 10, 2),
            (r"c:\a\safe", 30, 1),
            (r"c:\a", 100, 2),
            (r"c:\a", 100, 2),
            (r"c:\a-b", 7, 1),
            (r"c:\a\other", 20, 1),
        ]);
        let all = clean.share(r"c:", 1_000, true);
        assert_eq!((all.safe, all.review, all.whole), (57, 50, false));
        let a = clean.share(r"c:\a", 100, true);
        assert_eq!((a.safe, a.review, a.whole), (50, 50, true));
        assert_eq!(clean.share(r"c:\a\safe\deep", 10, true).safe, 10);
        assert_eq!(clean.share(r"c:\a\new", 5, true).review, 5);
        assert_eq!(clean.share(r"c:\a\keep\x", 5, true), Share::default());
        assert_eq!(clean.share(r"c:\b", 5, true), Share::default());
    }

    #[test]
    fn a_rule_for_old_files_does_not_claim_the_full_folder() {
        let mut clean = index(&[(r"c:\temp", 40, 1)]);
        clean.targets[0].old_files_only = true;
        let temp = clean.share(r"c:\temp", 100, true);
        assert_eq!((temp.safe, temp.whole), (40, false));
        // Unread parts could contain files that no rule covers.
        let parent = index(&[(r"c:\a\b", 9, 1)]);
        assert!(!parent.share(r"c:\a", 9, false).whole);
        assert!(parent.share(r"c:\a\b", 9, false).whole);
        let inside = clean.share(r"c:\temp\new", 60, true);
        assert_eq!((inside.total(), inside.whole), (0, false));
        assert_eq!(inside.words(), ", rules clean only its old files");
    }

    fn sample() -> MapNode {
        let small = (0..30).map(|n| node(&format!("s{n:02}"), 100, Vec::new()));
        let mut children = vec![
            node("work", 600_000, vec![node("cache", 500_000, Vec::new())]),
            node(".ssh", 300_000, Vec::new()),
        ];
        children.extend(small);
        node("root", 903_000, children)
    }

    #[test]
    fn levels_open_group_small_items_and_name_the_path() {
        let root = sample();
        let clean = index(&[(r"c:\fixture\profile\work\cache", 500_000, 1)]);
        let top = level(&root, &[], &clean);
        let names: Vec<&str> = top.tiles.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["work", ".ssh", "30 smaller items"]);
        assert_eq!(top.tiles[0].share.safe, 500_000);
        assert!(!top.tiles[0].share.whole && !top.tiles[0].protected);
        assert!(top.tiles[1].protected && top.tiles[1].step.is_none());
        assert_eq!(top.tiles[2].step, Some(Step::Smaller(2)));

        let work = level(&root, &[Step::Child(0)], &clean);
        assert_eq!(work.tiles[0].name, "cache");
        assert!(work.tiles[0].share.whole);
        assert_eq!(work.crumbs[1], ("work".to_string(), 1));

        let small = level(&root, &[Step::Smaller(2)], &clean);
        assert_eq!((small.bytes, small.tiles.len()), (3_000, 30));
        assert_eq!(small.crumbs[1].0, "Smaller items");
        // A step that no longer exists shows the last known folder.
        assert_eq!(level(&root, &[Step::Child(99)], &clean).bytes, 903_000);
    }

    #[test]
    fn details_say_what_the_colors_show() {
        let mut tile = level(&sample(), &[], &CleanIndex::default()).tiles[1].clone();
        tile.at_least = true;
        assert_eq!(tile.details(), ".ssh, at least 293.0 KB, 1 file, protected");
        tile.share.whole = true;
        assert!(tile.details().ends_with(", safe to clean"));
        tile.share.review = 1;
        assert!(tile.details().ends_with("after a review"));
    }

    #[test]
    fn zoom_starts_at_the_clicked_tile() {
        let area = Rect::new(0.0, 30.0, 400.0, 200.0);
        let tile = Rect::new(100.0, 80.0, 40.0, 20.0);
        assert_eq!(map_rect(area, area, tile), tile);
        assert_eq!(map_rect(tile, tile, area), area);
    }
}
