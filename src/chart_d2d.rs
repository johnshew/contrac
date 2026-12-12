//! Direct2D latency chart. It draws into a GDI device context it is handed:
//! it creates no windows and does not know which UI toolkit hosts it.
//!
//! Drawing into the device context of `WM_PAINT` (or of `WM_PRINTCLIENT`)
//! rather than presenting to the window directly is what lets the chart show
//! up wherever GDI drawing does: in a window that is covered, on a desktop
//! that is not being composed, and in a capture of the window. A window
//! render target presents on its own and is skipped in each of those cases.
//!
//! All Direct2D and DirectWrite objects here come from single-threaded
//! factories, so a `ChartRenderer` must be created, used and dropped on one
//! thread. Neither factory needs COM to be initialised on that thread.

use chrono::{DateTime, Local};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT,
    DWRITE_PARAGRAPH_ALIGNMENT_FAR, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::core::{Result, w};

use crate::chart_model::{self, Bar, OutageSpan, TimeText};

const DIPS_PER_INCH: f32 = 96.0;

// Layout, in device-independent pixels (1/96 inch). The latency labels sit
// inside the plot, above their gridlines, so there are no side margins; the
// top margin is the room the highest label needs.
const MARGIN_LEFT: f32 = 0.0;
const MARGIN_TOP: f32 = 16.0;
const MARGIN_RIGHT: f32 = 0.0;
const MARGIN_BOTTOM: f32 = 20.0;
const LABEL_GAP: f32 = 6.0;
const LABEL_INSET: f32 = 2.0;
const FONT_SIZE: f32 = 11.0;
/// Room per time gridline: about five across the window's opening width.
const X_TICK_SPACING: f32 = 120.0;
/// The least space between two time labels.
const X_LABEL_GAP: f32 = 8.0;
const MIN_BAR_HEIGHT: f32 = 2.0;
const BAR_FILL_RATIO: f32 = 0.7;
const AVERAGE_STROKE: f32 = 1.5;
const TOOLTIP_PADDING: f32 = 6.0;
const TOOLTIP_OFFSET: f32 = 12.0;

/// A colour with straight (not premultiplied) alpha, each channel 0.0..=1.0.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    /// From `0xRRGGBB` and an opacity.
    pub const fn rgba(rgb: u32, a: f32) -> Color {
        Color {
            r: ((rgb >> 16) & 0xff) as f32 / 255.0,
            g: ((rgb >> 8) & 0xff) as f32 / 255.0,
            b: (rgb & 0xff) as f32 / 255.0,
            a,
        }
    }

    pub const fn rgb(rgb: u32) -> Color {
        Color::rgba(rgb, 1.0)
    }
}

/// Every colour the chart uses. The caller picks one to match the theme.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Palette {
    pub background: Color,
    pub grid: Color,
    pub axis_text: Color,
    /// Lowest-to-highest reply range of a bucket.
    pub range_bar: Color,
    pub average: Color,
    /// Drawn over the plot, so it needs some transparency.
    pub outage: Color,
    pub hover_line: Color,
    pub tooltip_background: Color,
    pub tooltip_border: Color,
    pub tooltip_text: Color,
}

impl Palette {
    // Everything is a grey except `outage`: red is the window's one colour
    // and means the connection was down. The gridlines are kept much fainter
    // than the data.
    pub const LIGHT: Palette = Palette {
        background: Color::rgb(0xFFFFFF),
        grid: Color::rgb(0xEFEFEF),
        axis_text: Color::rgb(0x5C5C5C),
        range_bar: Color::rgb(0xBDBDBD),
        average: Color::rgb(0x2B2B2B),
        outage: Color::rgba(0xC42B1C, 0.28),
        hover_line: Color::rgb(0x8A8A8A),
        tooltip_background: Color::rgb(0xFFFFFF),
        tooltip_border: Color::rgb(0xC8C8C8),
        tooltip_text: Color::rgb(0x1A1A1A),
    };

    pub const DARK: Palette = Palette {
        background: Color::rgb(0x202020),
        grid: Color::rgb(0x2C2C2C),
        axis_text: Color::rgb(0xA6A6A6),
        range_bar: Color::rgb(0x5E5E5E),
        average: Color::rgb(0xE6E6E6),
        outage: Color::rgba(0xFF6B5E, 0.32),
        hover_line: Color::rgb(0x8A8A8A),
        tooltip_background: Color::rgb(0x2C2C2C),
        tooltip_border: Color::rgb(0x505050),
        tooltip_text: Color::rgb(0xFFFFFF),
    };
}

/// Everything one repaint needs. Build the pieces with `chart_model`.
pub struct ChartFrame<'a> {
    /// One entry per bucket, oldest first.
    pub bars: &'a [Bar],
    /// How long each bucket is.
    pub bucket_seconds: u32,
    /// Lowest and highest latency shown, in milliseconds.
    pub bounds: (u16, u16),
    /// How to write the times on the axis and in the tooltip.
    pub times: &'a dyn TimeText,
    pub outages: &'a [OutageSpan],
    /// End of the newest bucket (`chart_model::window_end`).
    pub window_end: DateTime<Local>,
    pub palette: &'a Palette,
    /// Pointer position in physical pixels from the window's top-left client
    /// corner, as `WM_MOUSEMOVE` reports it. `None` when the pointer is away.
    pub hover: Option<(i32, i32)>,
}

/// The area that holds the bars, in DIPs from the window's top-left corner.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct PlotArea {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl PlotArea {
    pub fn width(&self) -> f32 {
        self.right - self.left
    }

    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Where the plot sits in a chart `width` by `height` DIPs. `None` when the
