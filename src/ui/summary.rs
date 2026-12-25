//! The header of the window: what can be cleaned, and where it is. All drives share one strip that
//! is true to scale. The part that rules can clean is only a thin slice of it, so a loupe opens
//! that slice into a second bar with one segment for each category.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT;

use super::custom_draw::{icon, proportional_width};
use super::gfx::{faded, Align, Graphics, Painter, Rect, Scale};
use super::theme::{animations_enabled, Palette, Theme};
use super::win::window_dpi;
use super::{drive_letter, selection_totals, SelectionTotals, UiRow};
use crate::core::diagnostics::DriveSpaceInfo;
use crate::core::engine::{counted_twice, format_bytes, ScanItem};

const HEADLINE_HEIGHT: f32 = 32.0;
const DRIVE_LABEL_HEIGHT: f32 = 20.0;
const DRIVE_BAR_HEIGHT: f32 = 12.0;
const LENS_HEIGHT: f32 = 16.0;
const CATEGORY_BAR_HEIGHT: f32 = 20.0;
const CATEGORY_LABEL_HEIGHT: f32 = 34.0;
const MIN_DRIVE_WIDTH: f32 = 180.0;
const DRIVE_GAP: f32 = 16.0;
/// Narrower categories go into "Other", because their label has no place.
const MIN_CATEGORY_WIDTH: f32 = 66.0;
const ANIMATION: Duration = Duration::from_millis(450);

/// Bytes that rules can clean. The `on` parts are checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cleanable {
    pub safe: u64,
    pub review: u64,
    pub safe_on: u64,
    pub review_on: u64,
}

impl Cleanable {
    pub fn total(&self) -> u64 {
        self.safe.saturating_add(self.review)
    }

    fn merge(&mut self, other: &Self) {
        self.safe = self.safe.saturating_add(other.safe);
        self.review = self.review.saturating_add(other.review);
        self.safe_on = self.safe_on.saturating_add(other.safe_on);
        self.review_on = self.review_on.saturating_add(other.review_on);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub name: String,
    pub bytes: Cleanable,
}

#[derive(Debug, Clone)]
pub struct DriveBar {
    pub drive: DriveSpaceInfo,
    pub cleanable: u64,
    pub checked: u64,
    /// A part of `checked` goes to the Recycle Bin first.
    pub uses_bin: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SummaryData {
    pub scanned: bool,
    pub total: Cleanable,
    /// Largest first.
    pub categories: Vec<Category>,
    /// `None` until the first drive query returns.
    pub drives: Option<Vec<DriveBar>>,
    pub selected: SelectionTotals,
}

/// Bytes of each row, and of each row on each drive, that no other row in `rows` counts too.
struct Unique<'a> {
    twice: HashMap<*const ScanItem, Vec<(&'a Path, u64)>>,
}

impl<'a> Unique<'a> {
    fn of(rows: impl Iterator<Item = &'a UiRow> + Clone) -> Self {
        let mut twice: HashMap<*const ScanItem, Vec<(&Path, u64)>> = HashMap::new();
        for (path, bytes, item) in counted_twice(rows.filter_map(|r| r.scan_item.as_ref())) {
            twice
                .entry(std::ptr::from_ref(item))
                .or_default()
                .push((path, bytes));
        }
        Self { twice }
    }

