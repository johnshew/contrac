//! Where each control sits in the main window. Pure arithmetic with no
//! Windows types, so the shell only has to move windows to these rectangles.

/// A control's position in physical pixels from the client area's top-left.
#[derive(Debug, PartialEq, Clone, Copy, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    fn new(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width: width.max(0),
            height: height.max(0),
        }
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IncidentPill {
    pub gutter: Rect,
    pub thumb: Rect,
}

impl IncidentPill {
    pub fn drag_row(self, y: i32, grab: i32, bottom: usize) -> usize {
        let travel = self.gutter.height - self.thumb.height;
        let offset = (y - grab - self.gutter.y).clamp(0, travel) as i64;
        ((offset * bottom as i64 + travel as i64 / 2) / travel as i64) as usize
    }
}

pub fn incident_pill(
    pane: Rect,
    dpi: u32,
    total: usize,
    visible: usize,
    top: usize,
) -> Option<IncidentPill> {
    if visible == 0 || visible >= total || pane.width < 2 || pane.height < 2 {
        return None;
    }
    let gutter_width = scale(12, dpi).clamp(1, pane.width - 1);
    let gutter = Rect::new(
        pane.x + pane.width - gutter_width,
        pane.y,
        gutter_width,
        pane.height,
    );
    let width = scale(6, dpi).clamp(1, gutter_width);
    let proportional = (pane.height as usize * visible / total) as i32;
    let minimum = scale(24, dpi).min(pane.height * 2 / 3);
    let height = proportional.max(minimum).clamp(1, pane.height - 1);
    let travel = (pane.height - height) as usize;
    let bottom = total - visible;
    let offset = (travel * top.min(bottom) + bottom / 2) / bottom;
    let thumb = Rect::new(
        gutter.x + (gutter.width - width) / 2,
        gutter.y + offset as i32,
        width,
        height,
    );
    Some(IncidentPill { gutter, thumb })
}

pub const RANGE_COUNT: usize = 4;
pub const SCALE_COUNT: usize = 5;
/// The most probe addresses the settings panel lists.
pub const MAX_ADDRESS_ROWS: usize = 8;
/// At most this many probe rows are required to fit without scrolling; more
/// probes scroll inside the same region instead of growing the window.
pub const MIN_VISIBLE_ADDRESS_ROWS: usize = 4;
/// One above each address row, one under the last, two around the log folder,
/// one after the Show messages checkbox, and three around the startup checkboxes.
pub const MAX_RULES: usize = MAX_ADDRESS_ROWS + 7;

/// One probe address in the settings panel's list.
#[derive(Debug, PartialEq, Clone, Copy, Default)]
pub struct AddressRow {
    pub address: Rect,
    /// The address's latest reply, right-aligned.
    pub state: Rect,
    pub remove: Rect,
}

/// The settings panel, which takes the place of everything else in the
/// window while it is open.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct SettingsLayout {
    /// The arrow that goes back to the chart, at the top left.
    pub back: Rect,
    /// "Settings", after the arrow.
    pub title: Rect,
    /// "Reset settings", at the top right of the Settings header.
    pub reset_settings: Rect,
    pub probes_caption: Rect,
    /// The rows currently visible come first; the rest are empty.
    pub rows: [AddressRow; MAX_ADDRESS_ROWS],
    /// How many probe rows are visible in the current window height.
    pub visible_rows: usize,
    /// Vertical scrollbar beside the probe rows, or empty when all rows fit.
    pub probe_scrollbar: Rect,
    /// One-pixel lines between rows and around the log folder. The ones in
    /// use come first.
    pub rules: [Rect; MAX_RULES],
    /// The outline of the field a new address is typed into; the edit
    /// control sits inside it.
    pub field: Rect,
    pub add: Rect,
    /// What is wrong with the address that was typed.
    pub hint: Rect,
    pub restore: Rect,
    pub folder_caption: Rect,
    /// The log folder's path.
    pub folder: Rect,
    pub change: Rect,
    /// What is wrong with the folder that was chosen.
    pub folder_hint: Rect,
    pub incident_checkbox: Rect,
    pub startup_caption: Rect,
    pub startup_checkbox: Rect,
    pub tray_checkbox: Rect,
    /// Why run-at-startup cannot be changed, if Windows or policy forbids it.
    pub startup_hint: Rect,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Layout {
    /// The time-range choices, left to right.
    pub ranges: [Rect; RANGE_COUNT],
    /// The scale choices, left to right, at the right of the same row.
    pub scales: [Rect; SCALE_COUNT],
    /// The scale's unit, after its choices.
    pub unit: Rect,
    /// The "more actions" button, last in the row.
    pub more: Rect,
    pub chart: Rect,
    pub incident_body: Rect,
    pub incident_capacity: usize,
    /// A one-pixel line separating the status line from what is above it.
    pub hairline: Rect,
    pub status: Rect,
    /// The loss figure, at the right of the status line.
    pub loss: Rect,
}

#[derive(Clone, Copy)]
pub enum PanelMode {
    Incidents,
    Hidden,
}