/// chart is too small to hold one.
pub fn plot_area(width: f32, height: f32) -> Option<PlotArea> {
    let area = PlotArea {
        left: MARGIN_LEFT,
        top: MARGIN_TOP,
        right: width - MARGIN_RIGHT,
        bottom: height - MARGIN_BOTTOM,
    };
    if area.width() >= 1.0 && area.height() >= 1.0 {
        Some(area)
    } else {
        None
    }
}

/// What dies with the render target and is rebuilt after device loss.
struct DeviceResources {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}

pub struct ChartRenderer {
    width: u32,
    height: u32,
    dpi: f32,
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    /// Right-aligned, sitting on the bottom of its box.
    y_label_format: IDWriteTextFormat,
    /// Left-aligned from the top of its box: time labels and the tooltip.
    label_format: IDWriteTextFormat,
    /// `None` until the first frame and again after device loss.
    device: Option<DeviceResources>,
}

impl ChartRenderer {
    /// `width` and `height` are the window's client size in physical pixels;
    /// `dpi` is the window's DPI (96 at 100% scale).
    pub fn new(width: u32, height: u32, dpi: f32) -> Result<Self> {
        // SAFETY: creating single-threaded Direct2D and shared DirectWrite factories
        // requires no external pointers or COM apartment preconditions.
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        // SAFETY: DirectWrite shared factory creation takes only an enum flag.
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let y_label_format = text_format(
            &dwrite,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_FAR,
        )?;
        let label_format = text_format(
            &dwrite,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        )?;
        Ok(ChartRenderer {
            width: width.max(1),
            height: height.max(1),
            dpi: valid_dpi(dpi),
            d2d,
            dwrite,
            y_label_format,
            label_format,
            device: None,
        })
    }

    /// Call from `WM_SIZE` with the new client size in physical pixels.
    pub fn resize(&mut self, width: u32, height: u32) {
        // A minimised window reports 0 by 0, which a render target rejects.
        // The target takes the size when it is next bound to a DC.
        self.width = width.max(1);
        self.height = height.max(1);
    }

    /// Call from `WM_DPICHANGED` (and follow with `resize`).
    pub fn set_dpi(&mut self, dpi: f32) {
        self.dpi = valid_dpi(dpi);
        if let Some(device) = &self.device {
            // SAFETY: `device.target` is a live COM render target owned by `self`.
            unsafe { device.target.SetDpi(self.dpi, self.dpi) };
        }
    }

    /// The plot's position in DIPs at the current size. Only the tests ask:
    /// the Win32 shell leaves hit-testing to `render`.
    #[cfg(test)]
    pub fn plot_area(&self) -> Option<PlotArea> {
        let (width, height) = self.size_in_dips();
        plot_area(width, height)
    }

    /// Draws one frame into `dc`, from its top-left corner, at the size last
    /// given. If the display device was lost, the device resources are
    /// rebuilt and the frame is drawn again; an error means this frame was
    /// not drawn, and the next call starts afresh.
    pub fn render(&mut self, dc: HDC, frame: &ChartFrame) -> Result<()> {
        match self.render_once(dc, frame) {
            Err(error) if error.code() == D2DERR_RECREATE_TARGET => self.render_once(dc, frame),
            result => result,
        }
    }

    fn render_once(&mut self, dc: HDC, frame: &ChartFrame) -> Result<()> {
        let device = match self.device.take() {
            Some(device) => device,
            None => self.create_device()?,
        };
        let bounds = RECT {
            left: 0,
            top: 0,
            right: self.width as i32,
            bottom: self.height as i32,
        };
        // SAFETY: `dc` is a valid HDC for the duration of `render_once` and
        // `bounds` is a valid stack RECT with positive dimensions.
        unsafe { device.target.BindDC(dc, &bounds)? };
        self.paint(&device.target, &device.brush, frame)?;
        // Kept only on success: after any failure the next frame rebuilds it.
        self.device = Some(device);
        Ok(())
    }

