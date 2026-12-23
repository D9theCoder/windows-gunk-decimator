//! Drawing surface for every custom part of the window. Direct2D and DirectWrite draw into a memory
//! bitmap, which is then copied to the control. The copy keeps the alpha channel, so Mica stays
//! visible behind the header, and `PrintWindow`, remote desktop, and child windows work as usual.
//! Direct2D uses the GPU for large pictures if there is one, and the CPU for small ones. If Direct2D
//! fails, GDI draws the same shapes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::null_mut;

use windows::core::{Result, HSTRING};
use windows::Win32::Foundation::RECT as WinRect;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STRETCH_SEMI_CONDENSED, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC as WinHdc;
use windows_core::BOOL;
use windows_numerics::Vector2;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, FillRect, GdiFlush, GetStockObject, IntersectClipRect,
    LineTo, MoveToEx, Polygon, RestoreDC, RoundRect, SaveDC, SelectObject, SetBkMode, SetTextColor,
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, HBITMAP, HDC, HFONT, HGDIOBJ, NULL_BRUSH,
    NULL_PEN, OUT_DEFAULT_PRECIS, PS_SOLID, SRCCOPY, TRANSPARENT,
};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self::new(
            self.x + dx,
            self.y + dy,
            (self.w - 2.0 * dx).max(0.0),
            (self.h - 2.0 * dy).max(0.0),
        )
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Edges on whole pixels, so that neighbors share an edge without a blurred line.
    pub fn snapped(&self) -> Self {
        let (left, top) = (self.x.round(), self.y.round());
        Self::new(
            left,
            top,
            self.right().round() - left,
            self.bottom().round() - top,
        )
    }

    pub fn lerp(&self, to: &Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self::new(
            mix(self.x, to.x),
            mix(self.y, to.y),
            mix(self.w, to.w),
            mix(self.h, to.h),
        )
    }

    pub fn of(rc: &RECT) -> Self {
        Self::new(
            rc.left as f32,
            rc.top as f32,
            (rc.right - rc.left) as f32,
            (rc.bottom - rc.top) as f32,
        )
    }

    fn gdi(&self) -> RECT {
        RECT {
            left: self.x.round() as i32,
            top: self.y.round() as i32,
            right: self.right().round() as i32,
            bottom: self.bottom().round() as i32,
        }
    }

    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

/// Sizes and type scale at one display scaling.
#[derive(Debug, Clone, Copy)]
pub struct Scale(pub f32);

impl Scale {
    pub fn of(dpi: u32) -> Self {
        Self(dpi as f32 / 96.0)
    }

    pub fn px(&self, value: f32) -> f32 {
        (value * self.0).round()
    }

    pub fn body(&self) -> Font {
        Font::new(Family::Text, 13.0 * self.0, 400)
    }

    pub fn strong(&self) -> Font {
        Font::new(Family::Text, 13.0 * self.0, 600)
    }

    pub fn small(&self) -> Font {
        Font::new(Family::Text, 12.0 * self.0, 400)
    }

    pub fn figures(&self, size: f32, weight: i32) -> Font {
        Font::new(Family::Figures, size * self.0, weight)
    }

    pub fn icon(&self, size: f32) -> Font {
        Font::new(Family::Icons, size * self.0, 400)
    }
}

/// A `COLORREF` with an opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ink {
    pub color: u32,
    pub alpha: f32,
}

impl From<u32> for Ink {
    fn from(color: u32) -> Self {
        Self { color, alpha: 1.0 }
    }
}

pub fn faded(color: u32, alpha: f32) -> Ink {
    Ink { color, alpha }
}

fn channels(color: u32) -> [f32; 3] {
    [0, 8, 16].map(|shift| ((color >> shift) & 0xFF) as f32 / 255.0)
}