// Sizes in device-independent pixels (1/96 inch).
const MARGIN_X: i32 = 12;
const MARGIN_Y: i32 = 6;
const TOP_ROW_HEIGHT: i32 = 26;
const RANGE_WIDTH: i32 = 36;
/// One per scale choice: "auto", "50", "100", "250", "1000".
const SCALE_WIDTHS: [i32; SCALE_COUNT] = [36, 30, 34, 34, 42];
const UNIT_WIDTH: i32 = 20;
const MORE_WIDTH: i32 = 30;
const ITEM_GAP: i32 = 2;
/// The least space between the range choices and the scale choices.
const GROUP_GAP: i32 = 8;
const GAP: i32 = 6;
const STATUS_HEIGHT: i32 = 20;
const LOSS_WIDTH: i32 = 90;
/// Height of one panel row.
pub const ROW_HEIGHT: i32 = 18;
/// The most rows the panel grows to.
pub const MAX_PANEL_ROWS: usize = 5;
/// The panel gives up rows before the chart gets shorter than this.
const CHART_KEEP_HEIGHT: i32 = 120;
const CHART_MIN_HEIGHT: i32 = 90;

// The settings panel.
const BACK_WIDTH: i32 = 30;
const TITLE_WIDTH: i32 = 120;
const RESET_SETTINGS_WIDTH: i32 = 96;
const CAPTION_HEIGHT: i32 = 24;
/// An address row is this tall when there is room, and never shorter than
/// the minimum; the window is not allowed to get too small for that.
const ADDRESS_ROW_HEIGHT: i32 = 30;
const ADDRESS_ROW_MIN_HEIGHT: i32 = 24;
const STATE_WIDTH: i32 = 110;
const REMOVE_WIDTH: i32 = 28;
const SCROLLBAR_WIDTH: i32 = 16;
const FIELD_HEIGHT: i32 = 28;
const ADD_WIDTH: i32 = 48;
const HINT_HEIGHT: i32 = 16;
const RESTORE_WIDTH: i32 = 110;
const FOLDER_ROW_HEIGHT: i32 = 30;
const CHANGE_WIDTH: i32 = 60;
const TOGGLE_ROW_HEIGHT: i32 = 30;
const SETTINGS_GAP: i32 = 8;

/// The client size the window opens with, in DIPs.
pub const INITIAL_CLIENT_SIZE: (i32, i32) = (640, 480);

pub fn scale(dips: i32, dpi: u32) -> i32 {
    ((dips as i64 * dpi as i64 + 48) / 96) as i32
}

fn chart_offsets(dpi: u32) -> (i32, i32) {
    let s = |dips| scale(dips, dpi);
    (
        s(MARGIN_Y) + s(TOP_ROW_HEIGHT) + s(2),
        s(GAP) + 1 + s(4) + s(STATUS_HEIGHT) + s(MARGIN_Y),
    )
}

pub fn chart_min_client_height(dpi: u32, mode: PanelMode) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let (top, below) = chart_offsets(dpi);
    let panel = match mode {
        PanelMode::Incidents => scale(GAP, dpi) + scale(ROW_HEIGHT, dpi).max(1),
        PanelMode::Hidden => 0,
    };
    top + below + scale(CHART_MIN_HEIGHT, dpi) + panel
}

/// Lays out the chart and its selected panel in physical pixels. The chart
/// takes spare height; the status line runs off a degenerate client rather
/// than overlapping. Incident rows are only shown when they fit in full.
pub fn layout(client_width: i32, client_height: i32, dpi: u32, mode: PanelMode) -> Layout {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let s = |dips: i32| scale(dips, dpi);
    let margin = s(MARGIN_X);
    let width = (client_width - 2 * margin).max(0);
    let right = margin + width;

    let (ranges, scales, unit, more) = top_row(margin, s(MARGIN_Y), width, dpi);
    let (mut y, below) = chart_offsets(dpi);
    let flexible = (client_height - y - below).max(0);
    let row_height = s(ROW_HEIGHT).max(1);
    let (rows, panel_gap) = match mode {
        PanelMode::Incidents => {
            let gap = s(GAP).min(flexible);
            let room = flexible - gap;
            let rows = if room >= row_height && width >= 2 {
                ((room - s(CHART_KEEP_HEIGHT)) / row_height).max(1) as usize
            } else {
                0
            }
            .min(MAX_PANEL_ROWS);
            (rows, gap)
        }
        PanelMode::Hidden => (0, 0),
    };
    let body_height = rows as i32 * row_height;
    let chart = Rect::new(margin, y, width, flexible - body_height - panel_gap);
    y += chart.height + panel_gap;
    let incident_body = Rect::new(margin, y, width, body_height);
    y += body_height + s(GAP);

    let hairline = Rect::new(margin, y, width, 1);
    y += 1 + s(4);
    let loss_width = s(LOSS_WIDTH).min(width / 3);
    let status = Rect::new(margin, y, width - loss_width, s(STATUS_HEIGHT));
    let loss = Rect::new(right - loss_width, y, loss_width, s(STATUS_HEIGHT));

    Layout {
        ranges,
        scales,
        unit,
        more,
        chart,
        incident_body,
        incident_capacity: rows,
        hairline,
        status,
        loss,
    }
}