    /// Draws one frame on `target`, sized and scaled as the target reports.
    /// `brush` must belong to `target`.
    fn paint(
        &self,
        target: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        frame: &ChartFrame,
    ) -> Result<()> {
        // SAFETY: `target` is bound to a valid DC; `BeginDraw`/`Clear` are paired with `EndDraw`.
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&d2d_color(frame.palette.background)));
        }
        let drawn = self.draw(target, brush, frame);
        // EndDraw must run even if drawing failed, and it is where device
        // loss is reported.
        // SAFETY: paired with `BeginDraw` above on the same `target`.
        let ended = unsafe { target.EndDraw(None, None) };
        ended.and(drawn)
    }

    fn create_device(&self) -> Result<DeviceResources> {
        let target = self.create_target()?;
        // SAFETY: `target` is a newly created live render target.
        let brush = unsafe { target.CreateSolidColorBrush(&d2d_color(Color::rgb(0)), None)? };
        Ok(DeviceResources { target, brush })
    }

    /// Always the software rasteriser. A chart this simple gains nothing
    /// from the GPU, and a hardware target loads the graphics driver into
    /// the process: over ten megabytes held all day by a tray program.
    fn create_target(&self) -> Result<ID2D1DCRenderTarget> {
        software_dc_target(&self.d2d, self.dpi)
    }

    #[cfg(test)]
    fn size_in_dips(&self) -> (f32, f32) {
        let scale = DIPS_PER_INCH / self.dpi;
        (self.width as f32 * scale, self.height as f32 * scale)
    }

    fn draw(
        &self,
        target: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        frame: &ChartFrame,
    ) -> Result<()> {
        // SAFETY: `target` is a live COM render target.
        let size = unsafe { target.GetSize() };
        let (width, height) = (size.width, size.height);
        let (mut dpi, mut dpi_y) = (DIPS_PER_INCH, DIPS_PER_INCH);
        // SAFETY: `dpi` and `dpi_y` are live stack `f32` out-parameters.
        unsafe { target.GetDpi(&mut dpi, &mut dpi_y) };
        let plot = match plot_area(width, height) {
            Some(plot) => plot,
            None => return Ok(()),
        };
        let painter = Painter {
            target,
            brush,
            pixel: DIPS_PER_INCH / valid_dpi(dpi),
        };
        let palette = frame.palette;
        let (min, max) = frame.bounds;
        let bar_count = frame.bars.len();
        let slot = if bar_count > 0 {
            plot.width() / bar_count as f32
        } else {
            0.0
        };

        // Horizontal gridlines: the few that are labelled, and the baseline.
        let y_ticks = if max > min {
            chart_model::y_ticks(max)
        } else {
            Vec::new()
        };
        for tick in &y_ticks {
            let y = plot.top + chart_model::value_y(*tick as f32, min, max, plot.height());
            painter.horizontal_line(plot.left, plot.right, y, palette.grid);
        }

        // Vertical gridlines on round clock times and their labels. The
        // right-hand end of the axis is always "now".
        let window_seconds = bar_count as u32 * frame.bucket_seconds;
        let max_x_ticks = (plot.width() / X_TICK_SPACING) as usize;
        let step = chart_model::x_tick_step(window_seconds, max_x_ticks);
        let label_top = plot.bottom + LABEL_GAP - 2.0;
        // The locale decides how long a time is ("17:16" or "5:16:04 PM"),
        // so each label is measured. One that would run off the left, into
        // its neighbour or into "now" is left out; its gridline stays.
        let now_left = plot.right - LABEL_INSET - self.label_width("now");
        let mut free_from = plot.left;
        for (position, time) in chart_model::x_ticks(&frame.window_end, window_seconds, step) {
            let x = plot.left + position * plot.width();
            painter.vertical_line(x, plot.top, plot.bottom, palette.grid);
            let text = frame.times.time(&time, step < 60);
            let left = x - self.label_width(&text) / 2.0;
            let right = 2.0 * x - left;
            if left >= free_from && right + X_LABEL_GAP <= now_left {
                painter.text(
                    &text,
                    &self.label_format,
                    left,
                    label_top,
                    width,
                    height,
                    palette.axis_text,
                );
                free_from = right + X_LABEL_GAP;
            }
        }
        if bar_count > 0 {
            painter.text(
                "now",
                &self.label_format,
                now_left,
                label_top,
                width,
                height,
                palette.axis_text,
            );
        }
        painter.horizontal_line(plot.left, plot.right, plot.bottom, palette.grid);

        // No fallible call may sit between this push and its pop: EndDraw
        // fails the whole frame if they are unbalanced.
        painter.push_clip(&plot);
        for span in frame.outages {
            let start = span.start.min(bar_count);
            let end = span.end.min(bar_count);
            if start < end {
                painter.fill(
                    plot.left + start as f32 * slot,
                    plot.top,
                    plot.left + end as f32 * slot,
                    plot.bottom,
                    palette.outage,
                );
            }
        }
        if max > min {
            self.draw_bars(&painter, &plot, frame, slot);
            self.draw_average(&painter, &plot, frame, slot);
        }
        painter.pop_clip();

        // The latency labels: each sits just above its gridline at the right
        // edge, and the highest carries the unit.
        for (index, tick) in y_ticks.iter().enumerate() {
            let y = plot.top + chart_model::value_y(*tick as f32, min, max, plot.height());
            let text = if index + 1 == y_ticks.len() {
                format!("{} ms", tick)
            } else {
                tick.to_string()
            };
            painter.text(
                &text,
                &self.y_label_format,
                plot.left,
                y - MARGIN_TOP,
                plot.right - LABEL_INSET,
                y,
                palette.axis_text,
            );
        }

        self.draw_hover(&painter, &plot, frame, slot, width, height)
    }

    /// How wide a label is, in DIPs. A guess if DirectWrite cannot say.
    fn label_width(&self, text: &str) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `wide`, `self.label_format`, and `metrics` are live for the COM calls.
        let measured = unsafe {
            self.dwrite
                .CreateTextLayout(&wide, &self.label_format, 4_096.0, 64.0)
                .and_then(|layout| layout.GetMetrics(&mut metrics))
        };
        match measured {
            Ok(()) => metrics.width,
            Err(_) => wide.len() as f32 * FONT_SIZE * 0.6,
        }
    }

    fn draw_bars(&self, painter: &Painter, plot: &PlotArea, frame: &ChartFrame, slot: f32) {
        let (min, max) = frame.bounds;
        let bar_width = (slot * BAR_FILL_RATIO)
            .max(painter.pixel)
            .min(slot.max(painter.pixel));
        let radius = (bar_width / 2.0).min(2.0);
        for (index, bar) in frame.bars.iter().enumerate() {
            if bar.count == 0 {
                continue;
            }
            let center = plot.left + (index as f32 + 0.5) * slot;
            let mut top = plot.top + chart_model::value_y(bar.max as f32, min, max, plot.height());
            let mut bottom =
                plot.top + chart_model::value_y(bar.min as f32, min, max, plot.height());
            // A single reply, or a range clipped flat against an edge, still shows.
            if bottom - top < MIN_BAR_HEIGHT {
                let middle = (top + bottom) / 2.0;
                top = (middle - MIN_BAR_HEIGHT / 2.0).max(plot.top);
                bottom = top + MIN_BAR_HEIGHT;
                if bottom > plot.bottom {
                    bottom = plot.bottom;
                    top = bottom - MIN_BAR_HEIGHT;
                }
            }
            painter.fill_rounded(
                center - bar_width / 2.0,
                top,
                center + bar_width / 2.0,
                bottom,
                radius,
                frame.palette.range_bar,
            );
        }
    }

    /// A line through the bucket averages, broken where a bucket has no reply.
    fn draw_average(&self, painter: &Painter, plot: &PlotArea, frame: &ChartFrame, slot: f32) {
        let (min, max) = frame.bounds;
        let mut previous: Option<(usize, Vector2)> = None;
        for (index, bar) in frame.bars.iter().enumerate() {
            let average = match bar.average() {
                Some(average) => average,
                None => continue,
            };
            let point = Vector2 {
                x: plot.left + (index as f32 + 0.5) * slot,
                y: plot.top + chart_model::value_y(average as f32, min, max, plot.height()),
            };
            match previous {
                Some((previous_index, previous_point)) if previous_index + 1 == index => {
                    painter.line(previous_point, point, AVERAGE_STROKE, frame.palette.average);
                }
                _ => {}
            }
            // The dot keeps a bucket with no neighbours visible.
            painter.dot(point, AVERAGE_STROKE, frame.palette.average);
            previous = Some((index, point));
        }
    }

    fn draw_hover(
        &self,
        painter: &Painter,
        plot: &PlotArea,
        frame: &ChartFrame,
        slot: f32,
        width: f32,
        height: f32,
    ) -> Result<()> {
        let (x, y) = match frame.hover {
            Some((x, y)) => (x as f32 * painter.pixel, y as f32 * painter.pixel),
            None => return Ok(()),
        };
        if !plot.contains(x, y) {
            return Ok(());
        }
        let bar_count = frame.bars.len();
        let index = match chart_model::bucket_at(x - plot.left, plot.width(), bar_count) {
            Some(index) => index,
            None => return Ok(()),
        };
        let center = plot.left + (index as f32 + 0.5) * slot;
        painter.vertical_line(center, plot.top, plot.bottom, frame.palette.hover_line);

        let start =
            chart_model::bucket_start(&frame.window_end, frame.bucket_seconds, bar_count, index);
        let time = chart_model::tooltip_time(&start, frame.bucket_seconds, frame.times);
        let text = match chart_model::tooltip_text(&frame.bars[index], &time) {
            Some(text) => text,
            None => return Ok(()),
        };
        let text: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: `text` and `self.label_format` are valid for the duration of the call.
        let layout = unsafe {
            self.dwrite
                .CreateTextLayout(&text, &self.label_format, width, height)?
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a live stack out-parameter.
        unsafe { layout.GetMetrics(&mut metrics)? };
        let box_width = metrics.width + 2.0 * TOOLTIP_PADDING;
        let box_height = metrics.height + 2.0 * TOOLTIP_PADDING;

        // Right of and above the pointer, flipped when that would leave the chart.
        let mut left = x + TOOLTIP_OFFSET;
        if left + box_width > width - 2.0 {
            left = x - TOOLTIP_OFFSET - box_width;
        }
        let left = left.max(2.0);
        let mut top = y - TOOLTIP_OFFSET - box_height;
        if top < 2.0 {
            top = y + TOOLTIP_OFFSET + 8.0;
        }
        let top = top.min(height - box_height - 2.0).max(2.0);

        let (right, bottom) = (left + box_width, top + box_height);
        painter.fill_rounded(
            left,
            top,
            right,
            bottom,
            4.0,
            frame.palette.tooltip_background,
        );
        painter.outline_rounded(left, top, right, bottom, 4.0, frame.palette.tooltip_border);
        painter.set_color(frame.palette.tooltip_text);
        // SAFETY: `painter.target` is between `BeginDraw`/`EndDraw`, and `layout` and `brush` are live.
        unsafe {
            painter.target.DrawTextLayout(
                Vector2 {
                    x: left + TOOLTIP_PADDING,
                    y: top + TOOLTIP_PADDING,
                },
                &layout,
                painter.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        Ok(())
    }
}

/// Drawing calls in DIPs with one reusable brush.
struct Painter<'a> {
    target: &'a ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    /// The size of one physical pixel in DIPs.
    pixel: f32,
}

impl Painter<'_> {
    fn set_color(&self, color: Color) {
        // SAFETY: `self.brush` is a live COM brush belonging to `self.target`.
        unsafe { self.brush.SetColor(&d2d_color(color)) };
    }

    /// Rounds a coordinate to a physical pixel edge so thin lines stay sharp.
    fn snap(&self, value: f32) -> f32 {
        (value / self.pixel).round() * self.pixel
    }

    fn fill(&self, left: f32, top: f32, right: f32, bottom: f32, color: Color) {
        self.set_color(color);
        let rect = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw` and `self.brush` belongs to it.
        unsafe { self.target.FillRectangle(&rect, self.brush) };
    }

    fn horizontal_line(&self, left: f32, right: f32, y: f32, color: Color) {
        let y = self.snap(y);
        self.fill(left, y, right, y + self.pixel, color);
    }

    fn vertical_line(&self, x: f32, top: f32, bottom: f32, color: Color) {
        let x = self.snap(x);
        self.fill(x, top, x + self.pixel, bottom, color);
    }

    fn fill_rounded(
        &self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        color: Color,
    ) {
        self.set_color(color);
        let rounded = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            },
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw` and `self.brush` belongs to it.
        unsafe { self.target.FillRoundedRectangle(&rounded, self.brush) };
    }

    fn outline_rounded(
        &self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        color: Color,
    ) {
        self.set_color(color);
        let rounded = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            },
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw` and `self.brush` belongs to it.
        unsafe {
            self.target
                .DrawRoundedRectangle(&rounded, self.brush, 1.0, None::<&ID2D1StrokeStyle>)
        };
    }

    fn line(&self, from: Vector2, to: Vector2, stroke: f32, color: Color) {
        self.set_color(color);
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw` and `self.brush` belongs to it.
        unsafe {
            self.target
                .DrawLine(from, to, self.brush, stroke, None::<&ID2D1StrokeStyle>)
        };
    }

    fn dot(&self, center: Vector2, radius: f32, color: Color) {
        self.set_color(color);
        let ellipse = D2D1_ELLIPSE {
            point: center,
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw` and `self.brush` belongs to it.
        unsafe { self.target.FillEllipse(&ellipse, self.brush) };
    }

    // A text run needs its rectangle, format and colour; a struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        color: Color,
    ) {
        self.set_color(color);
        let text: Vec<u16> = text.encode_utf16().collect();
        let rect = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw`; `text`, `format`, `rect`, and `self.brush` are live.
        unsafe {
            self.target.DrawText(
                &text,
                format,
                &rect,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }

    fn push_clip(&self, plot: &PlotArea) {
        let rect = D2D_RECT_F {
            left: plot.left,
            top: plot.top,
            right: plot.right,
            bottom: plot.bottom,
        };
        // SAFETY: `self.target` is between `BeginDraw`/`EndDraw`; paired with `pop_clip`.
        unsafe {
            self.target
                .PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_ALIASED)
        };
    }

    fn pop_clip(&self) {
        // SAFETY: paired with `push_clip` on the same `self.target`.
        unsafe { self.target.PopAxisAlignedClip() };
    }
}

fn text_format(
    dwrite: &IDWriteFactory,
    text_alignment: DWRITE_TEXT_ALIGNMENT,
    paragraph_alignment: DWRITE_PARAGRAPH_ALIGNMENT,
) -> Result<IDWriteTextFormat> {
    // SAFETY: `dwrite` is a live factory and the font/locale literals are NUL-terminated constants.
    unsafe {
        let format = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            FONT_SIZE,
            w!(""),
        )?;
        format.SetTextAlignment(text_alignment)?;
        format.SetParagraphAlignment(paragraph_alignment)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(format)
    }
}