/// `amount` of `top` over `base`.
pub fn mix(base: u32, top: u32, amount: f32) -> u32 {
    let (b, t) = (channels(base), channels(top));
    (0..3).fold(0, |out, i| {
        let value = b[i] + (t[i] - b[i]) * amount;
        out | (((value * 255.0).round() as u32) << (8 * i))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    /// Words.
    Text,
    /// Measurements: sizes, counts, and the names on the map.
    Figures,
    Icons,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Font {
    pub family: Family,
    /// Height in tenths of a pixel.
    size: u32,
    pub weight: i32,
}

impl Font {
    pub fn new(family: Family, pixels: f32, weight: i32) -> Self {
        Self {
            family,
            size: (pixels * 10.0).round() as u32,
            weight,
        }
    }

    fn pixels(&self) -> f32 {
        self.size as f32 / 10.0
    }
}

struct Names {
    text: &'static str,
    figures: &'static str,
    icons: &'static str,
}

impl Names {
    fn of(&self, family: Family) -> &'static str {
        match family {
            Family::Text => self.text,
            Family::Figures => self.figures,
            Family::Icons => self.icons,
        }
    }
}

type FormatKey = (Font, Align);

struct Direct2d {
    factory: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    dwrite: IDWriteFactory,
    formats: RefCell<HashMap<FormatKey, IDWriteTextFormat>>,
}

impl Direct2d {
    unsafe fn new(kind: D2D1_RENDER_TARGET_TYPE) -> Result<Self> {
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: kind,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = factory.CreateDCRenderTarget(&properties)?;
        // ClearType needs a solid background, which the header with Mica does not have.
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
        Ok(Self {
            factory,
            target,
            brush,
            dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
            formats: RefCell::default(),
        })
    }

    unsafe fn set_ink(&self, ink: Ink) -> &ID2D1SolidColorBrush {
        let [r, g, b] = channels(ink.color);
        let color = D2D1_COLOR_F {
            r,
            g,
            b,
            a: ink.alpha.clamp(0.0, 1.0),
        };
        self.brush.SetColor(&color);
        &self.brush
    }

    unsafe fn format(&self, names: &Names, font: Font, align: Align) -> Result<IDWriteTextFormat> {
        if let Some(format) = self.formats.borrow().get(&(font, align)) {
            return Ok(format.clone());
        }
        let stretch = if font.family == Family::Figures {
            DWRITE_FONT_STRETCH_SEMI_CONDENSED
        } else {
            DWRITE_FONT_STRETCH_NORMAL
        };
        let format = self.dwrite.CreateTextFormat(
            &HSTRING::from(names.of(font.family)),
            None,
            DWRITE_FONT_WEIGHT(font.weight),
            DWRITE_FONT_STYLE_NORMAL,
            stretch,
            font.pixels(),
            windows_core::w!("en-us"),
        )?;
        format.SetTextAlignment(match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        })?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let ellipsis = self.dwrite.CreateEllipsisTrimmingSign(&format)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        format.SetTrimming(&trimming, &ellipsis)?;
        self.formats
            .borrow_mut()
            .insert((font, align), format.clone());
        Ok(format)
    }

    unsafe fn text_width(&self, names: &Names, text: &[u16], font: Font) -> Result<f32> {
        let format = self.format(names, font, Align::Left)?;
        let layout = self
            .dwrite
            .CreateTextLayout(text, &format, 10_000.0, 1_000.0)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        Ok(metrics.widthIncludingTrailingWhitespace.ceil())
    }

    unsafe fn has_family(&self, name: &str) -> bool {
        let mut collection = None;
        let mut index = 0;
        let mut exists = BOOL(0);
        self.dwrite
            .GetSystemFontCollection(&mut collection, false)
            .is_ok()
            && collection.is_some_and(|c| {
                c.FindFamilyName(&HSTRING::from(name), &mut index, &mut exists)
                    .is_ok()
                    && exists.as_bool()
            })
    }
}

/// The way from the GPU back to the memory bitmap takes about 1 ms for each picture, also for a small
/// one. A list has one picture for each row, so the CPU is some times faster there.
const MAX_CPU_PIXELS: i32 = 300_000;

/// Memory bitmap that all pictures use one after the other.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Canvas {
    unsafe fn new(width: i32, height: i32) -> Option<Self> {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..std::mem::zeroed()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(null_mut());
        let old = SelectObject(dc, bitmap);
        Some(Self {
            dc,
            bitmap,
            old,
            width,
            height,
        })
    }

    fn fits(&self, width: i32, height: i32) -> bool {
        self.width >= width && self.height >= height
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

pub struct Graphics {
    canvas: Cell<Option<Canvas>>,
    gpu: RefCell<Option<Direct2d>>,
    cpu: RefCell<Option<Direct2d>>,
    names: Names,
    gdi_fonts: RefCell<HashMap<Font, HFONT>>,
}

impl Graphics {
    /// `WGD_NO_GPU=1` selects the GDI drawing, for a driver that shows wrong pictures.
    pub fn new() -> Self {
        let wanted = std::env::var_os("WGD_NO_GPU").is_none();
        let gpu = wanted
            .then(|| unsafe { Direct2d::new(D2D1_RENDER_TARGET_TYPE_DEFAULT) }.ok())
            .flatten();
        let cpu = gpu
            .as_ref()
            .and_then(|_| unsafe { Direct2d::new(D2D1_RENDER_TARGET_TYPE_SOFTWARE) }.ok());
        let has = |name| gpu.as_ref().is_some_and(|g| unsafe { g.has_family(name) });
        let names = Names {
            text: if has("Segoe UI Variable Text") {
                "Segoe UI Variable Text"
            } else {
                "Segoe UI"
            },
            figures: if gpu.is_none() || has("Bahnschrift") {
                "Bahnschrift"
            } else {
                "Segoe UI"
            },
            icons: if has("Segoe Fluent Icons") {
                "Segoe Fluent Icons"
            } else {
                "Segoe MDL2 Assets"
            },
        };
        Self {
            canvas: Cell::new(None),
            gpu: RefCell::new(gpu),
            cpu: RefCell::new(cpu),
            names,
            gdi_fonts: RefCell::default(),
        }
    }

    /// `false` if only GDI is left. GDI cannot draw text on Mica.
    pub fn has_direct2d(&self) -> bool {
        self.gpu.borrow().is_some()
    }

    #[cfg(test)]
    pub fn drop_direct2d(&self) {
        self.gpu.replace(None);
        self.cpu.replace(None);
    }

    pub fn text_family(&self) -> &'static str {
        self.names.text
    }

    /// Draws `area` of `hdc`. The painter uses coordinates relative to `area`. Without a
    /// `background`, untouched pixels stay transparent. `solid` replaces the transparency if only
    /// GDI is available. `draw` runs again after a lost device.
    pub unsafe fn paint(
        &self,
        hdc: HDC,
        area: &RECT,
        background: Option<u32>,
        solid: u32,
        draw: &dyn Fn(&Painter),
    ) {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        if width <= 0 || height <= 0 {
            return;
        }
        // Taken out while in use, so that a picture inside of a picture gets its own one.
        let cached = self.canvas.take();
        let canvas = match cached {
            Some(canvas) if canvas.fits(width, height) => canvas,
            smaller => {
                let (w, h) = smaller.map_or((0, 0), |c| (c.width, c.height));
                let Some(canvas) = Canvas::new(width.max(w), height.max(h)) else {
                    return;
                };
                canvas
            }
        };
        let dc = canvas.dc;
        if !self.paint_with_direct2d(dc, width, height, background, draw) {
            let color = background.unwrap_or(solid);
            fill(dc, &Rect::new(0.0, 0.0, width as f32, height as f32), color);
            let painter = Painter {
                names: &self.names,
                kind: Kind::Gdi {
                    dc,
                    background: color,
                    fonts: &self.gdi_fonts,
                },
            };
            draw(&painter);
            GdiFlush();
        }
        BitBlt(hdc, area.left, area.top, width, height, dc, 0, 0, SRCCOPY);
        // GDI can delay the copy, but the next picture uses the same bitmap.
        GdiFlush();
        self.canvas.set(Some(canvas));
    }

    unsafe fn paint_with_direct2d(
        &self,
        dc: HDC,
        width: i32,
        height: i32,
        background: Option<u32>,
        draw: &dyn Fn(&Painter),
    ) -> bool {
        let is_small = width * height <= MAX_CPU_PIXELS;
        if let Some(cpu) = self.cpu.borrow().as_ref().filter(|_| is_small) {
            if self
                .draw_frame(cpu, dc, width, height, background, draw)
                .is_ok()
            {
                return true;
            }
        }
        // The second attempt uses a new device, because the first one can be lost.
        for attempt in 0..2 {
            let done = match self.gpu.borrow().as_ref() {
                Some(gpu) => self.draw_frame(gpu, dc, width, height, background, draw),
                None => return false,
            };
            if done.is_ok() {
                return true;
            }
            self.gpu.replace(
                (attempt == 0)
                    .then(|| Direct2d::new(D2D1_RENDER_TARGET_TYPE_DEFAULT).ok())
                    .flatten(),
            );
        }
        false
    }

    unsafe fn draw_frame(
        &self,
        gpu: &Direct2d,
        dc: HDC,
        width: i32,
        height: i32,
        background: Option<u32>,
        draw: &dyn Fn(&Painter),
    ) -> Result<()> {
        let bounds = WinRect {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        gpu.target.BindDC(WinHdc(dc), &bounds)?;
        gpu.target.BeginDraw();
        let clear = background.map_or(D2D1_COLOR_F::default(), |color| {
            let [r, g, b] = channels(color);
            D2D1_COLOR_F { r, g, b, a: 1.0 }
        });
        gpu.target.Clear(Some(&clear));
        draw(&Painter {
            names: &self.names,
            kind: Kind::Gpu(gpu),
        });
        gpu.target.EndDraw(None, None)
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        for font in self.gdi_fonts.borrow_mut().drain().map(|(_, font)| font) {
            unsafe {
                DeleteObject(font);
            }
        }
    }
}

enum Kind<'a> {
    Gpu(&'a Direct2d),
    Gdi {
        dc: HDC,
        background: u32,
        fonts: &'a RefCell<HashMap<Font, HFONT>>,
    },
}

/// Only valid during one `Graphics::paint` call.
pub struct Painter<'a> {
    names: &'a Names,
    kind: Kind<'a>,
}

unsafe fn fill(dc: HDC, rect: &Rect, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, &rect.gdi(), brush);
    DeleteObject(brush);
}