    fn doubles(&self, row: &UiRow) -> &[(&'a Path, u64)] {
        row.scan_item
            .as_ref()
            .and_then(|item| self.twice.get(&std::ptr::from_ref(item)))
            .map_or(&[], Vec::as_slice)
    }

    fn bytes(&self, row: &UiRow) -> u64 {
        let twice: u64 = self.doubles(row).iter().map(|d| d.1).sum();
        row.bytes.saturating_sub(twice)
    }

    fn bytes_on(&self, row: &UiRow, letter: char) -> u64 {
        let all = row.drive_bytes.iter().filter(|(l, _)| *l == letter);
        let twice = self.doubles(row).iter();
        let twice = twice.filter(|(path, _)| drive_letter(path) == Some(letter));
        all.map(|d| d.1)
            .sum::<u64>()
            .saturating_sub(twice.map(|d| d.1).sum())
    }
}

impl SummaryData {
    pub fn of(
        rows: &[UiRow],
        visible: &[usize],
        drives: Option<&[DriveSpaceInfo]>,
        scanned: bool,
    ) -> Self {
        let cleanable = || rows.iter().filter(|r| !r.read_only);
        let checked = || cleanable().filter(|r| r.checked);
        let all_bytes = Unique::of(cleanable());
        let checked_bytes = Unique::of(checked());

        let mut categories: Vec<Category> = Vec::new();
        for row in cleanable() {
            let mut bytes = Cleanable::default();
            let all = all_bytes.bytes(row);
            let on = if row.checked {
                checked_bytes.bytes(row)
            } else {
                0
            };
            if row.tier == 1 {
                (bytes.safe, bytes.safe_on) = (all, on);
            } else {
                (bytes.review, bytes.review_on) = (all, on);
            }
            match categories.iter_mut().find(|c| c.name == row.group.name()) {
                Some(category) => category.bytes.merge(&bytes),
                None => categories.push(Category {
                    name: row.group.name().to_string(),
                    bytes,
                }),
            }
        }
        categories.retain(|c| c.bytes.total() > 0);
        categories.sort_by_key(|c| std::cmp::Reverse(c.bytes.total()));
        let mut total = Cleanable::default();
        for category in &categories {
            total.merge(&category.bytes);
        }

        let drives = drives.map(|list| {
            let bar = |drive: &DriveSpaceInfo| {
                let letter = drive_letter(Path::new(&drive.root)).unwrap_or(' ');
                let cleanable = cleanable()
                    .map(|r| all_bytes.bytes_on(r, letter))
                    .sum::<u64>()
                    .min(drive.used_bytes);
                DriveBar {
                    drive: drive.clone(),
                    cleanable,
                    checked: checked()
                        .map(|r| checked_bytes.bytes_on(r, letter))
                        .sum::<u64>()
                        .min(cleanable),
                    uses_bin: checked().any(|r| r.tier != 1 && r.bytes > 0),
                }
            };
            list.iter().map(bar).collect()
        });
        Self {
            scanned,
            total,
            categories,
            drives,
            selected: selection_totals(rows, visible),
        }
    }

    /// The full content as one text for screen readers.
    pub fn spoken(&self, outcome: Option<&Outcome>) -> String {
        let mut out = outcome.map_or(String::new(), |o| format!("{}. ", o.sentence()));
        if self.scanned {
            out.push_str(&format!(
                "{} is safe to clean, {} needs a review first. Selected: {}. ",
                format_bytes(self.total.safe),
                format_bytes(self.total.review),
                self.selected.sentence()
            ));
            let list: Vec<String> = self
                .categories
                .iter()
                .map(|c| format!("{} {}", c.name, format_bytes(c.bytes.total())))
                .collect();
            if !list.is_empty() {
                out.push_str(&format!("Groups: {}. ", list.join(", ")));
            }
        } else {
            out.push_str("Scan to see what can be cleaned. ");
        }
        for bar in self.drives.iter().flatten() {
            out.push_str(&format!("{}. ", drive_caption(bar)));
        }
        out.trim_end().to_string()
    }
}

fn drive_caption(bar: &DriveBar) -> String {
    format!(
        "{} {} free of {}",
        bar.drive.root.trim_end_matches('\\'),
        capacity_label(bar.drive.free_bytes),
        capacity_label(bar.drive.total_bytes)
    )
}

pub fn capacity_label(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1024.0 {
        format!("{:.2} TB", gb / 1024.0)
    } else if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

/// Result of the last cleanup, shown until the next scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub freed: u64,
    /// In the Recycle Bin. This space is free only when the bin is empty.
    pub recycled: u64,
    pub dry_run: bool,
    pub stopped: bool,
}

impl Outcome {
    /// Amounts with the words after them.
    fn parts(&self) -> Vec<(u64, &'static str)> {
        let (freed, recycled) = match (self.dry_run, self.stopped) {
            (true, _) => ("would be freed", "would go to the Recycle Bin"),
            (false, false) => ("freed", "in the Recycle Bin"),
            (false, true) => ("freed before the stop", "in the Recycle Bin"),
        };
        let mut parts = Vec::new();
        if self.freed > 0 || self.recycled == 0 {
            parts.push((self.freed, freed));
        }
        if self.recycled > 0 {
            parts.push((self.recycled, recycled));
        }
        parts
    }