fn software_dc_target(factory: &ID2D1Factory, dpi: f32) -> Result<ID2D1DCRenderTarget> {
    let properties = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: dpi,
        dpiY: dpi,
        ..Default::default()
    };
    // SAFETY: `factory` is live and `properties` is fully initialized.
    unsafe { factory.CreateDCRenderTarget(&properties) }
}

#[derive(Default)]
pub struct PillRenderer(Option<DeviceResources>);

impl PillRenderer {
    pub fn set_dpi(&self, dpi: f32) {
        if let Some(device) = &self.0 {
            // SAFETY: The device owns a live render target.
            unsafe { device.target.SetDpi(dpi, dpi) };
        }
    }

    pub fn render(
        &mut self,
        dc: HDC,
        geometry: crate::ui_layout::IncidentPill,
        dpi: f32,
        background: u32,
        foreground: u32,
    ) -> Result<()> {
        match self.render_once(dc, geometry, dpi, background, foreground) {
            Err(error) if error.code() == D2DERR_RECREATE_TARGET => {
                self.render_once(dc, geometry, dpi, background, foreground)
            }
            result => result,
        }
    }

    fn render_once(
        &mut self,
        dc: HDC,
        geometry: crate::ui_layout::IncidentPill,
        dpi: f32,
        background: u32,
        foreground: u32,
    ) -> Result<()> {
        let device = match self.0.take() {
            Some(device) => device,
            None => {
                // SAFETY: Factory creation needs no external pointers.
                let factory: ID2D1Factory =
                    unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
                let target = software_dc_target(&factory, dpi)?;
                // SAFETY: The new target is live and the color is initialized.
                let brush = unsafe {
                    target.CreateSolidColorBrush(&d2d_color(Color::rgb(foreground)), None)?
                };
                DeviceResources { target, brush }
            }
        };
        let (gutter, thumb) = (geometry.gutter, geometry.thumb);
        let bounds = RECT {
            left: gutter.x,
            top: gutter.y,
            right: gutter.x + gutter.width,
            bottom: gutter.y + gutter.height,
        };
        let dip = |px| px as f32 * DIPS_PER_INCH / dpi;
        let (left, top) = (thumb.x - gutter.x, thumb.y - gutter.y);
        let radius = dip(thumb.width.min(thumb.height)) / 2.0;
        let pill = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: dip(left),
                top: dip(top),
                right: dip(left + thumb.width),
                bottom: dip(top + thumb.height),
            },
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: `dc` is valid throughout the paint, bounds have positive area,
        // the brush belongs to this target, and BeginDraw is paired with EndDraw.
        unsafe {
            device.target.BindDC(dc, &bounds)?;
            device.brush.SetColor(&d2d_color(Color::rgb(foreground)));
            device.target.BeginDraw();
            device
                .target
                .Clear(Some(&d2d_color(Color::rgb(background))));
            device.target.FillRoundedRectangle(&pill, &device.brush);
            device.target.EndDraw(None, None)?;
        }
        self.0 = Some(device);
        Ok(())
    }
}