/// The top row: range choices from the left; scale choices, their unit and
/// the "more actions" button ending at the right.
fn top_row(
    left: i32,
    y: i32,
    width: i32,
    dpi: u32,
) -> ([Rect; RANGE_COUNT], [Rect; SCALE_COUNT], Rect, Rect) {
    let s = |dips: i32| scale(dips, dpi);
    let natural = RANGE_COUNT as i32 * s(RANGE_WIDTH)
        + SCALE_WIDTHS.iter().map(|width| s(*width)).sum::<i32>()
        + s(UNIT_WIDTH)
        + s(MORE_WIDTH)
        + (RANGE_COUNT + SCALE_COUNT) as i32 * s(ITEM_GAP)
        + s(GROUP_GAP);
    // Everything narrows by the same fraction when the row does not fit.
    let fit = |pixels: i32| {
        if width >= natural || natural == 0 {
            pixels
        } else {
            (pixels as i64 * width as i64 / natural as i64) as i32
        }
    };
    let height = s(TOP_ROW_HEIGHT);
    let gap = fit(s(ITEM_GAP));

    let mut ranges = [Rect::default(); RANGE_COUNT];
    let mut x = left;
    for rect in ranges.iter_mut() {
        *rect = Rect::new(x, y, fit(s(RANGE_WIDTH)), height);
        x += rect.width + gap;
    }

    let mut x = left + width;
    let mut place_from_right = |item_width: i32| {
        x -= item_width;
        let rect = Rect::new(x, y, item_width, height);
        x -= gap;
        rect
    };
    let more = place_from_right(fit(s(MORE_WIDTH)));
    let unit = place_from_right(fit(s(UNIT_WIDTH)));
    let mut scales = [Rect::default(); SCALE_COUNT];
    for (rect, item_width) in scales.iter_mut().zip(SCALE_WIDTHS.iter()).rev() {
        *rect = place_from_right(fit(s(*item_width)));
    }
    (ranges, scales, unit, more)
}