    fn sentence(&self) -> String {
        let parts = self.parts();
        let parts: Vec<String> = parts
            .iter()
            .map(|(bytes, words)| format!("{} {words}", format_bytes(*bytes)))
            .collect();
        parts.join(", ")
    }
}

/// Position of each drive. The widths have the same scale if all drives fit into one line.
fn drive_rects(drives: &[DriveBar], width: f32, scale: Scale) -> Vec<Rect> {
    let gap = scale.px(DRIVE_GAP);
    let min = scale.px(MIN_DRIVE_WIDTH);
    let line_h = scale.px(DRIVE_LABEL_HEIGHT + DRIVE_BAR_HEIGHT);
    let columns = drives_per_line(drives.len(), width, scale);
    if columns < drives.len() {
        let cell = (width - gap * (columns as f32 - 1.0)) / columns as f32;
        return (0..drives.len())
            .map(|i| {
                let (line, column) = ((i / columns) as f32, (i % columns) as f32);
                let y = line * (line_h + scale.px(6.0));
                Rect::new(column * (cell + gap), y, cell, line_h)
            })
            .collect();
    }
    let free = (width - gap * (drives.len() as f32 - 1.0)).max(0.0);
    let total: f64 = drives.iter().map(|d| d.drive.total_bytes as f64).sum();
    let mut widths: Vec<f32> = drives
        .iter()
        .map(|d| (d.drive.total_bytes as f64 / total.max(1.0)) as f32 * free)
        .collect();
    // A small drive still needs space for its label. The larger ones give it away.
    let missing: f32 = widths.iter().map(|w| (min - w).max(0.0)).sum();
    let spare: f32 = widths.iter().map(|w| (w - min).max(0.0)).sum();
    for w in &mut widths {
        *w = if *w < min {
            min
        } else {
            *w - (*w - min) * (missing / spare.max(1.0)).min(1.0)
        };
    }
    let mut x = 0.0;
    widths
        .into_iter()
        .map(|w| {
            let rect = Rect::new(x, 0.0, w, line_h);
            x += w + gap;
            rect
        })
        .collect()
}

fn drives_per_line(count: usize, width: f32, scale: Scale) -> usize {
    let cell = scale.px(MIN_DRIVE_WIDTH) + scale.px(DRIVE_GAP);
    let fit = ((width + scale.px(DRIVE_GAP)) / cell).max(1.0) as usize;
    count.clamp(1, fit)
}

/// Categories with their widths. The last one can be a group of the small ones; it has no index.
fn category_segments(
    categories: &[Category],
    width: f32,
    min_width: f32,
) -> Vec<(Option<usize>, Category, f32)> {
    let total: u64 = categories.iter().map(|c| c.bytes.total()).sum();
    if total == 0 || width <= 0.0 {
        return Vec::new();
    }
    let share = |bytes: u64| (bytes as f64 / total as f64) as f32 * width;
    let mut shown = categories.partition_point(|c| share(c.bytes.total()) >= min_width);
    // The group itself needs enough space for its label.
    let rest = |from: usize| -> u64 { categories[from..].iter().map(|c| c.bytes.total()).sum() };
    while shown > 0 && shown < categories.len() && share(rest(shown)) < min_width {
        shown -= 1;
    }
    let mut out: Vec<_> = categories[..shown]
        .iter()
        .enumerate()
        .map(|(i, c)| (Some(i), c.clone(), share(c.bytes.total())))
        .collect();
    match &categories[shown..] {
        [] => {}
        [one] => out.push((Some(shown), one.clone(), share(one.bytes.total()))),
        many => {
            let mut bytes = Cleanable::default();
            for category in many {
                bytes.merge(&category.bytes);
            }
            let name = format!("{} others", many.len());
            out.push((None, Category { name, bytes }, share(bytes.total())));
        }
    }
    out
}

pub struct Summary {
    data: RefCell<SummaryData>,
    outcome: Cell<Option<Outcome>>,
    /// Clickable categories of the last painted picture.
    targets: RefCell<Vec<(Rect, String)>>,
    /// Opening of the loupe, from 0 to 1.
    opened: Cell<Option<Instant>>,
    /// The state before a cleanup, while the freed space moves to the free part.
    drained: RefCell<Option<(Instant, Vec<DriveBar>)>>,
}

impl Summary {
    pub fn new() -> Self {
        Self {
            data: RefCell::default(),
            outcome: Cell::new(None),
            targets: RefCell::default(),
            opened: Cell::new(None),
            drained: RefCell::default(),
        }
    }