impl Painter<'_> {
    pub fn fill_rect(&self, rect: Rect, ink: impl Into<Ink>) {
        let ink = ink.into();
        if rect.w <= 0.0 || rect.h <= 0.0 || ink.alpha <= 0.0 {
            return;
        }
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => gpu.target.FillRectangle(&rect.d2d(), gpu.set_ink(ink)),
                Kind::Gdi { dc, background, .. } => {
                    fill(*dc, &rect, mix(*background, ink.color, ink.alpha))
                }
            }
        }
    }

    pub fn fill_round(&self, rect: Rect, radius: f32, ink: impl Into<Ink>) {
        self.round(rect, radius, ink.into(), None);
    }

    /// The line is inside `rect`.
    pub fn stroke_round(&self, rect: Rect, radius: f32, width: f32, ink: impl Into<Ink>) {
        self.round(rect, radius, ink.into(), Some(width));
    }

    fn round(&self, rect: Rect, radius: f32, ink: Ink, stroke: Option<f32>) {
        if rect.w <= 0.0 || rect.h <= 0.0 || ink.alpha <= 0.0 {
            return;
        }
        let radius = radius.min(rect.w / 2.0).min(rect.h / 2.0);
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => {
                    let half = stroke.unwrap_or(0.0) / 2.0;
                    let shape = D2D1_ROUNDED_RECT {
                        rect: rect.inset(half, half).d2d(),
                        radiusX: radius,
                        radiusY: radius,
                    };
                    let brush = gpu.set_ink(ink);
                    match stroke {
                        Some(width) => gpu.target.DrawRoundedRectangle(&shape, brush, width, None),
                        None => gpu.target.FillRoundedRectangle(&shape, brush),
                    }
                }
                Kind::Gdi { dc, background, .. } => {
                    let color = mix(*background, ink.color, ink.alpha);
                    let rc = rect.gdi();
                    let diameter = (radius * 2.0).round() as i32;
                    let saved = SaveDC(*dc);
                    let mut brush = null_mut();
                    let pen = match stroke {
                        Some(width) => {
                            SelectObject(*dc, GetStockObject(NULL_BRUSH));
                            CreatePen(PS_SOLID, (width.round() as i32).max(1), color)
                        }
                        None => {
                            brush = CreateSolidBrush(color);
                            SelectObject(*dc, brush);
                            CreatePen(PS_SOLID, 1, color)
                        }
                    };
                    SelectObject(*dc, pen);
                    RoundRect(
                        *dc, rc.left, rc.top, rc.right, rc.bottom, diameter, diameter,
                    );
                    RestoreDC(*dc, saved);
                    DeleteObject(pen);
                    if !brush.is_null() {
                        DeleteObject(brush);
                    }
                }
            }
        }
    }

    pub fn fill_polygon(&self, points: &[(f32, f32)], ink: impl Into<Ink>) {
        let ink = ink.into();
        let Some((first, others)) = points.split_first() else {
            return;
        };
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => {
                    let geometry = || -> Result<_> {
                        let geometry = gpu.factory.CreatePathGeometry()?;
                        let sink = geometry.Open()?;
                        sink.BeginFigure(vector(*first), D2D1_FIGURE_BEGIN_FILLED);
                        for point in others {
                            sink.AddLine(vector(*point));
                        }
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        sink.Close()?;
                        Ok(geometry)
                    };
                    if let Ok(geometry) = geometry() {
                        gpu.target.FillGeometry(&geometry, gpu.set_ink(ink), None);
                    }
                }
                Kind::Gdi { dc, background, .. } => {
                    let corners: Vec<POINT> = points
                        .iter()
                        .map(|(x, y)| POINT {
                            x: x.round() as i32,
                            y: y.round() as i32,
                        })
                        .collect();
                    let brush = CreateSolidBrush(mix(*background, ink.color, ink.alpha));
                    let saved = SaveDC(*dc);
                    SelectObject(*dc, brush);
                    SelectObject(*dc, GetStockObject(NULL_PEN));
                    Polygon(*dc, corners.as_ptr(), corners.len() as i32);
                    RestoreDC(*dc, saved);
                    DeleteObject(brush);
                }
            }
        }
    }

    pub fn line(&self, from: (f32, f32), to: (f32, f32), width: f32, ink: impl Into<Ink>) {
        let ink = ink.into();
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => {
                    gpu.target
                        .DrawLine(vector(from), vector(to), gpu.set_ink(ink), width, None)
                }
                Kind::Gdi { dc, background, .. } => {
                    let color = mix(*background, ink.color, ink.alpha);
                    let pen = CreatePen(PS_SOLID, (width.round() as i32).max(1), color);
                    let old = SelectObject(*dc, pen);
                    MoveToEx(
                        *dc,
                        from.0.round() as i32,
                        from.1.round() as i32,
                        null_mut(),
                    );
                    LineTo(*dc, to.0.round() as i32, to.1.round() as i32);
                    SelectObject(*dc, old);
                    DeleteObject(pen);
                }
            }
        }
    }

    /// Diagonal lines. The caller limits them to a shape with `clipped`.
    pub fn hatch(&self, rect: Rect, spacing: f32, width: f32, ink: impl Into<Ink>) {
        let ink = ink.into();
        self.clipped(rect, || {
            // The start is a multiple of the spacing, so that the lines of neighbors continue.
            let mut offset = ((rect.x + rect.y) / spacing).floor() * spacing;
            while offset < rect.right() + rect.bottom() {
                let from = (offset - rect.y, rect.y);
                let to = (offset - rect.bottom(), rect.bottom());
                self.line(from, to, width, ink);
                offset += spacing;
            }
        });
    }

    pub fn clipped(&self, rect: Rect, draw: impl FnOnce()) {
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => {
                    gpu.target
                        .PushAxisAlignedClip(&rect.d2d(), D2D1_ANTIALIAS_MODE_ALIASED);
                    draw();
                    gpu.target.PopAxisAlignedClip();
                }
                Kind::Gdi { dc, .. } => {
                    let saved = SaveDC(*dc);
                    let rc = rect.gdi();
                    IntersectClipRect(*dc, rc.left, rc.top, rc.right, rc.bottom);
                    draw();
                    RestoreDC(*dc, saved);
                }
            }
        }
    }

    /// One line, centered vertically, with an ellipsis if it is too long.
    pub fn text(&self, text: &str, rect: Rect, font: Font, align: Align, ink: impl Into<Ink>) {
        let ink = ink.into();
        if rect.w < 1.0 || rect.h < 1.0 || text.is_empty() {
            return;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => {
                    if let Ok(format) = gpu.format(self.names, font, align) {
                        gpu.target.DrawText(
                            &wide,
                            &format,
                            &rect.d2d(),
                            gpu.set_ink(ink),
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                Kind::Gdi { dc, background, .. } => {
                    let old = SelectObject(*dc, self.gdi_font(font));
                    SetBkMode(*dc, TRANSPARENT as i32);
                    SetTextColor(*dc, mix(*background, ink.color, ink.alpha));
                    let align = match align {
                        Align::Left => DT_LEFT,
                        Align::Center => DT_CENTER,
                        Align::Right => DT_RIGHT,
                    };
                    let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | align;
                    let mut rc = rect.gdi();
                    DrawTextW(*dc, wide.as_ptr(), wide.len() as i32, &mut rc, flags);
                    SelectObject(*dc, old);
                }
            }
        }
    }

    pub fn text_width(&self, text: &str, font: Font) -> f32 {
        // DrawTextW reads the first character also if the length is zero.
        if text.is_empty() {
            return 0.0;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            match &self.kind {
                Kind::Gpu(gpu) => gpu.text_width(self.names, &wide, font).unwrap_or(0.0),
                Kind::Gdi { dc, .. } => {
                    let old = SelectObject(*dc, self.gdi_font(font));
                    let mut rc: RECT = std::mem::zeroed();
                    let flags = DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX;
                    DrawTextW(*dc, wide.as_ptr(), wide.len() as i32, &mut rc, flags);
                    SelectObject(*dc, old);
                    rc.right as f32
                }
            }
        }
    }

    /// Draws `text` and returns the position after it.
    pub fn run(&self, text: &str, rect: Rect, font: Font, ink: impl Into<Ink>) -> f32 {
        let width = self.text_width(text, font).min(rect.w);
        self.text(text, rect, font, Align::Left, ink);
        rect.x + width
    }

    unsafe fn gdi_font(&self, font: Font) -> HFONT {
        let Kind::Gdi { fonts, .. } = &self.kind else {
            return null_mut();
        };
        *fonts.borrow_mut().entry(font).or_insert_with(|| {
            let face: Vec<u16> = self
                .names
                .of(font.family)
                .encode_utf16()
                .chain([0])
                .collect();
            CreateFontW(
                -(font.pixels().round() as i32),
                0,
                0,
                0,
                font.weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                face.as_ptr(),
            )
        })
    }
}

fn vector((x, y): (f32, f32)) -> Vector2 {
    Vector2 { x, y }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_text_has_no_width_with_and_without_direct2d() {
        let gfx = Graphics::new();
        let area = RECT {
            left: 0,
            top: 0,
            right: 20,
            bottom: 20,
        };
        for _ in 0..2 {
            unsafe {
                let dc = CreateCompatibleDC(null_mut());
                gfx.paint(dc, &area, Some(0), 0, &|p| {
                    let font = Scale(1.0).body();
                    assert_eq!(p.text_width("", font), 0.0);
                    assert!(p.text_width("x", font) > 0.0);
                });
                DeleteDC(dc);
            }
            gfx.drop_direct2d();
        }
    }

    #[test]
    fn a_small_picture_after_a_large_one_keeps_its_own_background() {
        use windows_sys::Win32::Graphics::Gdi::GetPixel;
        let gfx = Graphics::new();
        let area = |right, bottom| RECT {
            left: 0,
            top: 0,
            right,
            bottom,
        };
        for _ in 0..2 {
            unsafe {
                let target = Canvas::new(40, 40).unwrap();
                gfx.paint(target.dc, &area(40, 40), Some(0x0000FF), 0, &|_| {});
                gfx.paint(target.dc, &area(10, 10), Some(0x00FF00), 0, &|p| {
                    p.fill_rect(Rect::new(0.0, 0.0, 5.0, 40.0), 0xFF0000);
                });
                let colors = [(2, 2), (7, 7), (2, 20)].map(|(x, y)| GetPixel(target.dc, x, y));
                assert_eq!(colors, [0xFF0000, 0x00FF00, 0x0000FF]);
            }
            gfx.drop_direct2d();
        }
    }
}