/// Lays the settings panel out in a client area in physical pixels at `dpi`
/// for `address_rows` addresses (one to `MAX_ADDRESS_ROWS`).
///
/// Top to bottom: the back arrow and the title; the caption; the address
/// rows, a rule above each and under the last; the field for a new address
/// with "Add" beside it; a line for what is wrong with it; "Restore
/// defaults"; the log folder's caption; its path with "Change" at the right,
/// ruled above and below; a line for what is wrong with a chosen folder;
/// the Show messages checkbox, then the startup section.
///
/// The rows share the height the rest does not need, between a minimum and
/// their natural height. A client area shorter than
/// `settings_min_client_height` lets the bottom run off rather than overlap.
pub fn settings_layout(
    client_width: i32,
    client_height: i32,
    dpi: u32,
    address_rows: usize,
) -> SettingsLayout {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let s = |dips: i32| scale(dips, dpi);
    let left = s(MARGIN_X);
    let width = (client_width - 2 * left).max(0);
    let right = left + width;
    let gap = s(SETTINGS_GAP);
    let count = address_rows.clamp(1, MAX_ADDRESS_ROWS);
    let mut rules = [Rect::default(); MAX_RULES];
    let mut rule_count = 0;
    let mut rule_w = |y: i32, rule_width: i32| {
        rules[rule_count] = Rect::new(left, y, rule_width, 1);
        rule_count += 1;
    };

    let mut y = s(MARGIN_Y);
    let back = Rect::new(left, y, s(BACK_WIDTH).min(width), s(TOP_ROW_HEIGHT));
    let title_x = left + back.width + s(2);
    let reset_width = s(RESET_SETTINGS_WIDTH).min((right - title_x).max(0));
    let title_max = (right - reset_width - gap - title_x).max(0);
    let title = Rect::new(title_x, y, s(TITLE_WIDTH).min(title_max), s(TOP_ROW_HEIGHT));
    let reset_settings = Rect::new(right - reset_width, y, reset_width, s(TOP_ROW_HEIGHT));
    y += s(TOP_ROW_HEIGHT) + s(2) + s(4);
    let probes_caption = Rect::new(left, y, width, s(CAPTION_HEIGHT));
    y += s(CAPTION_HEIGHT) + s(2);

    let (above, below) = settings_fixed_heights(dpi);
    debug_assert_eq!(y, above);
    let spare = (client_height - above - below).max(0);
    let min_row = s(ADDRESS_ROW_MIN_HEIGHT).max(1);
    let max_fit = (spare / min_row).max(1) as usize;
    let visible_rows = count.min(max_fit);
    let scrollable = count > visible_rows;
    let sb_width = if scrollable {
        s(SCROLLBAR_WIDTH).min(width / 3)
    } else {
        0
    };
    let list_width = (width - sb_width).max(0);
    let list_right = left + list_width;
    let row_height = (spare / visible_rows as i32)
        .min(s(ADDRESS_ROW_HEIGHT))
        .max(s(ADDRESS_ROW_MIN_HEIGHT));
    let remove_width = s(REMOVE_WIDTH).min(list_width);
    let state_width = s(STATE_WIDTH).min((list_width - remove_width) / 2);
    let mut rows = [AddressRow::default(); MAX_ADDRESS_ROWS];
    let list_top = y + 1;
    for (index, row) in rows.iter_mut().take(visible_rows).enumerate() {
        // The top rule spans the full width; inner row dividers stop before the scrollbar.
        rule_w(y, if index == 0 { width } else { list_width });
        // The row's controls start under its rule.
        let (top, height) = (y + 1, row_height - 1);
        *row = AddressRow {
            address: Rect::new(left, top, list_width - state_width - remove_width, height),
            state: Rect::new(
                list_right - remove_width - state_width,
                top,
                state_width,
                height,
            ),
            remove: Rect::new(list_right - remove_width, top, remove_width, height),
        };
        y += row_height;
    }
    let probe_scrollbar = if scrollable {
        Rect::new(list_right, list_top, sb_width, (y - list_top).max(0))
    } else {
        Rect::default()
    };
    rule_w(y, width);
    y += 1 + gap;

    let add_width = s(ADD_WIDTH).min(width / 2);
    let field = Rect::new(left, y, width - add_width - gap, s(FIELD_HEIGHT));
    let add = Rect::new(right - add_width, y, add_width, s(FIELD_HEIGHT));
    y += s(FIELD_HEIGHT) + s(4);
    let hint = Rect::new(left, y, width, s(HINT_HEIGHT));
    y += s(HINT_HEIGHT) + s(2);
    let restore = Rect::new(left, y, s(RESTORE_WIDTH).min(width), s(CAPTION_HEIGHT));
    y += s(CAPTION_HEIGHT) + gap;

    let folder_caption = Rect::new(left, y, width, s(CAPTION_HEIGHT));
    y += s(CAPTION_HEIGHT);
    rule_w(y, width);
    y += 1;
    let change_width = s(CHANGE_WIDTH).min(width / 2);
    let folder = Rect::new(left, y, width - change_width - gap, s(FOLDER_ROW_HEIGHT));
    let change = Rect::new(right - change_width, y, change_width, s(FOLDER_ROW_HEIGHT));
    y += s(FOLDER_ROW_HEIGHT);
    rule_w(y, width);
    y += 1 + s(4);
    let folder_hint = Rect::new(left, y, width, s(HINT_HEIGHT));
    y += s(HINT_HEIGHT);

    let incident_checkbox = Rect::new(left, y, width, s(TOGGLE_ROW_HEIGHT));
    y += s(TOGGLE_ROW_HEIGHT);
    rule_w(y, width);
    y += 1;
    let startup_caption = Rect::new(left, y, width, s(CAPTION_HEIGHT));
    y += s(CAPTION_HEIGHT);
    rule_w(y, width);
    y += 1;
    let startup_checkbox = Rect::new(left, y, width, s(TOGGLE_ROW_HEIGHT));
    y += s(TOGGLE_ROW_HEIGHT);
    rule_w(y, width);
    y += 1;
    let tray_checkbox = Rect::new(left, y, width, s(TOGGLE_ROW_HEIGHT));
    y += s(TOGGLE_ROW_HEIGHT);
    rule_w(y, width);
    y += 1 + s(4);
    let startup_hint = Rect::new(left, y, width, s(HINT_HEIGHT));

    SettingsLayout {
        back,
        title,
        reset_settings,
        probes_caption,
        rows,
        visible_rows,
        probe_scrollbar,
        rules,
        field,
        add,
        hint,
        restore,
        folder_caption,
        folder,
        change,
        folder_hint,
        incident_checkbox,
        startup_caption,
        startup_checkbox,
        tray_checkbox,
        startup_hint,
    }
}

/// The height of the settings panel above its address rows, and below them.
fn settings_fixed_heights(dpi: u32) -> (i32, i32) {
    let s = |dips: i32| scale(dips, dpi);
    let above = s(MARGIN_Y) + s(TOP_ROW_HEIGHT) + s(2) + s(4) + s(CAPTION_HEIGHT) + s(2);
    let below = 1
        + s(SETTINGS_GAP)
        + s(FIELD_HEIGHT)
        + s(4)
        + s(HINT_HEIGHT)
        + s(2)
        + s(CAPTION_HEIGHT)
        + s(SETTINGS_GAP)
        + s(CAPTION_HEIGHT)
        + 1
        + s(FOLDER_ROW_HEIGHT)
        + 1
        + s(4)
        + s(HINT_HEIGHT)
        + s(TOGGLE_ROW_HEIGHT)
        + 1
        + s(CAPTION_HEIGHT)
        + 1
        + s(TOGGLE_ROW_HEIGHT)
        + 1
        + s(TOGGLE_ROW_HEIGHT)
        + 1
        + s(4)
        + s(HINT_HEIGHT)
        + s(MARGIN_Y);
    (above, below)
}