    pub fn height(&self, width: f32, compact: bool, scale: Scale) -> f32 {
        let data = self.data.borrow();
        let count = data.drives.as_ref().map_or(1, Vec::len).max(1);
        let lines = count.div_ceil(drives_per_line(count, width, scale)) as f32;
        let drives =
            lines * scale.px(DRIVE_LABEL_HEIGHT + DRIVE_BAR_HEIGHT) + (lines - 1.0) * scale.px(6.0);
        if compact {
            return drives;
        }
        let loupe = LENS_HEIGHT + CATEGORY_BAR_HEIGHT + CATEGORY_LABEL_HEIGHT;
        scale.px(HEADLINE_HEIGHT) + drives + scale.px(loupe)
    }

    pub fn set_data(&self, data: SummaryData) {
        self.data.replace(data);
    }

    pub fn spoken(&self) -> String {
        self.data.borrow().spoken(self.outcome.get().as_ref())
    }

    pub fn set_outcome(&self, outcome: Option<Outcome>) {
        self.outcome.set(outcome);
    }

    /// The space of the recycled items is free now.
    pub fn bin_is_empty(&self, freed: u64) {
        let outcome = self.outcome.get();
        self.set_outcome(outcome.map(|outcome| Outcome {
            freed: outcome.freed.saturating_add(freed),
            recycled: 0,
            ..outcome
        }));
    }

    /// Starts the opening of the loupe after a scan.
    pub fn open_loupe(&self) {
        if animations_enabled() {
            self.opened.set(Some(Instant::now()));
        }
    }

    /// Call this after a cleanup and before the new drive sizes arrive.
    pub fn start_drain(&self, before: Option<Vec<DriveBar>>) {
        if let (Some(before), true) = (before, animations_enabled()) {
            self.drained.replace(Some((Instant::now(), before)));
        }
    }

    pub fn drives(&self) -> Option<Vec<DriveBar>> {
        self.data.borrow().drives.clone()
    }

    /// Also `true` for the last picture, which `is_animating` does not count anymore.
    pub fn needs_frame(&self) -> bool {
        self.opened.get().is_some() || self.drained.borrow().is_some()
    }

    pub fn is_animating(&self) -> bool {
        let running = |start: Instant| start.elapsed() < ANIMATION;
        if !self.opened.get().is_some_and(running) {
            self.opened.set(None);
        }
        let drained = self.drained.borrow().as_ref().map(|d| running(d.0));
        if drained == Some(false) {
            self.drained.replace(None);
        }
        self.opened.get().is_some() || drained == Some(true)
    }

    pub fn category_at(&self, x: f32, y: f32) -> Option<String> {
        let targets = self.targets.borrow();
        let hit = targets.iter().find(|(rect, _)| rect.contains(x, y));
        hit.map(|(_, name)| name.clone())
    }