fn d2d_color(color: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: color.r,
        g: color.g,
        b: color.b,
        a: color.a,
    }
}

fn valid_dpi(dpi: f32) -> f32 {
    if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        DIPS_PER_INCH
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use windows::Win32::Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, SelectObject,
    };
    use windows::Win32::Graphics::Gdi::{HBITMAP, HGDIOBJ};

    /// A memory device context holding a 32-bit bitmap to draw into.
    struct Canvas {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
        bits: *const u32,
        pixels: usize,
    }

    impl Canvas {
        fn new(width: i32, height: i32) -> Canvas {
            // SAFETY: creates a compatible memory DC and 32-bpp DIB section; `Canvas::drop`
            // restores `previous` and destroys both the bitmap and DC.
            unsafe {
                let dc = CreateCompatibleDC(None);
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        // Negative: rows run top to bottom.
                        biHeight: -height,
                        biPlanes: 1,
                        biBitCount: 32,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let bitmap =
                    CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                let previous = SelectObject(dc, bitmap.into());
                Canvas {
                    dc,
                    bitmap,
                    previous,
                    bits: bits as *const u32,
                    pixels: (width * height) as usize,
                }
            }
        }

        /// The pixels as `0xRRGGBB`, top row first.
        fn pixels(&self) -> Vec<u32> {
            // SAFETY: `self.bits` points to `self.pixels` 32-bit pixels owned by `self.bitmap`,
            // which stays alive until `Canvas::drop`.
            unsafe { std::slice::from_raw_parts(self.bits, self.pixels) }
                .iter()
                .map(|pixel| pixel & 0x00FF_FFFF)
                .collect()
        }
    }

    impl Drop for Canvas {
        fn drop(&mut self) {
            // SAFETY: restores the original bitmap before deleting the DIB and DC created in `new`.
            unsafe {
                SelectObject(self.dc, self.previous);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.dc);
            }
        }
    }

    #[test]
    fn scrollbar_pill_paints_only_the_gutter_at_each_dpi() {
        use crate::ui_layout::{Rect, incident_pill, scale};
        let mut renderer = PillRenderer::default();
        for dpi in [96, 192] {
            let pane = Rect {
                x: scale(4, dpi),
                y: scale(4, dpi),
                width: scale(100, dpi),
                height: scale(50, dpi),
            };
            let pill = incident_pill(pane, dpi, 12, 5, 3).unwrap();
            let width = pane.x + pane.width + 2;
            let canvas = Canvas::new(width, pane.y + pane.height + 2);
            let pixels = canvas.pixels();
            let index = |x, y| (y * width + x) as usize;
            renderer.set_dpi(dpi as f32);
            renderer
                .render(canvas.dc, pill, dpi as f32, 0xFFFFFF, 0x777777)
                .unwrap();
            let painted = canvas.pixels();
            assert_eq!(
                painted[index(pill.gutter.x - 1, pane.y)],
                pixels[index(pill.gutter.x - 1, pane.y)]
            );
            assert_eq!(painted[index(pill.gutter.x, pane.y)], 0xFFFFFF);
            assert_eq!(
                painted[index(
                    pill.thumb.x + pill.thumb.width / 2,
                    pill.thumb.y + pill.thumb.height / 2
                )],
                0x777777
            );
        }
    }

    fn replies(values: &[u16]) -> Bar {
        let mut stats = Bar::default();
        for value in values {
            stats.update(Some(*value));
        }
        stats
    }

    fn timeout() -> Bar {
        let mut stats = Bar::default();
        stats.update(None);
        stats
    }

    /// 40 buckets: steady replies, a three-bucket outage, an empty bucket, a
    /// reply far above the bounds and one bucket with both replies and a timeout.
    fn sample_bars() -> Vec<Bar> {
        let mut bars: Vec<Bar> = (0..40u16)
            .map(|index| replies(&[10 + index % 7, 25 + index % 11, 18]))
            .collect();
        bars[10] = timeout();
        bars[11] = timeout();
        bars[12] = timeout();
        bars[20] = Bar::default();
        bars[30] = replies(&[900]);
        bars[35].update(None);
        bars
    }

    /// The outage in `sample_bars`.
    fn sample_outages() -> Vec<OutageSpan> {
        vec![OutageSpan { start: 10, end: 13 }]
    }

    fn window_end() -> DateTime<Local> {
        Local.timestamp_opt(1_700_000_000, 0).unwrap()
    }

    fn frame<'a>(
        bars: &'a [Bar],
        outages: &'a [OutageSpan],
        palette: &'a Palette,
        hover: Option<(i32, i32)>,
    ) -> ChartFrame<'a> {
        ChartFrame {
            bars,
            bucket_seconds: 1,
            times: &chart_model::PlainTimes,
            bounds: (0, 100),
            outages,
            window_end: window_end(),
            palette,
            hover,
        }
    }

    /// Paints `frame` into a memory bitmap and returns its pixels as
    /// `0xRRGGBB`, top row first: what the window's `WM_PAINT` would show.
    fn paint_offscreen(frame: &ChartFrame, width: i32, height: i32, dpi: f32) -> Vec<u32> {
        let canvas = Canvas::new(width, height);
        let mut renderer = ChartRenderer::new(width as u32, height as u32, dpi).unwrap();
        renderer.render(canvas.dc, frame).unwrap();
        canvas.pixels()
    }

    /// `color` drawn over `under`, as a pixel.
    fn blend(color: Color, under: Color) -> Color {
        let mix = |top: f32, bottom: f32| top * color.a + bottom * (1.0 - color.a);
        Color {
            r: mix(color.r, under.r),
            g: mix(color.g, under.g),
            b: mix(color.b, under.b),
            a: 1.0,
        }
    }

    fn assert_pixel(pixels: &[u32], width: i32, x: i32, y: i32, expected: Color, what: &str) {
        let pixel = pixels[(y * width + x) as usize];
        let channels = [
            ((pixel >> 16) & 0xff, expected.r),
            ((pixel >> 8) & 0xff, expected.g),
            (pixel & 0xff, expected.b),
        ];
        for (actual, expected_channel) in &channels {
            let difference = *actual as f32 - expected_channel * 255.0;
            assert!(
                difference.abs() <= 3.0,
                "{} at ({}, {}): pixel {:06X}, expected about {:?}",
                what,
                x,
                y,
                pixel,
                expected
            );
        }
    }

    // In the tests below the chart is 400 by 240 DIPs showing 0..100 ms, so
    // the plot spans x 0..400 and y 16..220, each bucket is 10 wide and 1 ms
    // is 2.04 tall. Bucket 5 holds replies of 15, 18 and 30 ms: its bar
    // centre is x 55, running from y 159 down to y 189, with the average at
    // y 177. Time gridlines fall at x 50, 200 and 350; the latency labels are
    // at the right edge.

    #[test]
    fn the_drawn_pixels_match_the_data() {
        let bars = sample_bars();
        let outages = sample_outages();
        let light = Palette::LIGHT;
        let pixels = paint_offscreen(&frame(&bars, &outages, &light, None), 400, 240, 96.0);
        let check = |x, y, color, what| assert_pixel(&pixels, 400, x, y, color, what);

        check(200, 2, light.background, "margin");
        check(55, 168, light.range_bar, "inside the range bar");
        check(55, 177, light.average, "average marker");
        check(55, 110, light.background, "above the bar (54 ms)");
        check(55, 204, light.background, "below the bar (8 ms)");
        // Bucket 11 is in the outage; bucket 20 has no samples, so only the
        // 25 ms gridline (y 169) crosses it.
        check(
            115,
            110,
            blend(light.outage, light.background),
            "outage band",
        );
        check(205, 169, light.grid, "25 ms gridline");
        check(205, 110, light.background, "empty bucket");
    }

    #[test]
    fn hover_draws_a_marker_line_and_a_tooltip() {
        let bars = sample_bars();
        let outages = sample_outages();
        let dark = Palette::DARK;
        let hovering = frame(&bars, &outages, &dark, Some((55, 100)));
        let pixels = paint_offscreen(&hovering, 400, 240, 96.0);
        let check = |x, y, color, what| assert_pixel(&pixels, 400, x, y, color, what);

        check(200, 2, dark.background, "margin");
        check(55, 204, dark.hover_line, "hover line");
        // The tooltip opens right of and above the pointer.
        check(71, 80, dark.tooltip_background, "tooltip");

        let away = frame(&bars, &outages, &dark, None);
        let pixels = paint_offscreen(&away, 400, 240, 96.0);
        assert_pixel(&pixels, 400, 55, 204, dark.background, "no hover line");
        assert_pixel(&pixels, 400, 71, 80, dark.background, "no tooltip");
    }

    #[test]
    fn a_higher_dpi_scales_the_drawing_not_the_layout() {
        let bars = sample_bars();
        let light = Palette::LIGHT;
        // The same 400 by 240 DIP chart on a 150% display.
        let pixels = paint_offscreen(&frame(&bars, &[], &light, None), 600, 360, 144.0);
        let check = |x, y, color, what| assert_pixel(&pixels, 600, x, y, color, what);

        check(300, 3, light.background, "margin");
        check(83, 252, light.range_bar, "inside the range bar");
        check(83, 150, light.background, "above the bar");
        check(307, 177, light.grid, "50 ms gridline");
    }

    /// Whether anything but `background` is drawn in the given rectangle.
    fn has_ink(
        pixels: &[u32],
        width: i32,
        x: std::ops::Range<i32>,
        y: std::ops::Range<i32>,
        background: u32,
    ) -> bool {
        y.flat_map(|row| x.clone().map(move |column| (column, row)))
            .any(|(column, row)| pixels[(row * width + column) as usize] != background)
    }

    #[test]
    fn latency_labels_sit_at_the_right_above_their_gridlines_and_zero_has_none() {
        let light = Palette::LIGHT;
        let pixels = paint_offscreen(&frame(&[], &[], &light, None), 400, 240, 96.0);
        let ink = |x, y| has_ink(&pixels, 400, x, y, 0xFFFFFF);
        // "100 ms" above the top gridline (y 16), "50" above its own (y 118).
        assert!(ink(340..398, 2..15));
        assert!(ink(370..398, 104..117));
        // Nothing at the left edge, and nothing above the baseline (y 220).
        assert!(!ink(2..60, 2..15));
        assert!(!ink(2..60, 104..117));
        assert!(!ink(340..398, 206..219));
    }

    /// The longest times a locale is likely to produce.
    struct LongTimes;

    impl TimeText for LongTimes {
        fn time(&self, time: &DateTime<Local>, seconds: bool) -> String {
            time.format(if seconds { "%I:%M:%S PM" } else { "%I:%M PM" })
                .to_string()
        }

        fn date(&self, time: &DateTime<Local>) -> String {
            time.format("%Y-%m-%d").to_string()
        }
    }

    #[test]
    fn time_labels_are_measured_so_long_ones_drop_out_instead_of_colliding() {
        let light = Palette::LIGHT;
        let bars = sample_bars();
        let labels_drawn = |width: i32, times: &dyn TimeText| {
            let mut frame = frame(&bars, &[], &light, None);
            frame.times = times;
            let pixels = paint_offscreen(&frame, width, 240, 96.0);
            // Columns of the label strip under the plot that hold any text,
            // as runs separated by at least four clear columns.
            let inked: Vec<bool> = (0..width)
                .map(|x| has_ink(&pixels, width, x..x + 1, 224..240, 0xFFFFFF))
                .collect();
            let mut runs = 0;
            let mut clear = 4;
            for column in inked {
                if column {
                    if clear >= 4 {
                        runs += 1;
                    }
                    clear = 0;
                } else {
                    clear += 1;
                }
            }
            runs
        };
        // Gridlines at x 50, 200 and 350 of 400, then "now" at the right.
        // Short times all fit except the last, which would run into "now".
        assert_eq!(labels_drawn(400, &chart_model::PlainTimes), 3);
        // "10:13:00 PM" is wider but still clear of its neighbours here.
        assert_eq!(labels_drawn(400, &LongTimes), 3);
        // In a narrow chart the long ones give way rather than overlap:
        // every label that is drawn stays a separate run of text.
        let narrow_short = labels_drawn(150, &chart_model::PlainTimes);
        let narrow_long = labels_drawn(150, &LongTimes);
        assert!(
            narrow_long >= 1 && narrow_long <= narrow_short,
            "{} {}",
            narrow_long,
            narrow_short
        );
    }

    #[test]
    fn the_plot_sits_inside_the_margins_or_is_absent() {
        let plot = plot_area(400.0, 200.0).unwrap();
        assert_eq!(
            plot,
            PlotArea {
                left: 0.0,
                top: 16.0,
                right: 400.0,
                bottom: 180.0
            }
        );
        assert_eq!((plot.width(), plot.height()), (400.0, 164.0));
        assert!(plot.contains(0.0, 16.0));
        assert!(!plot.contains(400.0, 100.0));
        assert!(!plot.contains(-0.1, 100.0));
        assert_eq!(plot_area(0.5, 200.0), None);
        assert_eq!(plot_area(400.0, 30.0), None);
        assert_eq!(plot_area(0.0, 0.0), None);
    }

    #[test]
    fn palette_colours_come_from_hex() {
        assert_eq!(
            Color::rgb(0xFF0000),
            Color {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0
            }
        );
        assert_eq!(
            Color::rgba(0x0000FF, 0.5),
            Color {
                r: 0.0,
                g: 0.0,
                b: 1.0,
                a: 0.5
            }
        );
        assert_ne!(Palette::LIGHT.background, Palette::DARK.background);
    }

    #[test]
    fn software_target_renders_empty_data() {
        let canvas = Canvas::new(800, 480);
        let mut renderer = ChartRenderer::new(400, 240, 96.0).unwrap();
        renderer
            .render(canvas.dc, &frame(&[], &[], &Palette::LIGHT, None))
            .unwrap();

        let no_samples = vec![Bar::default(); 40];
        renderer
            .render(
                canvas.dc,
                &frame(&no_samples, &[], &Palette::DARK, Some((200, 100))),
            )
            .unwrap();
    }

    #[test]
    fn software_target_renders_data_outages_and_hover_in_both_palettes() {
        let canvas = Canvas::new(800, 480);
        let mut renderer = ChartRenderer::new(400, 240, 96.0).unwrap();
        let bars = sample_bars();
        let outages = sample_outages();
        let plot = renderer.plot_area().unwrap();
        let x_of = |index: usize| (plot.left + (index as f32 + 0.5) * plot.width() / 40.0) as i32;

        for palette in &[Palette::LIGHT, Palette::DARK] {
            renderer
                .render(canvas.dc, &frame(&bars, &outages, palette, None))
                .unwrap();
            // Over a reply, an outage, an empty bucket, both plot edges (the
            // tooltip has to flip) and outside the plot and the window.
            for hover in &[
                (x_of(5), 100),
                (x_of(11), 100),
                (x_of(20), 100),
                (x_of(0), 17),
                (x_of(39), 177),
                (5, 5),
                (-50, 10_000),
            ] {
                renderer
                    .render(canvas.dc, &frame(&bars, &outages, palette, Some(*hover)))
                    .unwrap();
            }
        }
    }

    #[test]
    fn rendering_survives_bad_bounds_and_out_of_range_outages() {
        let canvas = Canvas::new(800, 480);
        let mut renderer = ChartRenderer::new(400, 240, 96.0).unwrap();
        let bars = sample_bars();
        let outages = [
            OutageSpan {
                start: 38,
                end: 400,
            },
            OutageSpan { start: 90, end: 95 },
        ];
        for bounds in &[(30u16, 30u16), (50, 20), (0, u16::MAX), (0, 1)] {
            let mut frame = frame(&bars, &outages, &Palette::LIGHT, Some((200, 100)));
            frame.bounds = *bounds;
            renderer.render(canvas.dc, &frame).unwrap();
        }
    }

    #[test]
    fn resize_and_dpi_changes_keep_rendering() {
        let canvas = Canvas::new(800, 480);
        let mut renderer = ChartRenderer::new(400, 240, 96.0).unwrap();
        let bars = sample_bars();
        let outages = sample_outages();
        let frame = frame(&bars, &outages, &Palette::LIGHT, Some((120, 80)));

        // Resizing before the first frame only records the size.
        renderer.resize(640, 360);
        renderer.render(canvas.dc, &frame).unwrap();
        for (width, height) in &[(800u32, 480u32), (120, 60), (30, 10), (0, 0), (400, 240)] {
            renderer.resize(*width, *height);
            renderer.render(canvas.dc, &frame).unwrap();
        }
        assert_eq!(renderer.plot_area(), plot_area(400.0, 240.0));

        renderer.set_dpi(144.0);
        renderer.resize(600, 360);
        renderer.render(canvas.dc, &frame).unwrap();
        assert_eq!(renderer.plot_area(), plot_area(400.0, 240.0));
        renderer.set_dpi(0.0);
        renderer.render(canvas.dc, &frame).unwrap();
    }

    #[test]
    fn device_resources_are_rebuilt_after_being_dropped() {
        let canvas = Canvas::new(800, 480);
        let mut renderer = ChartRenderer::new(400, 240, 96.0).unwrap();
        let bars = sample_bars();
        let frame = frame(&bars, &[], &Palette::DARK, None);
        renderer.render(canvas.dc, &frame).unwrap();
        assert!(renderer.device.is_some());
        // What render does when EndDraw reports D2DERR_RECREATE_TARGET.
        renderer.device = None;
        renderer.render(canvas.dc, &frame).unwrap();
        assert!(renderer.device.is_some());
    }

    #[test]
    fn a_device_context_that_is_gone_is_an_error_not_a_panic() {
        let canvas = Canvas::new(800, 480);
        let dc = canvas.dc;
        drop(canvas);
        let mut renderer = ChartRenderer::new(400, 240, 96.0).unwrap();
        assert!(
            renderer
                .render(dc, &frame(&[], &[], &Palette::LIGHT, None))
                .is_err()
        );
        assert!(renderer.device.is_none());
        // And the renderer still works afterwards.
        let canvas = Canvas::new(800, 480);
        renderer
            .render(canvas.dc, &frame(&[], &[], &Palette::LIGHT, None))
            .unwrap();
        assert!(renderer.device.is_some());
    }
}