/// The least client height at which the settings panel shows all of itself
/// with up to `MIN_VISIBLE_ADDRESS_ROWS` addresses (additional addresses
/// scroll inside the probe list rather than growing the window).
pub fn settings_min_client_height(dpi: u32, address_rows: usize) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let count = address_rows.clamp(1, MIN_VISIBLE_ADDRESS_ROWS) as i32;
    let (above, below) = settings_fixed_heights(dpi);
    above + count * scale(ADDRESS_ROW_MIN_HEIGHT, dpi) + below
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything on show while the chart is.
    fn all(layout: &Layout) -> Vec<Rect> {
        let mut rects = vec![
            layout.unit,
            layout.more,
            layout.chart,
            layout.incident_body,
            layout.hairline,
            layout.status,
            layout.loss,
        ];
        rects.extend_from_slice(&layout.ranges);
        rects.extend_from_slice(&layout.scales);
        rects
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.width > 0
            && a.height > 0
            && b.width > 0
            && b.height > 0
            && a.x < b.x + b.width
            && b.x < a.x + a.width
            && a.y < b.y + b.height
            && b.y < a.y + a.height
    }

    fn assert_rects_tidy(rects: &[Rect], client_width: i32, client_height: i32) {
        for (index, rect) in rects.iter().enumerate() {
            assert!(rect.x >= 0 && rect.y >= 0, "{:?}", rect);
            assert!(
                rect.x + rect.width <= client_width,
                "{:?} is too wide",
                rect
            );
            assert!(
                rect.y + rect.height <= client_height,
                "{:?} is too low",
                rect
            );
            for other in &rects[index + 1..] {
                assert!(!overlap(rect, other), "{:?} overlaps {:?}", rect, other);
            }
        }
    }

    fn assert_tidy(layout: &Layout, client_width: i32, client_height: i32) {
        assert_rects_tidy(&all(layout), client_width, client_height);
    }

    /// Everything the settings panel shows.
    fn all_settings(panel: &SettingsLayout) -> Vec<Rect> {
        let mut rects = vec![
            panel.back,
            panel.title,
            panel.reset_settings,
            panel.probes_caption,
            panel.probe_scrollbar,
            panel.field,
            panel.add,
            panel.hint,
            panel.restore,
            panel.folder_caption,
            panel.folder,
            panel.change,
            panel.folder_hint,
            panel.incident_checkbox,
            panel.startup_caption,
            panel.startup_checkbox,
            panel.tray_checkbox,
            panel.startup_hint,
        ];
        rects.extend_from_slice(&panel.rules);
        for row in panel.rows.iter() {
            rects.extend_from_slice(&[row.address, row.state, row.remove]);
        }
        rects
    }

    fn rows_in_use(panel: &SettingsLayout) -> usize {
        panel
            .rows
            .iter()
            .filter(|row| row.remove.height > 0)
            .count()
    }

    #[test]
    fn a_tall_incident_viewport_has_five_rows() {
        // A 640 by 480 window has roughly this client area at 96 DPI.
        let layout = layout(624, 441, 96, PanelMode::Incidents);
        assert_tidy(&layout, 624, 441);
        assert_eq!(layout.incident_body.height, 90);
        assert_eq!(layout.incident_capacity, 5);
        assert_eq!(
            layout.incident_body.y - (layout.chart.y + layout.chart.height),
            6
        );
        assert_eq!(
            layout.chart,
            Rect {
                x: 12,
                y: 34,
                width: 600,
                height: 274
            }
        );
        assert_eq!(layout.status.y + layout.status.height, 441 - 6);
        assert_eq!(layout.more.x + layout.more.width, 612);
        assert_eq!(layout.loss.x + layout.loss.width, 612);
        assert_eq!(layout.ranges[0].x, 12);
        assert!(layout.ranges.iter().all(|range| range.width == 36));
    }

    #[test]
    fn the_top_row_fits_both_groups_at_the_smallest_window() {
        // The smoke test's 640 by 480 window at 96 DPI.
        let layout = layout(624, 441, 96, PanelMode::Incidents);
        assert_tidy(&layout, 624, 441);
        // Nothing had to narrow.
        let widths: Vec<i32> = layout.scales.iter().map(|scale| scale.width).collect();
        assert_eq!(widths, SCALE_WIDTHS);
        assert_eq!((layout.unit.width, layout.more.width), (20, 30));
        // Ranges, a clear gap, scales, the unit, then "more", in that order.
        let last_range = layout.ranges[RANGE_COUNT - 1];
        assert!(layout.scales[0].x - (last_range.x + last_range.width) >= 8);
        for pair in layout.scales.windows(2) {
            assert_eq!(pair[1].x, pair[0].x + pair[0].width + 2);
        }
        let last_scale = layout.scales[SCALE_COUNT - 1];
        assert_eq!(layout.unit.x, last_scale.x + last_scale.width + 2);
        assert_eq!(layout.more.x, layout.unit.x + layout.unit.width + 2);
        assert!(
            all(&layout)
                .iter()
                .take(2)
                .all(|rect| rect.y == 6 && rect.height == 26)
        );
    }

    #[test]
    fn a_narrow_top_row_narrows_every_item_alike() {
        // 640 by 480 pixels at 200%: 280 DIPs for a row that wants 396.
        let layout = layout(608, 386, 192, PanelMode::Incidents);
        assert_tidy(&layout, 608, 386);
        assert!(
            layout.ranges.iter().all(|range| range.width == 50),
            "{:?}",
            layout.ranges
        );
        assert!(
            layout.scales.iter().all(|scale| scale.width >= 42),
            "{:?}",
            layout.scales
        );
        assert_eq!(layout.more.x + layout.more.width, 608 - 24);
        let last_range = layout.ranges[RANGE_COUNT - 1];
        assert!(last_range.x + last_range.width <= layout.scales[0].x);
    }

    #[test]
    fn the_settings_panel_with_one_address_fits_at_the_smallest_window() {
        let panel = settings_layout(624, 441, 96, 1);
        assert_rects_tidy(&all_settings(&panel), 624, 441);
        assert_eq!(rows_in_use(&panel), 1);
        // The arrow at the top left, the title straight after it.
        assert_eq!(
            panel.back,
            Rect {
                x: 12,
                y: 6,
                width: 30,
                height: 26
            }
        );
        assert_eq!((panel.title.x, panel.title.y), (44, 6));
        // A rule above the row and one under it, and the row at full height.
        let row = panel.rows[0];
        assert_eq!(
            panel.rules[0],
            Rect {
                x: 12,
                y: 64,
                width: 600,
                height: 1
            }
        );
        assert_eq!((row.address.y, row.address.height), (65, 29));
        assert_eq!(panel.rules[1].y, 94);
        // The address from the left; its state, then its button, at the right.
        assert_eq!(row.address.x, 12);
        assert_eq!(row.state.x + row.state.width, row.remove.x);
        assert_eq!(row.remove.x + row.remove.width, 612);
        // Two rules around the log folder, one after the incident toggle and three around startup.
        assert_eq!(
            panel.rules.iter().filter(|rule| rule.height == 1).count(),
            8
        );
        assert_eq!(panel.rules[2].y + 1, panel.folder.y);
        assert_eq!(panel.rules[3].y, panel.folder.y + panel.folder.height);
        assert_eq!(
            panel.incident_checkbox.y,
            panel.folder_hint.y + panel.folder_hint.height
        );
        assert_eq!(
            panel.rules[4].y,
            panel.incident_checkbox.y + panel.incident_checkbox.height
        );
        assert_eq!(panel.startup_caption.y, panel.rules[4].y + 1);
        assert_eq!(panel.rules[5].y + 1, panel.startup_checkbox.y);
        assert_eq!(panel.rules[6].y + 1, panel.tray_checkbox.y);
        assert_eq!(
            panel.rules[7].y,
            panel.tray_checkbox.y + panel.tray_checkbox.height
        );
        assert_eq!(panel.change.x + panel.change.width, 612);
        assert_eq!(panel.startup_checkbox.x, 12);
        assert_eq!(panel.startup_checkbox.x + panel.startup_checkbox.width, 612);
        assert_eq!(panel.tray_checkbox.x, 12);
        assert_eq!(panel.tray_checkbox.x + panel.tray_checkbox.width, 612);
        assert_eq!(panel.add.x + panel.add.width, 612);
        assert_eq!(panel.field.x + panel.field.width + 8, panel.add.x);
        assert_eq!(panel.restore.x, 12);
    }

    #[test]
    fn the_settings_panel_with_four_addresses_fits_at_the_smallest_window() {
        let (width, height) = INITIAL_CLIENT_SIZE;
        let panel = settings_layout(width, height, 96, 4);
        assert_rects_tidy(&all_settings(&panel), width, height);
        assert_eq!(rows_in_use(&panel), 4);
        assert_eq!(
            panel.rules.iter().filter(|rule| rule.height == 1).count(),
            11
        );
        assert_eq!(panel.field.y, panel.rules[4].y + 1 + 8);
        assert!(settings_min_client_height(96, 4) < height);
    }

    #[test]
    fn the_settings_panel_with_eight_addresses_scrolls_at_the_smallest_window() {
        let least = settings_min_client_height(96, 8);
        assert_eq!(least, settings_min_client_height(96, 4));
        let panel = settings_layout(624, least, 96, 8);
        assert_rects_tidy(&all_settings(&panel), 624, least);
        assert_eq!(panel.visible_rows, MIN_VISIBLE_ADDRESS_ROWS);
        assert_eq!(rows_in_use(&panel), MIN_VISIBLE_ADDRESS_ROWS);
        assert!(panel.probe_scrollbar.width > 0);
        assert_eq!(panel.probe_scrollbar.x + panel.probe_scrollbar.width, 612);
        assert_eq!(
            panel.rows[0].remove.x + panel.rows[0].remove.width,
            panel.probe_scrollbar.x
        );
        assert_eq!(panel.startup_hint.y + panel.startup_hint.height, least - 6);
        // In a tall window all 8 addresses fit with no scrollbar.
        let tall = settings_layout(624, 700, 96, 8);
        assert_rects_tidy(&all_settings(&tall), 624, 700);
        assert_eq!(tall.visible_rows, 8);
        assert_eq!(
            tall.rules.iter().filter(|rule| rule.height == 1).count(),
            MAX_RULES
        );
        assert_eq!(tall.probe_scrollbar, Rect::default());
        // More addresses than the panel lists are not laid out.
        assert_eq!(settings_layout(624, least, 96, 20), panel);
    }

    #[test]
    fn address_rows_shrink_to_a_minimum_and_then_scroll() {
        let least = settings_min_client_height(96, 8);
        assert_eq!(least, 471);
        assert_eq!(settings_min_client_height(96, 1), 399);
        assert_eq!(settings_min_client_height(0, 1), 399);
        // At exactly the least height 4 rows fit without growing the window.
        let panel = settings_layout(624, least, 96, 4);
        assert_rects_tidy(&all_settings(&panel), 624, least);
        assert_eq!(panel.rows[1].address.y - panel.rows[0].address.y, 24);
        assert_eq!(panel.probe_scrollbar, Rect::default());
        assert_eq!(panel.startup_hint.y + panel.startup_hint.height, least - 6);
        // A tall window expands rows up to 30px and fits all 8 without scrolling.
        let tall = settings_layout(624, 900, 96, 8);
        assert_eq!(tall.rows[1].address.y - tall.rows[0].address.y, 30);
        assert_eq!(tall.visible_rows, 8);
        // At 200% the least height doubles, give or take the one-pixel rules.
        assert!((settings_min_client_height(192, 8) - 2 * least).abs() <= MAX_RULES as i32);
        let double = settings_layout(1248, settings_min_client_height(192, 8), 192, 8);
        assert_rects_tidy(
            &all_settings(&double),
            1248,
            settings_min_client_height(192, 8),
        );
    }

    #[test]
    fn a_narrow_settings_panel_keeps_its_buttons_and_does_not_overlap() {
        let panel = settings_layout(300, 600, 96, 8);
        assert_rects_tidy(&all_settings(&panel), 300, 600);
        assert_eq!(panel.rows[0].remove.width, 28);
        assert_eq!(panel.add.width, 48);
        assert_eq!(panel.change.width, 60);
        assert!(panel.rows[0].address.width > 100);
    }

    #[test]
    fn extra_height_goes_to_the_chart() {
        let short = layout(800, 500, 96, PanelMode::Incidents);
        let tall = layout(800, 900, 96, PanelMode::Incidents);
        assert_eq!(tall.incident_body.height, short.incident_body.height);
        assert_eq!(tall.chart.height - short.chart.height, 400);
        assert_tidy(&tall, 800, 900);
    }

    #[test]
    fn sizes_scale_with_dpi() {
        let normal = layout(640, 480, 96, PanelMode::Incidents);
        let double = layout(1280, 960, 192, PanelMode::Incidents);
        for (a, b) in all(&normal).iter().zip(all(&double).iter()) {
            // The hairline stays one pixel, which shifts what is below it by one.
            assert!(
                (a.x * 2 - b.x).abs() <= 1 && (a.y * 2 - b.y).abs() <= 1,
                "{:?} {:?}",
                a,
                b
            );
        }
        assert_eq!(double.hairline.height, 1);
        assert_eq!(double.chart.width, normal.chart.width * 2);
        assert_eq!(double.incident_body.height, normal.incident_body.height * 2);
        let (panel, panel_double) = (
            settings_layout(640, 480, 96, 4),
            settings_layout(1280, 960, 192, 4),
        );
        assert_eq!(panel_double.field.width, panel.field.width * 2);
        assert_eq!(
            panel_double.rows[0].remove.width,
            panel.rows[0].remove.width * 2
        );
        assert!(panel_double.rules.iter().all(|rule| rule.height <= 1));
        assert_eq!(settings_layout(640, 480, 0, 4), panel);
        assert_eq!(scale(8, 96), 8);
        assert_eq!(scale(8, 120), 10);
        assert_eq!(scale(8, 144), 12);
        assert_eq!(layout(640, 480, 0, PanelMode::Incidents), normal);
    }

    #[test]
    fn a_short_window_gives_up_rows_before_chart_height() {
        for (width, height, dpi, rows, chart_height) in [
            (624, 250, 96, 2, 137),
            (608, 386, 192, 1, 197),
            (624, 110, 96, 1, 15),
        ] {
            let layout = layout(width, height, dpi, PanelMode::Incidents);
            assert_tidy(&layout, width, height);
            assert_eq!(layout.incident_capacity, rows);
            assert_eq!(layout.incident_body.height, rows as i32 * scale(18, dpi));
            assert_eq!(layout.chart.height, chart_height);
        }
    }

    #[test]
    fn incident_rows_appear_at_exact_pixel_thresholds() {
        let mode = PanelMode::Incidents;
        for (dpi, thresholds) in [
            (96, [95, 233, 251, 269, 287]),
            (192, [189, 465, 501, 537, 573]),
        ] {
            for (index, height) in thresholds.into_iter().enumerate() {
                assert_eq!(layout(624, height - 1, dpi, mode).incident_capacity, index);
                assert_eq!(layout(624, height, dpi, mode).incident_capacity, index + 1);
            }
        }
        assert_eq!(layout(25, 95, 96, mode).incident_capacity, 0);
        let narrow = layout(26, 95, 96, mode);
        assert_eq!(narrow.incident_capacity, 1);
        assert_eq!(narrow.incident_body.width, 2);
    }

    #[test]
    fn incident_pill_is_centered_in_an_overflow_only_gutter() {
        let pane = Rect::new(12, 314, 600, 90);
        assert_eq!(incident_pill(pane, 96, 5, 5, 0), None);
        let pill = incident_pill(pane, 96, 10, 5, 2).unwrap();
        assert_eq!(pill.gutter, Rect::new(600, 314, 12, 90));
        assert_eq!(pill.thumb, Rect::new(603, 332, 6, 45));
        let bottom = incident_pill(pane, 96, 10, 5, 5).unwrap();
        assert_eq!(bottom.thumb.y + bottom.thumb.height, 404);
        let double = incident_pill(Rect::new(24, 628, 1200, 180), 192, 500, 5, 0).unwrap();
        assert_eq!(double.gutter.width, 24);
        assert_eq!(double.thumb.width, 12);
        assert_eq!(double.thumb.height, 48);
    }

    #[test]
    fn a_one_row_pane_preserves_thumb_travel_and_clamps_drag() {
        let pane = Rect::new(0, 30, 100, 18);
        let pill = incident_pill(pane, 96, 501, 1, 0).unwrap();
        assert_eq!(pill.thumb.height, 12);
        let grab = 4;
        assert_eq!(pill.drag_row(20, grab, 500), 0);
        assert_eq!(pill.drag_row(34, grab, 500), 0);
        assert_eq!(pill.drag_row(37, grab, 500), 250);
        assert_eq!(pill.drag_row(40, grab, 500), 500);
        assert_eq!(pill.drag_row(62, grab, 500), 500);
    }

    #[test]
    fn hiding_incidents_gives_their_rows_and_gap_to_the_chart() {
        for (width, height, dpi) in [(624, 441, 96), (624, 250, 96), (608, 386, 192)] {
            let shown = layout(width, height, dpi, PanelMode::Incidents);
            let hidden = layout(width, height, dpi, PanelMode::Hidden);
            assert_tidy(&hidden, width, height);
            assert_eq!(hidden.incident_capacity, 0);
            assert_eq!(hidden.incident_body.height, 0);
            assert_eq!(
                hidden.chart.height - shown.chart.height,
                shown.incident_body.height + scale(GAP, dpi)
            );
            assert_eq!(
                hidden.hairline.y - (hidden.chart.y + hidden.chart.height),
                scale(GAP, dpi)
            );
            assert_eq!(hidden.hairline, shown.hairline);
            assert_eq!(hidden.status, shown.status);
            assert_eq!(hidden.loss, shown.loss);
        }
    }

    #[test]
    fn chart_has_ninety_dips_at_both_native_client_minima() {
        for (dpi, incidents, hidden) in [(96, 185, 161), (192, 369, 321)] {
            for (mode, minimum) in [
                (PanelMode::Incidents, incidents),
                (PanelMode::Hidden, hidden),
            ] {
                assert_eq!(chart_min_client_height(dpi, mode), minimum);
                let at_min = layout(624, minimum, dpi, mode);
                assert_eq!(at_min.chart.height, scale(90, dpi));
                assert_eq!(
                    layout(624, minimum - 1, dpi, mode).chart.height,
                    at_min.chart.height - 1
                );
            }
        }
    }

    #[test]
    fn tiny_and_degenerate_sizes_never_go_negative() {
        for &(width, height, dpi) in &[
            (0, 0, 96),
            (1, 1, 96),
            (50, 50, 96),
            (200, 100, 288),
            (-5, -5, 96),
            (640, 60, 96),
        ] {
            for mode in [PanelMode::Incidents, PanelMode::Hidden] {
                let rects = all(&layout(width, height, dpi, mode));
                for (index, rect) in rects.iter().enumerate() {
                    assert!(rect.width >= 0 && rect.height >= 0);
                    assert!(rects[index + 1..].iter().all(|other| !overlap(rect, other)));
                }
            }
            for rows in &[0usize, 1, 9] {
                for rect in all_settings(&settings_layout(width, height, dpi, *rows)) {
                    assert!(
                        rect.width >= 0 && rect.height >= 0,
                        "{:?} at {}x{}",
                        rect,
                        width,
                        height
                    );
                }
            }
            let clipped = layout(624, 90, 96, PanelMode::Incidents);
            assert_tidy(&clipped, 624, 90);
            assert_eq!(clipped.incident_capacity, 0);
        }
    }
}