    pub unsafe fn draw(&self, dis: &DRAWITEMSTRUCT, gfx: &Graphics, theme: &Theme, compact: bool) {
        let scale = Scale::of(window_dpi(dis.hwndItem));
        let palette = theme.palette();
        let size = Rect::of(&dis.rcItem);
        let data = self.data.borrow();
        gfx.paint(
            dis.hDC,
            &dis.rcItem,
            theme.header_color(),
            palette.window,
            &|p| {
                self.targets.borrow_mut().clear();
                let view = View {
                    p,
                    scale,
                    palette: &palette,
                    width: size.w,
                };
                let mut y = 0.0;
                if !compact {
                    self.draw_headline(&view, &data);
                    y = scale.px(HEADLINE_HEIGHT);
                }
                let slices = self.draw_drives(&view, &data, y);
                if !compact && data.total.total() > 0 {
                    let bottom = slices.iter().map(|s| s.1).fold(y, f32::max);
                    self.draw_loupe(&view, &data, &slices, bottom);
                } else if !compact && !data.scanned {
                    let top = y + scale.px(DRIVE_LABEL_HEIGHT + DRIVE_BAR_HEIGHT + LENS_HEIGHT);
                    let hint = Rect::new(0.0, top, size.w, scale.px(CATEGORY_BAR_HEIGHT));
                    let text = "A scan only reads. It deletes nothing.";
                    p.text(text, hint, scale.body(), Align::Left, palette.muted);
                }
            },
        );
    }

    fn draw_headline(&self, v: &View, data: &SummaryData) {
        let line = |x: f32| Rect::new(x, 0.0, (v.width - x).max(0.0), v.scale.px(28.0));
        let gap = v.scale.px(6.0);
        let wide = v.width >= v.scale.px(760.0);
        let big = v.scale.figures(if wide { 25.0 } else { 20.0 }, 350);
        let body = v.scale.body();
        let mut x = 0.0;
        if let Some(outcome) = self.outcome.get() {
            let mark = Rect::new(0.0, 0.0, v.scale.px(20.0), v.scale.px(30.0));
            let check = icon::CHECK.to_string();
            v.p.text(
                &check,
                mark,
                v.scale.icon(16.0),
                Align::Left,
                v.palette.safe,
            );
            x = v.scale.px(24.0);
            for (bytes, words) in outcome.parts() {
                x = v.p.run(&format_bytes(bytes), line(x), big, v.palette.safe);
                x = v.p.run(words, line(x + gap), body, v.palette.text) + 3.0 * gap;
            }
            x += gap;
        } else if !data.scanned {
            let title = v.scale.figures(22.0, 350);
            let text = "Scan to see what can be cleaned";
            v.p.text(text, line(0.0), title, Align::Left, v.palette.text);
            return;
        }

        let parts = [
            (data.total.safe, "safe to clean", v.palette.safe),
            (data.total.review, "to review first", v.palette.review),
        ];
        // After a cleanup, the result is the news. The small key keeps the colors explained.
        let font = if self.outcome.get().is_some() {
            v.scale.figures(16.0, 400)
        } else {
            big
        };
        for (bytes, words, color) in parts {
            let key = v.scale.px(10.0);
            let square = Rect::new(x, v.scale.px(10.0), key, key);
            v.p.fill_round(square, v.scale.px(2.0), color);
            x = square.right() + gap;
            x = v.p.run(&format_bytes(bytes), line(x), font, v.palette.text);
            x = v.p.run(words, line(x + gap), body, v.palette.text) + 4.0 * gap;
        }
        let selected = format!("Selected: {}", data.selected.sentence());
        if v.p.text_width(&selected, body) <= v.width - x {
            v.p.text(&selected, line(x), body, Align::Right, v.palette.text);
        }
    }

    /// Returns `(slice, bottom)`: the horizontal range of the cleanable part of each drive.
    fn draw_drives(&self, v: &View, data: &SummaryData, top: f32) -> Vec<((f32, f32), f32)> {
        let Some(drives) = &data.drives else {
            let line = Rect::new(0.0, top, v.width, v.scale.px(DRIVE_LABEL_HEIGHT));
            let text = "Reading the drives...";
            v.p.text(text, line, v.scale.small(), Align::Left, v.palette.muted);
            return Vec::new();
        };
        let drained = self.drained.borrow();
        let mut slices = Vec::new();
        for (index, rect) in drive_rects(drives, v.width, v.scale)
            .into_iter()
            .enumerate()
        {
            let bar = &drives[index];
            let label = Rect::new(
                rect.x,
                top + rect.y,
                rect.w,
                v.scale.px(DRIVE_LABEL_HEIGHT - 2.0),
            );
            let small = v.scale.small();
            let mut caption = drive_caption(bar);
            let after = capacity_label(bar.drive.free_bytes.saturating_add(bar.checked));
            let when = if bar.uses_bin {
                "after a cleanup and with an empty Recycle Bin"
            } else {
                "after a cleanup"
            };
            let long = format!("{caption}, {after} {when}");
            let changes = after != capacity_label(bar.drive.free_bytes);
            if changes && v.p.text_width(&long, small) <= label.w {
                caption = long;
            }
            v.p.text(&caption, label, small, Align::Left, v.palette.text);

            let track = Rect::new(
                rect.x,
                top + rect.y + v.scale.px(DRIVE_LABEL_HEIGHT),
                rect.w,
                v.scale.px(DRIVE_BAR_HEIGHT),
            );
            let widths = |bar: &DriveBar| {
                let share = |bytes| proportional_width(bytes, bar.drive.total_bytes, track.w);
                let used = share(bar.drive.used_bytes);
                (
                    used,
                    share(bar.cleanable).min(used),
                    share(bar.checked).min(used),
                )
            };
            let (mut used, mut cleanable, mut checked) = widths(bar);
            if let Some((start, before)) = drained.as_ref() {
                if let Some(old) = before.iter().find(|b| b.drive.root == bar.drive.root) {
                    let t = ease(progress(*start));
                    let old = widths(old);
                    used = old.0 + (used - old.0) * t;
                    cleanable = old.1 + (cleanable - old.1) * t;
                    checked = old.2 + (checked - old.2) * t;
                }
            }
            let part = |from: f32, width: f32| Rect::new(track.x + from, track.y, width, track.h);
            v.p.fill_rect(track, v.palette.free);
            v.p.fill_rect(part(0.0, used), v.palette.steel);
            // The checked part is next to the free space that it becomes.
            v.p.fill_rect(part(used - cleanable, cleanable), v.palette.safe_tint);
            v.p.fill_rect(part(used - checked, checked), v.palette.safe);
            if v.palette.free == v.palette.window {
                v.p.stroke_round(track, 0.0, 1.0, v.palette.line);
            }
            if bar.cleanable > 0 {
                let slice = (track.x + used - cleanable, track.x + used);
                slices.push((slice, track.bottom()));
            }
        }
        slices
    }

    fn draw_loupe(&self, v: &View, data: &SummaryData, slices: &[((f32, f32), f32)], top: f32) {
        let t = self.opened.get().map_or(1.0, |start| ease(progress(start)));
        let lens_bottom = top + v.scale.px(LENS_HEIGHT);
        // The bar grows out of the largest slice.
        let widest = slices
            .iter()
            .map(|s| s.0)
            .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
            .unwrap_or((0.0, v.width));
        let left = widest.0 * (1.0 - t);
        let right = widest.1 + (v.width - widest.1) * t;
        for ((from, to), bottom) in slices {
            let corners = [
                (*from, *bottom),
                (*to, *bottom),
                (right, lens_bottom),
                (left, lens_bottom),
            ];
            v.p.fill_polygon(&corners, faded(v.palette.safe, 0.13));
        }

        let gap = v.scale.px(2.0);
        let label_y = lens_bottom + v.scale.px(CATEGORY_BAR_HEIGHT + 3.0);
        let mut x = left;
        let min_width = v.scale.px(MIN_CATEGORY_WIDTH);
        for (index, category, width) in category_segments(&data.categories, v.width, min_width) {
            let width = width * (right - left) / v.width.max(1.0);
            let segment = Rect::new(
                x,
                lens_bottom,
                (width - gap).max(1.0),
                v.scale.px(CATEGORY_BAR_HEIGHT),
            );
            let bytes = category.bytes;
            let mut part_x = segment.x;
            for (amount, color) in [
                (bytes.safe_on.min(bytes.safe), v.palette.safe),
                (
                    bytes.safe.saturating_sub(bytes.safe_on),
                    v.palette.safe_tint,
                ),
                (bytes.review_on.min(bytes.review), v.palette.review),
                (
                    bytes.review.saturating_sub(bytes.review_on),
                    v.palette.review_tint,
                ),
            ] {
                let part_w = (amount as f64 / bytes.total() as f64) as f32 * segment.w;
                let part = Rect::new(part_x, segment.y, part_w, segment.h);
                v.p.fill_rect(part, color);
                part_x += part_w;
            }
            if t >= 1.0 {
                let line = |y: f32, h: f32| Rect::new(segment.x, y, segment.w, v.scale.px(h));
                let figures = v.scale.figures(14.0, 400);
                let size = format_bytes(bytes.total());
                let name = line(label_y, 15.0);
                let value = line(label_y + v.scale.px(14.0), 17.0);
                v.p.text(
                    &category.name,
                    name,
                    v.scale.small(),
                    Align::Left,
                    v.palette.muted,
                );
                v.p.text(&size, value, figures, Align::Left, v.palette.text);
                if index.is_some() {
                    let target = Rect {
                        h: value.bottom() - segment.y,
                        ..segment
                    };
                    self.targets.borrow_mut().push((target, category.name));
                }
            }
            x += width;
        }
    }
}

struct View<'a> {
    p: &'a Painter<'a>,
    scale: Scale,
    palette: &'a Palette,
    width: f32,
}

fn progress(start: Instant) -> f32 {
    (start.elapsed().as_secs_f32() / ANIMATION.as_secs_f32()).min(1.0)
}

/// Fast start, soft end.
pub fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn category(name: &str, safe: u64, review: u64) -> Category {
        Category {
            name: name.into(),
            bytes: Cleanable {
                safe,
                review,
                ..Default::default()
            },
        }
    }

    fn bar(total: u64) -> DriveBar {
        DriveBar {
            drive: DriveSpaceInfo {
                root: r"C:\".into(),
                total_bytes: total,
                free_bytes: total / 2,
                used_bytes: total / 2,
            },
            cleanable: 0,
            checked: 0,
            uses_bin: false,
        }
    }

    #[test]
    fn small_categories_share_one_segment_that_is_wide_enough() {
        let list = [
            category("Dev", 600, 0),
            category("Apps", 0, 300),
            category("GPU", 60, 0),
            category("AI", 40, 0),
        ];
        let segments = category_segments(&list, 1000.0, 66.0);
        let names: Vec<&str> = segments.iter().map(|s| s.1.name.as_str()).collect();
        assert_eq!(names, ["Dev", "Apps", "2 others"]);
        assert_eq!(segments[2].0, None);
        assert_eq!(segments[2].1.bytes.safe, 100);
        let width: f32 = segments.iter().map(|s| s.2).sum();
        assert!((width - 1000.0).abs() < 0.1);

        // A group that is too narrow takes the next larger category too.
        let segments = category_segments(&list, 300.0, 66.0);
        assert_eq!(segments.last().unwrap().1.name, "3 others");
        assert!(category_segments(&[], 300.0, 66.0).is_empty());
    }

    #[test]
    fn drives_have_one_scale_and_a_minimum_width() {
        let scale = Scale(1.0);
        let same_scale = drive_rects(&[bar(500), bar(1000)], 916.0, scale);
        assert_eq!((same_scale[0].w, same_scale[1].w), (300.0, 600.0));
        let tiny = drive_rects(&[bar(1), bar(1_000_000)], 916.0, scale);
        assert!((tiny[0].w - MIN_DRIVE_WIDTH).abs() < 0.1);
        assert!((tiny[1].right() - 916.0).abs() < 0.1);
        let lines = drive_rects(&[bar(1), bar(1), bar(1)], 400.0, scale);
        assert_eq!(lines[2].x, 0.0);
        assert!(lines[2].y > lines[0].bottom());
        assert!(drive_rects(&[], 400.0, scale).is_empty());
    }

    #[test]
    fn capacity_labels_have_three_digits() {
        let gb = 1024 * 1024 * 1024;
        assert_eq!(capacity_label(476 * gb), "476 GB");
        assert_eq!(capacity_label(42 * gb + gb / 10), "42.1 GB");
        assert_eq!(capacity_label(2048 * gb), "2.00 TB");
    }
}
