//! The Win32 shell: main window, its child controls, the chart's host
//! window, the settings panel, the polling timer and the tray wiring.
//! Everything that can be decided without a window lives in `engine`,
//! `chart_model`, `ui_layout`, `ui_theme`, `settings` and `tray`.
//!
//! Every control that carries information is a real window with text, so
//! `WM_GETTEXT` and screen readers can read it; the shell only draws that
//! text itself (owner-draw) so that the whole window can follow the theme.
//!
//! Re-entrancy: USER32 calls such as `SetWindowTextW`, `SetWindowPos`,
//! `ShellExecuteW` and `TrackPopupMenu` call back into the window procedures
//! before they return. `State` therefore sits in a `RefCell` that is only
//! ever borrowed through `Shell::with_state`, whose closure must not call
//! into USER32; a nested borrow is skipped instead of panicking.

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Duration, Local};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::net::IpAddr;
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{
    COLORREF, CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, CreateSolidBrush,
    DC_BRUSH, DC_PEN, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawFocusRect, DrawTextW, Ellipse, EndPaint, FW_NORMAL, FillRect, FrameRect, GetDC,
    GetStockObject, GetTextExtentPoint32W, GetTextFaceW, HBRUSH, HDC, HFONT, InvalidateRect,
    LineTo, MoveToEx, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RDW_ALLCHILDREN, RDW_ERASE,
    RDW_INVALIDATE, RedrawWindow, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetDCBrushColor,
    SetDCPenColor, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETCUEBANNER, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED,
    SetScrollInfo, TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH,
    TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetCapture, GetFocus, IsWindowEnabled, ReleaseCapture,
    SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_DOWN,
    VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_UP,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
    RemoveWindowSubclass, SIGDN_FILESYSPATH, SetWindowSubclass, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use crate::chart_d2d::{ChartFrame, ChartRenderer, PillRenderer};
use crate::chart_model::{self, Bar, OutageSpan, SCALE_LABELS, SCALE_TOPS, TIME_RANGES, TimeText};
use crate::engine::{self, Engine, MAX_PROBES, Outage, SampleEvents};
use crate::settings;
use crate::startup::{self, StartupState};
use crate::tray::{self, MenuCommand, Tray, TrayEvent};
use crate::ui_layout::{
    self, IncidentPill, MAX_ADDRESS_ROWS, MAX_RULES, PanelMode, RANGE_COUNT, ROW_HEIGHT, Rect,
    SCALE_COUNT,
};
use crate::ui_locale::LocaleTimes;
use crate::ui_theme::{self, Theme};
use crate::utils;

const WINDOW_TITLE: PCWSTR = w!("Connection Tracker");
const MAIN_CLASS: PCWSTR = w!("ContracMainWindow");
const CHART_CLASS: PCWSTR = w!("ContracChart");
const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\Vivitap.Contrac.SingleInstance");
const SHOW_EXISTING_MESSAGE: PCWSTR = w!("Vivitap.Contrac.Show");

/// Holds the per-user single-instance mutex for the lifetime of the process.
pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid mutex handle owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn show_existing_message() -> u32 {
    // SAFETY: `SHOW_EXISTING_MESSAGE` is a NUL-terminated static UTF-16 string.
    unsafe { RegisterWindowMessageW(SHOW_EXISTING_MESSAGE) }
}

/// Ensures only one instance runs per user session. If another instance is
/// already running, signals it to restore and focus its main window and
/// returns `None` so this process can exit cleanly.
pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    // SAFETY: `SINGLE_INSTANCE_MUTEX` and `MAIN_CLASS` are NUL-terminated static
    // UTF-16 strings; `CreateMutexW` returns a handle we either close on duplicate
    // or transfer to `SingleInstanceGuard`.
    unsafe {
        let handle = match CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX) {
            Ok(handle) => handle,
            // If mutex creation unexpectedly fails, allow launching rather than silently dying.
            Err(_) => return Some(SingleInstanceGuard(HANDLE::default())),
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let existing = FindWindowW(MAIN_CLASS, PCWSTR::null()).unwrap_or_default();
            if !existing.is_invalid() {
                let mut pid = 0u32;
                let _ = GetWindowThreadProcessId(existing, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                let msg = show_existing_message();
                if msg != 0 {
                    let _ = PostMessageW(Some(existing), msg, WPARAM(0), LPARAM(0));
                }
            }
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

const POLL_TIMER_ID: usize = 1;
const POLL_MILLIS: u32 = 300;
const GRAPH_REFRESH_MILLIS: u64 = 250;
// SPI_GETWHEELSCROLLLINES uses UINT_MAX to mean one page per notch.
const WHEEL_PAGESCROLL: u32 = u32::MAX;

// Control identifiers. `IsDialogMessageW` sends IDOK (1) for Enter and
// IDCANCEL (2) for Esc as WM_COMMAND, so real controls start well above.
const ID_ENTER: usize = 1;
const ID_ESCAPE: usize = 2;
const ID_RANGE_FIRST: usize = 201;
const ID_SCALE_FIRST: usize = 211;
const ID_MORE: usize = 220;
/// Opens the settings panel. Not a control: the menu item sends it, and so
/// can a test, as WM_COMMAND.
const ID_SETTINGS: usize = 230;
/// Closes the settings panel: the arrow at its top left.
const ID_BACK: usize = 231;
const ID_RESTORE: usize = 232;
const ID_CHANGE: usize = 233;
const ID_ADD: usize = 234;
const ID_STARTUP_TOGGLE: usize = 235;
const ID_TRAY_TOGGLE: usize = 236;
const ID_RESET_SETTINGS: usize = 237;
const ID_MESSAGES: u16 = 238;
const ID_INCIDENT_TOGGLE: usize = 239;
/// The field a new address is typed into.
const ID_FIELD: usize = 241;
/// One per address row: takes that address off the list.
const ID_REMOVE_FIRST: usize = 251;

// Popup menu commands.
const MENU_EXPORT: usize = 1;
const MENU_OPEN_LOGS: usize = 2;
const MENU_RESET: usize = 3;
const MENU_SETTINGS: usize = 4;
const MENU_MESSAGES: usize = 5;

/// What the "more actions" button shows. Its window text is words, for
/// screen readers; the glyph is only drawn.
const MORE_GLYPH: &str = "\u{22EF}";
const MORE_NAME: &str = "More actions";

/// The settings panel's way back to the chart, named the same way.
const BACK_GLYPH: &str = "\u{2190}";
const BACK_NAME: &str = "Back to the chart";
const REMOVE_GLYPH: &str = "\u{00D7}";
const ADD_CUE: PCWSTR = w!("Add an address");
const LOCAL_TAG: &str = "local";
const LOCAL_NAME: &str = "does not count toward outages or latency";
const LOCAL_TIP: &str = "Local addresses are shown here but don't count toward outages or latency.";
const FOLDER_NOT_WRITABLE: &str = "Can't write to that folder.";

// Static control styles; the crate has no constants for them. SS_NOTIFY
// makes a static take the pointer, which a tooltip on it needs.
const SS_OWNERDRAW: u32 = 0x000D;
const SS_NOTIFY: u32 = 0x0100;

const TEXT_FACE: PCWSTR = w!("Segoe UI");
/// Faces for times and durations, best first. The last is always installed.
const MONO_FACES: [PCWSTR; 2] = [w!("Cascadia Mono"), w!("Consolas")];
const TEXT_FONT_DIPS: i32 = 12;
/// Height of an address field's edit control, inside its outline.
const FIELD_TEXT_DIPS: i32 = 18;
const FIELD_INSET_DIPS: i32 = 8;
/// Space between the edge of "Restore defaults" and its words.
const BUTTON_INSET_DIPS: i32 = 6;
/// Space between an outage's time and its duration.
const ROW_COLUMN_GAP_DIPS: i32 = 16;
const STATUS_MARK_DIPS: i32 = 8;

const CAPTION_STATUS: usize = 0;
const CAPTION_LOSS: usize = 1;
const CAPTION_OUTAGES: usize = 2;
const CAPTION_COUNT: usize = 3;

#[derive(Clone, Copy)]
struct Controls {
    main: HWND,
    ranges: [HWND; RANGE_COUNT],
    scales: [HWND; SCALE_COUNT],
    more: HWND,
    /// "ms", after the scale choices.
    unit: HWND,
    chart: HWND,
    outages: HWND,
    // The settings panel.
    back: HWND,
    title: HWND,
    reset_settings: HWND,
    probes_caption: HWND,
    addresses: [HWND; MAX_ADDRESS_ROWS],
    states: [HWND; MAX_ADDRESS_ROWS],
    removes: [HWND; MAX_ADDRESS_ROWS],
    probe_scrollbar: HWND,
    /// Where a new address is typed.
    field: HWND,
    add: HWND,
    /// What is wrong with the address that was typed.
    hint: HWND,
    restore: HWND,
    folder_caption: HWND,
    folder: HWND,
    change: HWND,
    /// What is wrong with the folder that was chosen.
    folder_hint: HWND,
    incident_checkbox: HWND,
    startup_caption: HWND,
    startup_checkbox: HWND,
    tray_checkbox: HWND,
    startup_hint: HWND,
    status: HWND,
    loss: HWND,
    /// The one tooltip window, or nothing if it could not be made.
    tips: HWND,
}

impl Controls {
    /// Every button the shell draws.
    fn buttons(&self) -> Vec<HWND> {
        let mut buttons = vec![
            self.more,
            self.back,
            self.reset_settings,
            self.add,
            self.restore,
            self.change,
            self.incident_checkbox,
            self.startup_checkbox,
            self.tray_checkbox,
        ];
        buttons.extend_from_slice(&self.ranges);
        buttons.extend_from_slice(&self.scales);
        buttons.extend_from_slice(&self.removes);
        buttons
    }

    /// Whether `hwnd` is one of the buttons Enter should press.
    fn is_button(&self, hwnd: HWND) -> bool {
        self.buttons().contains(&hwnd)
    }

    /// What is on show while the chart is, apart from the rows under it.
    fn chart_view(&self) -> Vec<HWND> {
        let mut controls = vec![self.unit, self.more, self.chart, self.status, self.loss];
        controls.extend_from_slice(&self.ranges);
        controls.extend_from_slice(&self.scales);
        controls
    }
}

/// One address in the settings panel's list, as it is drawn.
#[derive(Debug, PartialEq, Clone)]
struct AddressView {
    address: IpAddr,
    /// A local address is tagged: it does not count while the list has an
    /// internet address.
    local: bool,
    /// What its latest probe came to: `None` before the first result,
    /// `Some(None)` for a timeout.
    result: Option<Option<u16>>,
}

impl AddressView {
    fn state_text(&self) -> String {
        match self.result {
            None => "checking".to_string(),
            Some(None) => "no reply".to_string(),
            Some(Some(rtt)) => format!("{} ms", rtt),
        }
    }
}

#[derive(Clone, Copy)]
struct Fonts {
    text: HFONT,
    mono: HFONT,
    back: HFONT,
}

impl Fonts {
    fn create(window: HWND, dpi: u32) -> Fonts {
        let font = |face: PCWSTR, dips| {
            // SAFETY: `face` is a NUL-terminated static UTF-16 font family name.
            unsafe {
                CreateFontW(
                    -ui_layout::scale(dips, dpi),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    face,
                )
            }
        };
        // CreateFontW never fails for a missing face, it substitutes one, so
        // ask a DC which face each candidate really selects.
        let mut mono = HFONT::default();
        // SAFETY: `window` is a valid HWND or null for the screen; the DC is released before returning,
        // `previous` is restored before deleting unused fonts, and `face` is a static PCWSTR.
        unsafe {
            let dc = GetDC(Some(window));
            for (index, face) in MONO_FACES.iter().enumerate() {
                mono = font(*face, TEXT_FONT_DIPS);
                let previous = SelectObject(dc, mono.into());
                let mut name = [0u16; 64];
                let length = GetTextFaceW(dc, Some(&mut name)).max(1) as usize - 1;
                SelectObject(dc, previous);
                let selected = String::from_utf16_lossy(&name[..length.min(name.len())]);
                if face.to_string().is_ok_and(|wanted| wanted == selected)
                    || index + 1 == MONO_FACES.len()
                {
                    break;
                }
                let _ = DeleteObject(mono.into());
            }
            ReleaseDC(Some(window), dc);
        }
        Fonts {
            text: font(TEXT_FACE, TEXT_FONT_DIPS),
            mono,
            back: font(TEXT_FACE, 17),
        }
    }

    fn delete(self) {
        // SAFETY: These owned HFONT handles are no longer selected into any DC.
        unsafe {
            let _ = DeleteObject(self.text.into());
            let _ = DeleteObject(self.mono.into());
            let _ = DeleteObject(self.back.into());
        }
    }
}

const INCIDENT_STARTUP_ROWS: usize = 2;

#[derive(Debug, PartialEq, Clone)]
enum IncidentRow {
    Startup(String),
    Outage {
        when: String,
        duration: String,
        emphasized: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum ScrollAnchor {
    Header(usize),
    Incident(u64),
}

#[derive(Default, Debug, PartialEq, Eq)]
enum IncidentPosition {
    #[default]
    FollowLatest,
    Inspecting(ScrollAnchor),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IncidentPage {
    total_rows: usize,
    visible: usize,
    top: usize,
}

impl IncidentPage {
    fn bottom(self) -> usize {
        self.total_rows.saturating_sub(self.visible)
    }

    fn pill(self, pane: Rect, dpi: u32) -> Option<IncidentPill> {
        ui_layout::incident_pill(pane, dpi, self.total_rows, self.visible, self.top)
    }
}

#[derive(Clone, Copy)]
struct PillDrag {
    grab: i32,
    last_y: i32,
}

#[derive(Default)]
struct IncidentViewport {
    visual_page: Cell<Option<IncidentPage>>,
    wheel: Cell<i32>,
    hover: Cell<bool>,
    drag: Cell<Option<PillDrag>>,
}

impl IncidentViewport {
    fn leave(&self) {
        self.visual_page.set(None);
        self.wheel.set(0);
        self.hover.set(false);
        self.drag.set(None);
    }

    fn input_page(&self) -> Option<IncidentPage> {
        self.visual_page.get().filter(|page| page.bottom() > 0)
    }

    fn grew(&self, visible: usize) -> bool {
        self.visual_page
            .get()
            .is_some_and(|page| visible > page.visible)
    }

    fn needs_sync(&self, page: IncidentPage) -> bool {
        self.visual_page.replace(Some(page)) != Some(page)
    }
}

fn incident_key_target(page: IncidentPage, key: VIRTUAL_KEY) -> Option<usize> {
    Some(match key {
        VK_UP => page.top.saturating_sub(1),
        VK_DOWN => (page.top + 1).min(page.bottom()),
        VK_PRIOR => page.top.saturating_sub(page.visible),
        VK_NEXT => (page.top + page.visible).min(page.bottom()),
        VK_HOME => 0,
        VK_END => page.bottom(),
        _ => return None,
    })
}

fn incident_dialog_code(keydown: Option<WPARAM>) -> LRESULT {
    let wants_key = keydown.is_some_and(|key| {
        matches!(
            VIRTUAL_KEY(key.0 as u16),
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
        )
    });
    LRESULT((DLGC_WANTARROWS | if wants_key { DLGC_WANTMESSAGE } else { 0 }) as isize)
}

fn incident_panel_mode(shown: bool) -> PanelMode {
    if shown {
        PanelMode::Incidents
    } else {
        PanelMode::Hidden
    }
}

fn incident_pane_visible(settings_shown: bool, capacity: usize) -> bool {
    !settings_shown && capacity > 0
}

fn incident_focus_redirect(pane: HWND, active: HWND, remembered: HWND) -> (bool, bool) {
    (active == pane, active == pane || remembered == pane)
}

fn incident_start_line(date: &str, time: &str) -> String {
    format!("Started on {date} {time}")
}

fn incident_rows_top(top: i32, bottom: i32, row_count: usize, row_height: i32) -> i32 {
    (bottom - row_count as i32 * row_height).max(top)
}

impl IncidentPosition {
    fn reconcile(
        &mut self,
        first: u64,
        total_rows: usize,
        visible: usize,
        grew: bool,
    ) -> IncidentPage {
        let mut page = IncidentPage {
            total_rows,
            visible,
            top: 0,
        };
        let bottom = page.bottom();
        page.top = match self {
            Self::FollowLatest => bottom,
            Self::Inspecting(anchor) => {
                let row = match *anchor {
                    ScrollAnchor::Header(row) => row as u64,
                    ScrollAnchor::Incident(seq) => {
                        seq.saturating_sub(first) + INCIDENT_STARTUP_ROWS as u64
                    }
                };
                let top = row.min(bottom as u64) as usize;
                if grew && top == bottom {
                    *self = Self::FollowLatest;
                }
                top
            }
        };
        page
    }

    fn select(&mut self, first: u64, page: IncidentPage, top: usize) {
        *self = if top >= page.bottom() {
            Self::FollowLatest
        } else if top < INCIDENT_STARTUP_ROWS {
            Self::Inspecting(ScrollAnchor::Header(top))
        } else {
            Self::Inspecting(ScrollAnchor::Incident(
                first + (top - INCIDENT_STARTUP_ROWS) as u64,
            ))
        };
    }
}

fn wheel_target(page: IncidentPage, remainder: &mut i32, delta: i32, lines: usize) -> usize {
    let bottom = page.bottom();
    if page.visible == 0
        || bottom == 0
        || lines == 0
        || (page.top == 0 && delta > 0)
        || (page.top == bottom && delta < 0)
    {
        *remainder = 0;
        return page.top;
    }
    let delta = *remainder + delta;
    let notch = WHEEL_DELTA as i32;
    let steps = delta / notch;
    *remainder = delta % notch;
    let distance = (steps.unsigned_abs() as usize).saturating_mul(lines);
    let top = if steps > 0 {
        page.top.saturating_sub(distance)
    } else {
        page.top.saturating_add(distance).min(bottom)
    };
    if (top == 0 && delta > 0) || (top == bottom && delta < 0) {
        *remainder = 0;
    }
    top
}

fn format_incident_rows(
    startup: &[String; INCIDENT_STARTUP_ROWS],
    outages: &[Outage],
    page: IncidentPage,
    now: DateTime<Local>,
    window_start: DateTime<Local>,
    window_end: DateTime<Local>,
) -> Vec<IncidentRow> {
    (page.top..page.total_rows.min(page.top + page.visible))
        .map(|row| {
            if let Some(line) = startup.get(row) {
                IncidentRow::Startup(line.clone())
            } else {
                let outage = &outages[row - INCIDENT_STARTUP_ROWS];
                IncidentRow::Outage {
                    when: outage.start_text(now, &LocaleTimes),
                    duration: outage.duration_text(),
                    emphasized: row + 1 == page.total_rows
                        && outage.start < window_end
                        && outage.end >= window_start
                        && outage.end >= outage.start,
                }
            }
        })
        .collect()
}

fn replace_incident_rows(current: &mut Vec<IncidentRow>, rows: Vec<IncidentRow>) -> Option<String> {
    if *current == rows {
        return None;
    }
    let caption = rows
        .iter()
        .map(|row| match row {
            IncidentRow::Startup(line) => line.clone(),
            IncidentRow::Outage { when, duration, .. } => format!("{when}   {duration}"),
        })
        .collect::<Vec<_>>()
        .join("\r\n");
    *current = rows;
    Some(caption)
}

struct State {
    engine: Engine,
    /// Top of the latency scale as saved (see `chart_model::scale_bounds`).
    top: u16,
    /// Where the logs go; `None` is the Documents folder.
    log_folder: Option<PathBuf>,
    /// Whether to start hidden in the system tray without showing the main window.
    start_minimized: bool,
    /// Saved window placement loaded at startup, if any.
    initial_placement: Option<settings::WindowPlacement>,
    /// Current OS run-at-startup state.
    startup_state: StartupState,
    range_index: usize,
    bucket_seconds: u32,
    chart_width: u32,
    last_full_update: Instant,
    bars: Vec<Bar>,
    outage_spans: Vec<OutageSpan>,
    window_end: DateTime<Local>,
    hover: Option<(i32, i32)>,
    tracking_mouse: bool,
    renderer: Option<ChartRenderer>,
    render_failed: bool,
    incident_position: IncidentPosition,
    incident_startup: [String; INCIDENT_STARTUP_ROWS],
    rows: Vec<IncidentRow>,
    offline: bool,
    captions: [String; CAPTION_COUNT],
    dpi: u32,
}

struct Shell {
    controls: Controls,
    tray: Tray,
    taskbar_created: u32,
    show_existing: u32,
    /// The child that had the keyboard focus when the window was last
    /// deactivated. Only dialogs restore it on their own.
    last_focus: Cell<HWND>,
    show_incident_log: Cell<bool>,
    problem_alerts: ProblemAlerts,
    panic_reported: Cell<bool>,
    // Read while drawing, when `state` may be borrowed further up the stack.
    dark: Cell<bool>,
    fonts: Cell<Fonts>,
    hairline: Cell<Rect>,
    settings_shown: Cell<bool>,
    chart_layout: Cell<Option<ui_layout::Layout>>,
    incident_viewport: IncidentViewport,
    pill_renderer: RefCell<PillRenderer>,
    pill_render_failed: Cell<bool>,
    /// The settings panel's one-pixel lines, drawn by the main window.
    rules: Cell<[Rect; MAX_RULES]>,
    /// The outline of the field for a new address, drawn by the main window.
    field_frame: Cell<Rect>,
    /// Whether that field holds text that could not be added.
    field_invalid: Cell<bool>,
    /// The settings panel's address rows as they are on show. Borrowed only
    /// for as long as it takes to copy from or replace.
    address_views: RefCell<Vec<AddressView>>,
    /// First probe index currently shown in slot 0 of the Settings probe list.
    probe_scroll: Cell<usize>,
    /// Number of probe rows currently visible in the Settings probe list.
    probe_visible_rows: Cell<usize>,
    /// The button the pointer is over.
    hot: Cell<HWND>,
    /// Whether the window is hidden in the notification area. Nothing is
    /// drawn then, so nothing is kept ready for drawing either.
    hidden: Cell<bool>,
    /// Whether the window was maximized before hiding/closing.
    was_maximized: Cell<bool>,
    /// Enabled once initial startup placement has been applied.
    ready_to_save_placement: Cell<bool>,
    /// Last window placement written to the registry, to avoid redundant writes.
    last_saved_placement: Cell<Option<settings::WindowPlacement>>,
    taskbar_light: Cell<bool>,
    /// The notification-area icon on show: its resource number (0 for the
    /// program's own icon) and its handle, which is ours to destroy.
    tray_icon: Cell<(u16, HICON)>,
    state: RefCell<State>,
}

thread_local! {
    /// The one shell of this (UI) thread. Window procedures have no other way
    /// to reach it that survives a message arriving during window creation.
    static SHELL: RefCell<Option<Rc<Shell>>> = const { RefCell::new(None) };
}

fn shell() -> Option<Rc<Shell>> {
    SHELL.with(|slot| slot.try_borrow().ok().and_then(|shell| shell.clone()))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn debug_line(message: &str) {
    let line = format!("{message}\r\n");
    let text = if line.contains('\0') {
        wide(&line.replace('\0', "\\0"))
    } else {
        wide(&line)
    };
    // SAFETY: `text` is a NUL-terminated UTF-16 buffer live for the call.
    unsafe { OutputDebugStringW(PCWSTR(text.as_ptr())) };
}

const PROBLEM_ALERT_LIMIT: usize = 32;
const PROBLEM_REPEAT_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

struct ProblemAlerts {
    /// `None` once the tray icon is registered.
    pending_problem_alerts: RefCell<Option<VecDeque<String>>>,
    recent_attempts: RefCell<VecDeque<(String, Instant)>>,
}

impl ProblemAlerts {
    fn new() -> Self {
        Self {
            pending_problem_alerts: RefCell::new(Some(VecDeque::new())),
            recent_attempts: RefCell::new(VecDeque::new()),
        }
    }

    fn report(&self, message: &str, now: Instant, send: impl FnOnce(&str)) {
        let body = tray::problem_body_text(message);
        if body.is_empty() {
            return;
        }
        if let Some(pending) = self.pending_problem_alerts.borrow_mut().as_mut() {
            if !pending.iter().any(|queued| queued == body) {
                if pending.len() == PROBLEM_ALERT_LIMIT {
                    pending.pop_front();
                }
                pending.push_back(body.to_owned());
            }
            return;
        }
        // Record even failed attempts and release the borrow before the shell call re-enters.
        if self.record_attempt(body, now) {
            send(body);
        }
    }

    fn record_attempt(&self, body: &str, now: Instant) -> bool {
        let mut recent = self.recent_attempts.borrow_mut();
        recent
            .retain(|(_, sent_at)| now.saturating_duration_since(*sent_at) < PROBLEM_REPEAT_WINDOW);
        if recent.iter().any(|(sent, _)| sent == body) {
            return false;
        }
        if recent.len() == PROBLEM_ALERT_LIMIT {
            recent.pop_front();
        }
        recent.push_back((body.to_owned(), now));
        true
    }

    fn finish_registration(&self, added: bool, mut send: impl FnMut(&str)) {
        if added {
            let pending = self.pending_problem_alerts.take();
            for body in pending.into_iter().flatten() {
                self.report(&body, Instant::now(), &mut send);
            }
        }
    }
}

fn low_word(value: usize) -> u32 {
    (value & 0xffff) as u32
}

fn high_word(value: usize) -> u32 {
    ((value >> 16) & 0xffff) as u32
}

/// `0xRRGGBB` to GDI's `0x00BBGGRR`.
fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff))
}

/// What a screen reader is told an address row is: the address, and for a
/// local one what the tooltip says. The row itself is drawn from its view.
fn address_name(address: &str, local: bool) -> String {
    if local {
        format!("{}, {}, {}", address, LOCAL_TAG, LOCAL_NAME)
    } else {
        address.to_string()
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let text = wide(text);
    // SAFETY: `text` is a NUL-terminated UTF-16 buffer alive for the call.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(text.as_ptr()));
    }
}

fn paint_focus(dc: HDC, rect: &RECT) {
    // SAFETY: The caller supplies a valid paint DC and a live rectangle.
    unsafe {
        SetTextColor(dc, COLORREF(0));
        SetBkColor(dc, COLORREF(0x00FF_FFFF));
        let _ = DrawFocusRect(dc, rect);
    }
}

fn get_text(hwnd: HWND) -> String {
    // SAFETY: `text` is allocated with `GetWindowTextLengthW(hwnd) + 1` UTF-16 units.
    unsafe {
        let mut text = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let length = GetWindowTextW(hwnd, &mut text).max(0) as usize;
        String::from_utf16_lossy(&text[..length.min(text.len())])
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: `InvalidateRect` accepts any HWND and null rect to invalidate the client area.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn show(hwnd: HWND, visible: bool) {
    // SAFETY: `ShowWindow` is a safe Win32 call for any window handle.
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE });
    }
}

fn place(hwnd: HWND, rect: &Rect) {
    // SAFETY: `SetWindowPos` takes only integer coordinates and flags.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            // Without SWP_NOCOPYBITS Windows moves a control by copying its old
            // pixels. Controls that move and change size together, past one
            // another, then leave fragments of text and frames behind.
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
        );
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a live stack `RECT` out-parameter.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: `GetDpiForWindow` returns 0 if `hwnd` is invalid, which we fall back from.
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => USER_DEFAULT_SCREEN_DPI,
        dpi => dpi,
    }
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

fn registry() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

fn to_rect(rect: &Rect) -> RECT {
    RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width,
        bottom: rect.y + rect.height,
    }
}

/// Fills with a colour through the DC's own brush, so there is no brush
/// object to keep alive or delete.
fn fill(dc: HDC, rect: &RECT, rgb: u32) {
    // SAFETY: `dc` is a valid GDI device context from paint/draw callbacks and `rect` is live.
    unsafe {
        SetDCBrushColor(dc, colorref(rgb));
        FillRect(dc, rect, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}

fn draw_text(dc: HDC, text: &str, mut rect: RECT, rgb: u32, format: DRAW_TEXT_FORMAT) {
    // An empty vector's pointer is not one DrawTextW may read from, and with
    // an ellipsis asked for it reads before it looks at the length.
    if text.is_empty() {
        return;
    }
    let mut text: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `dc` is a valid GDI device context; `text` is non-empty and `rect` is live.
    unsafe {
        SetTextColor(dc, colorref(rgb));
        DrawTextW(
            dc,
            &mut text,
            &mut rect,
            format | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
}

fn text_width(dc: HDC, text: &str) -> i32 {
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    // SAFETY: `dc` is a valid GDI device context; `text` and `size` are live for the call.
    unsafe {
        let _ = GetTextExtentPoint32W(dc, &text, &mut size);
    }
    size.cx
}

fn create_child(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: u32,
    id: usize,
) -> Result<HWND> {
    let text = wide(text);
    // SAFETY: `class` is a static NUL-terminated class name, `text` is NUL-terminated and live,
    // and `parent`/`instance` are valid handles from window creation.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(text.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | style),
            0,
            0,
            0,
            0,
            Some(parent),
            // For a child window this parameter is its control identifier.
            Some(HMENU(id as *mut c_void)),
            Some(instance),
            None,
        )
    }
    .context("Failed to create a control")?;
    Ok(hwnd)
}

fn create_controls(main: HWND, instance: HINSTANCE) -> Result<Controls> {
    let visible = WS_VISIBLE.0;
    let stop = WS_TABSTOP.0 | WS_GROUP.0;
    let button = |text: &str, style: u32, id: usize| {
        create_child(
            main,
            instance,
            w!("BUTTON"),
            text,
            BS_OWNERDRAW as u32 | style,
            id,
        )
    };
    let label = |text: &str, style: u32| {
        create_child(
            main,
            instance,
            w!("STATIC"),
            text,
            SS_OWNERDRAW | WS_GROUP.0 | style,
            0,
        )
    };

    // Creation order is the Tab order: the range choices, the scale choices,
    // "more actions", then the settings panel when it is open. Within the
    // two sets of choices only the first is a tab stop: WS_GROUP on it makes
    // the arrow keys move among the rest.
    let mut ranges = [HWND::default(); RANGE_COUNT];
    for (index, control) in ranges.iter_mut().enumerate() {
        let first = if index == 0 { stop } else { 0 };
        *control = button(
            TIME_RANGES[index].label,
            visible | first,
            ID_RANGE_FIRST + index,
        )?;
    }
    let mut scales = [HWND::default(); SCALE_COUNT];
    for (index, control) in scales.iter_mut().enumerate() {
        let first = if index == 0 { stop } else { 0 };
        *control = button(SCALE_LABELS[index], visible | first, ID_SCALE_FIRST + index)?;
    }
    let more = create_child(
        main,
        instance,
        w!("BUTTON"),
        MORE_NAME,
        BS_OWNERDRAW as u32 | visible | stop,
        ID_MORE,
    )?;
    let unit = label("ms", visible)?;
    // The pointer is all the chart responds to, so it takes no focus.
    let chart = create_child(
        main,
        instance,
        CHART_CLASS,
        "Latency chart",
        visible | WS_GROUP.0,
        0,
    )?;
    let outages = label("", SS_NOTIFY | WS_TABSTOP.0)?;

    // The settings panel, again in Tab order: the way back, the field for a
    // new address and its button, the rows' buttons from the top, "Restore
    // defaults", "Change", then the checkboxes. Each is its own tab stop.
    let back = button(BACK_NAME, stop, ID_BACK)?;
    // No border style: the main window draws the outline, in the theme.
    let field = create_child(
        main,
        instance,
        w!("EDIT"),
        "",
        ES_AUTOHSCROLL as u32 | stop,
        ID_FIELD,
    )?;
    // Shown while the field is empty, focused or not.
    // SAFETY: `field` is a valid EDIT control and `ADD_CUE` is a static NUL-terminated UTF-16 string.
    unsafe {
        SendMessageW(
            field,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(ADD_CUE.as_ptr() as isize)),
        );
    }
    let add = button("Add", stop, ID_ADD)?;
    let mut removes = [HWND::default(); MAX_ADDRESS_ROWS];
    for (index, control) in removes.iter_mut().enumerate() {
        *control = button("Remove", stop, ID_REMOVE_FIRST + index)?;
    }
    let restore = button("Restore defaults", stop, ID_RESTORE)?;
    let change = button("Change", stop, ID_CHANGE)?;
    let incident_checkbox = button("Show messages", stop, ID_INCIDENT_TOGGLE)?;
    let startup_checkbox = button("Start with Windows", stop, ID_STARTUP_TOGGLE)?;
    let tray_checkbox = button("Start in system tray", stop, ID_TRAY_TOGGLE)?;
    let reset_settings = button("Reset settings", stop, ID_RESET_SETTINGS)?;

    let title = label("Settings", 0)?;
    let probes_caption = label("Probe addresses", 0)?;
    let mut addresses = [HWND::default(); MAX_ADDRESS_ROWS];
    let mut states = [HWND::default(); MAX_ADDRESS_ROWS];
    for (address, state) in addresses.iter_mut().zip(states.iter_mut()) {
        *address = label("", SS_NOTIFY)?;
        *state = label("", SS_NOTIFY)?;
    }
    let probe_scrollbar = create_child(main, instance, w!("SCROLLBAR"), "", SBS_VERT as u32, 0)?;
    let hint = label("", 0)?;
    let folder_caption = label("Log folder", 0)?;
    let folder = label("", SS_NOTIFY)?;
    let folder_hint = label("", 0)?;
    let startup_caption = label("Startup", 0)?;
    let startup_hint = label("", 0)?;

    let status = label("", visible)?;
    let loss = label("", visible)?;

    // Never fatal: without it there are only no tooltips.
    // SAFETY: `TOOLTIPS_CLASSW` is a static class name and `main`/`instance` are valid handles.
    let tips = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(main),
            None,
            Some(instance),
            None,
        )
    }
    .unwrap_or_default();
    if !tips.is_invalid() {
        for control in std::iter::once(&folder)
            .chain(addresses.iter())
            .chain(states.iter())
        {
            let mut tool = tool_info(main, *control, std::ptr::null_mut());
            // An empty text: nothing is shown until there is something to say.
            let mut empty = [0u16; 1];
            tool.lpszText = windows::core::PWSTR(empty.as_mut_ptr());
            // SAFETY: `tool` and `empty` are live on the stack for the synchronous `SendMessageW`.
            unsafe {
                SendMessageW(
                    tips,
                    TTM_ADDTOOLW,
                    None,
                    Some(LPARAM(&tool as *const _ as isize)),
                );
            }
        }
    }

    Ok(Controls {
        main,
        ranges,
        scales,
        more,
        unit,
        chart,
        outages,
        back,
        title,
        reset_settings,
        probes_caption,
        addresses,
        states,
        removes,
        probe_scrollbar,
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
        status,
        loss,
        tips,
    })
}

/// A tooltip's description of the control it belongs to. The size leaves the
/// last member out: every version of the common controls accepts that.
fn tool_info(main: HWND, control: HWND, text: *mut u16) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: (std::mem::size_of::<TTTOOLINFOW>() - std::mem::size_of::<*mut c_void>()) as u32,
        // The tooltip watches the control's own pointer messages.
        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
        hwnd: main,
        uId: control.0 as usize,
        lpszText: windows::core::PWSTR(text),
        ..Default::default()
    }
}

const BUTTON_SUBCLASS_ID: usize = 1;
const INCIDENT_SUBCLASS_ID: usize = 1;

unsafe extern "system" fn incident_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Removing this callback from its own live subclass chain.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(incident_proc), id) };
    } else {
        match catch_unwind(AssertUnwindSafe(|| {
            shell().and_then(|shell| shell.on_incident_message(hwnd, msg, wparam, lparam))
        })) {
            Ok(Some(result)) => return result,
            Ok(None) => {}
            Err(_) => {
                if let Some(shell) = shell() {
                    shell.report_panic();
                }
            }
        }
    }
    // SAFETY: Called inside the subclass chain for these message parameters.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Tells the shell when the pointer comes over a button and when it leaves,
/// which the button itself only shows when Windows draws it.
unsafe extern "system" fn button_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_MOUSEMOVE || msg == WM_MOUSELEAVE {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(shell) = shell() {
                shell.on_button_pointer(hwnd, msg == WM_MOUSEMOVE);
            }
        }));
    }
    // SAFETY: called inside a window subclass installed by `SetWindowSubclass`.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Whether a file can be made in `folder`: makes one under a name nothing
/// else uses and deletes it again.
fn folder_is_writable(folder: &Path) -> bool {
    let name = format!("contrac-{}-{}.tmp", std::process::id(), now_nanos());
    let path = folder.join(name);
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .is_ok();
    if made {
        let _ = std::fs::remove_file(&path);
    }
    made
}

enum MenuEntry {
    Item {
        id: usize,
        label: &'static str,
        checked: bool,
    },
    Separator,
}

fn build_menu(entries: &[MenuEntry]) -> windows::core::Result<HMENU> {
    // SAFETY: `CreatePopupMenu` returns an owned HMENU; each `text` buffer is
    // NUL-terminated and live for its `AppendMenuW` call.
    unsafe {
        let menu = CreatePopupMenu()?;
        for entry in entries {
            let appended = match *entry {
                MenuEntry::Item { id, label, checked } => {
                    let text = wide(label);
                    let state = if checked { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(menu, MF_STRING | state, id, PCWSTR(text.as_ptr()))
                }
                MenuEntry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
            if let Err(error) = appended {
                let _ = DestroyMenu(menu);
                return Err(error);
            }
        }
        Ok(menu)
    }
}

/// Asks for a folder with the system's picker. `None` if the user cancels
/// or the picker cannot be shown. Modal: the window procedures keep running.
fn pick_folder(owner: HWND) -> Option<PathBuf> {
    // SAFETY: COM is initialized as STA in `run`; `name` is allocated by the shell
    // and freed with `CoTaskMemFree` before returning.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        // Cancelling is reported as an error.
        dialog.Show(Some(owner)).ok()?;
        let name = dialog
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let path = name.to_string().ok();
        // The caller owns the string the shell allocated.
        CoTaskMemFree(Some(name.0 as *const c_void));
        path.map(PathBuf::from)
    }
}

impl Shell {
    /// Runs `action` on the state unless the state is already in use further
    /// up the call stack. `action` must not call into USER32.
    fn with_state<R>(&self, action: impl FnOnce(&mut State) -> R) -> Option<R> {
        self.state
            .try_borrow_mut()
            .ok()
            .map(|mut state| action(&mut state))
    }

    fn theme(&self) -> &'static Theme {
        Theme::for_dark(self.dark.get())
    }

    fn dpi(&self) -> u32 {
        self.with_state(|state| state.dpi)
            .unwrap_or(USER_DEFAULT_SCREEN_DPI)
    }

    /// Moves the keyboard focus, but only inside a window the user is
    /// already working in: `SetFocus` would otherwise activate the window.
    fn focus(&self, hwnd: HWND) {
        self.last_focus.set(hwnd);
        // SAFETY: `GetActiveWindow` and `SetFocus` operate on UI-thread window handles.
        unsafe {
            if GetActiveWindow() == self.controls.main {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }

    // ----- text ---------------------------------------------------------

    fn app_log_write(&self, message: &str, problem: bool) {
        let entry = utils::log_entry(Local::now(), message);
        debug_line(entry.trim_start_matches("\r\n"));
        if problem {
            self.problem_alerts
                .report(message, Instant::now(), |body| self.notify_problem(body));
        }
    }

    fn notify_problem(&self, body: &str) {
        if !self.tray.notify_problem(body) {
            debug_line(&format!("Could not show the tray notification: {body}"));
        }
    }

    fn register_tray(&self) {
        let added = self.tray.add();
        if !added {
            debug_line("Could not register the tray icon; will retry when the taskbar is created.");
        }
        self.problem_alerts
            .finish_registration(added, |body| self.notify_problem(body));
    }

    /// Sets a control's text only when it differs from what is shown, so the
    /// timer does not repaint unchanged text.
    fn set_caption(&self, slot: usize, hwnd: HWND, text: &str) {
        let changed = self.with_state(|state| {
            if state.captions[slot] == text {
                false
            } else {
                state.captions[slot] = text.to_string();
                true
            }
        });
        if changed == Some(true) {
            set_text(hwnd, text);
            invalidate(hwnd);
        }
    }

    fn show_sample_events(&self, events: SampleEvents) {
        if let Some(line) = &events.log {
            self.app_log_write(line, false);
        }
        if let Some(message) = events.notification {
            self.tray.notify(message);
        }
        if let Some(line) = &events.problem {
            self.app_log_write(line, true);
        }
    }

    // ----- layout, fonts, theme -----------------------------------------

    fn layout(&self) {
        self.layout_window(false);
    }

    fn measure_chart_layout(&self, width: i32, height: i32) -> Option<(u32, ui_layout::Layout)> {
        let dpi = self.with_state(|state| state.dpi)?;
        let mode = incident_panel_mode(self.show_incident_log.get());
        Some((dpi, ui_layout::layout(width, height, dpi, mode)))
    }

    fn layout_window(&self, resized: bool) {
        let (width, height) = client_size(self.controls.main);
        let Some((dpi, layout)) = self.measure_chart_layout(width, height) else {
            return;
        };
        let settings = self.settings_shown.get();
        let incident_visible = incident_pane_visible(settings, layout.incident_capacity);
        self.chart_layout.set(Some(layout));
        self.hairline.set(layout.hairline);
        let controls = &self.controls;
        if !incident_visible {
            let fallback = if settings {
                controls.back
            } else {
                controls.more
            };
            show(fallback, true);
            self.move_focus_off_incidents(fallback);
            self.leave_incidents();
            show(controls.outages, false);
        }
        for (control, rect) in controls.ranges.iter().zip(layout.ranges.iter()) {
            place(*control, rect);
        }
        for (control, rect) in controls.scales.iter().zip(layout.scales.iter()) {
            place(*control, rect);
        }
        place(controls.unit, &layout.unit);
        place(controls.more, &layout.more);
        place(controls.chart, &layout.chart);
        place(controls.outages, &layout.incident_body);
        place(controls.status, &layout.status);
        place(controls.loss, &layout.loss);

        // The settings panel has the whole window to itself.
        let (address_rows, at_defaults) = self.address_list();
        let panel = ui_layout::settings_layout(width, height, dpi, address_rows);
        let max_scroll = address_rows.saturating_sub(panel.visible_rows);
        let prev_scroll = self.probe_scroll.get();
        let clamped_scroll = prev_scroll.min(max_scroll);
        let prev_visible = self.probe_visible_rows.replace(panel.visible_rows);
        self.probe_scroll.set(clamped_scroll);
        self.rules.set(panel.rules);
        self.field_frame.set(panel.field);
        place(controls.back, &panel.back);
        place(controls.title, &panel.title);
        place(controls.reset_settings, &panel.reset_settings);
        place(controls.probes_caption, &panel.probes_caption);
        for (index, row) in panel.rows.iter().enumerate() {
            place(controls.addresses[index], &row.address);
            place(controls.states[index], &row.state);
            place(controls.removes[index], &row.remove);
        }
        place(controls.probe_scrollbar, &panel.probe_scrollbar);
        place(controls.add, &panel.add);
        place(controls.hint, &panel.hint);
        // Its words line up with everything else at the left; its fill and
        // its focus mark reach a little into the margin around them.
        let inset = ui_layout::scale(BUTTON_INSET_DIPS, dpi);
        let restore = Rect {
            x: panel.restore.x - inset,
            width: panel.restore.width + inset,
            ..panel.restore
        };
        place(controls.restore, &restore);
        place(controls.folder_caption, &panel.folder_caption);
        place(controls.folder, &panel.folder);
        place(controls.change, &panel.change);
        place(controls.folder_hint, &panel.folder_hint);
        place(controls.incident_checkbox, &panel.incident_checkbox);
        place(controls.startup_caption, &panel.startup_caption);
        place(controls.startup_checkbox, &panel.startup_checkbox);
        place(controls.tray_checkbox, &panel.tray_checkbox);
        place(controls.startup_hint, &panel.startup_hint);
        let s = |dips: i32| ui_layout::scale(dips, dpi);
        // The edit control sits inside the outline, centred vertically.
        let frame = &panel.field;
        let text_height = s(FIELD_TEXT_DIPS).min((frame.height - 2).max(0));
        let inner = Rect {
            x: frame.x + s(FIELD_INSET_DIPS),
            y: frame.y + (frame.height - text_height) / 2,
            width: (frame.width - 2 * s(FIELD_INSET_DIPS)).max(0),
            height: text_height,
        };
        place(controls.field, &inner);

        for control in controls.chart_view() {
            show(control, !settings);
        }
        self.update_incidents(Local::now(), layout, resized);
        show(controls.outages, incident_visible);
        let always = [
            controls.back,
            controls.title,
            controls.reset_settings,
            controls.probes_caption,
            controls.field,
            controls.add,
            controls.hint,
            controls.folder_caption,
            controls.folder,
            controls.change,
            controls.folder_hint,
            controls.incident_checkbox,
            controls.startup_caption,
            controls.startup_checkbox,
            controls.tray_checkbox,
            controls.startup_hint,
        ];
        for control in always.iter() {
            show(*control, settings);
        }
        for index in 0..MAX_ADDRESS_ROWS {
            let used = settings && index < panel.visible_rows;
            show(controls.addresses[index], used);
            show(controls.states[index], used);
            show(controls.removes[index], used);
        }
        let scrollable = settings && panel.probe_scrollbar.width > 0;
        show(controls.probe_scrollbar, scrollable);
        if scrollable {
            self.update_probe_scrollbar(address_rows, panel.visible_rows);
        }
        if settings && (clamped_scroll != prev_scroll || panel.visible_rows != prev_visible) {
            self.sync_address_slots();
        }
        // Only when there is something to restore.
        show(controls.restore, settings && !at_defaults);
        // One full repaint after everything has moved: the gaps between
        // controls are erased and every control redraws at its new place.
        self.redraw_all();
    }

    fn redraw_all(&self) {
        // SAFETY: `self.controls.main` is a valid window handle owned by `self`.
        unsafe {
            let _ = RedrawWindow(
                Some(self.controls.main),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn apply_fonts(&self, fonts: Fonts) {
        self.fonts.set(fonts);
        // An address is typed in the face the list shows addresses in.
        // SAFETY: `fonts.mono` is an owned HFONT kept alive in `self.fonts` until replaced.
        unsafe {
            SendMessageW(
                self.controls.field,
                WM_SETFONT,
                Some(WPARAM(fonts.mono.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }

    /// Reads the system app theme and applies it to the title bar and the
    /// whole client area. Popup menus stay as Windows draws them.
    fn apply_theme(&self) {
        let system_dark = settings::apps_use_dark_theme(&registry());
        let theme_override = std::env::var(ui_theme::THEME_OVERRIDE_VARIABLE).ok();
        let dark = ui_theme::use_dark(theme_override.as_deref(), system_dark);
        self.dark.set(dark);
        // The taskbar has its own light or dark setting, announced the same way.
        self.taskbar_light
            .set(settings::taskbar_uses_light_theme(&registry()));
        self.update_tray_icon();
        let value = BOOL::from(dark);
        // SAFETY: `value` is a live stack `BOOL` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
        unsafe {
            // Needs Windows 10 2004; older builds reject it and keep a light
            // title bar.
            let _ = DwmSetWindowAttribute(
                self.controls.main,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const BOOL as *const c_void,
                std::mem::size_of::<BOOL>() as u32,
            );
        }
        self.redraw_all();
    }

    /// Shows the notification-area icon drawn for the taskbar's theme: the
    /// "offline" one while an outage is in progress (the rule that turns the
    /// status line red), the "ok" one otherwise.
    fn update_tray_icon(&self) {
        let offline = match self.with_state(|state| state.engine.offline_since().is_some()) {
            Some(offline) => offline,
            None => return,
        };
        let id = tray::icon_id(self.taskbar_light.get(), offline);
        let (shown, previous) = self.tray_icon.get();
        if shown == id {
            return;
        }
        let icon = load_tray_icon(id);
        if icon.is_invalid() {
            // Whatever is on show stays.
            return;
        }
        self.tray_icon.set((id, icon));
        self.tray.set_icon(icon);
        if !previous.is_invalid() {
            // SAFETY: `previous` is an owned icon replaced above and no longer shown.
            unsafe {
                let _ = DestroyIcon(previous);
            }
        }
    }

    fn on_dpi_changed(&self, dpi: u32, suggested: Option<RECT>) {
        let dpi = if dpi == 0 {
            USER_DEFAULT_SCREEN_DPI
        } else {
            dpi
        };
        let old_fonts = self.fonts.get();
        self.with_state(|state| {
            state.dpi = dpi;
            if let Some(renderer) = state.renderer.as_mut() {
                renderer.set_dpi(dpi as f32);
            }
        });
        self.apply_fonts(Fonts::create(self.controls.main, dpi));
        self.pill_renderer.borrow().set_dpi(dpi as f32);
        old_fonts.delete();
        if let Some(mut rect) = suggested {
            if let Some(least) = self.min_window_height(dpi) {
                rect.bottom = rect.bottom.max(rect.top + least);
            }
            // SAFETY: `self.controls.main` is a valid window handle; `rect` holds integer coordinates.
            unsafe {
                let _ = SetWindowPos(
                    self.controls.main,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        // The suggested size can equal the current one, which sends no WM_SIZE.
        self.layout_window(true);
    }

    // ----- owner-drawn controls -----------------------------------------

    /// `WM_DRAWITEM` for every button and every piece of text outside the
    /// edit controls. Each fills its own background.
    fn draw_item(&self, item: &DRAWITEMSTRUCT) {
        let theme = self.theme();
        let fonts = self.fonts.get();
        let controls = &self.controls;
        let (dc, rect, hwnd) = (item.hDC, item.rcItem, item.hwndItem);
        let dpi = self.dpi();
        let s = |dips: i32| ui_layout::scale(dips, dpi);
        // A button says that it can be pressed without a border: a step of
        // fill under the pointer, another while it is held down.
        let state = item.itemState.0;
        let disabled = state & ODS_DISABLED.0 != 0;
        let surface = if !controls.is_button(hwnd) || disabled {
            theme.window
        } else if state & ODS_SELECTED.0 != 0 {
            theme.pressed
        } else if self.hot.get() == hwnd {
            theme.hover
        } else {
            theme.window
        };
        // A button's words, dimmer when it cannot be used.
        let enabled = |colour: u32| if disabled { theme.disabled } else { colour };
        // SAFETY: `dc` is a valid HDC from `WM_DRAWITEM`; the previously selected font
        // is restored before returning.
        unsafe {
            fill(dc, &rect, surface);
            SetBkMode(dc, TRANSPARENT);
            let previous_font = SelectObject(dc, fonts.text.into());

            // One of a set of choices: the one in force has brighter text
            // and an underline, so that it does not rest on a colour.
            let choice = |label: &str, selected: bool| {
                let colour = if selected { theme.text } else { theme.muted };
                draw_text(dc, label, rect, colour, DT_CENTER);
                if selected {
                    let width = text_width(dc, label);
                    let left = (rect.left + rect.right - width) / 2;
                    let top = rect.bottom - s(5);
                    let line = RECT {
                        left,
                        top,
                        right: left + width,
                        bottom: top + s(2).max(1),
                    };
                    fill(dc, &line, theme.text);
                }
            };

            if let Some(index) = controls.ranges.iter().position(|range| *range == hwnd) {
                let selected = self.with_state(|state| state.range_index == index) == Some(true);
                choice(TIME_RANGES[index].label, selected);
                self.draw_focus(item);
            } else if let Some(index) = controls.scales.iter().position(|scale| *scale == hwnd) {
                let selected = self
                    .with_state(|state| chart_model::selected_scale(state.top) == Some(index))
                    == Some(true);
                choice(SCALE_LABELS[index], selected);
                self.draw_focus(item);
            } else if hwnd == controls.more {
                draw_text(dc, MORE_GLYPH, rect, theme.text, DT_CENTER);
                self.draw_focus(item);
            } else if hwnd == controls.status {
                let (text, offline) = self
                    .with_state(|state| (state.captions[CAPTION_STATUS].clone(), state.offline))
                    .unwrap_or_default();
                let mut text_rect = rect;
                if offline {
                    // A mark as well as the word "Offline": never colour alone.
                    let size = s(STATUS_MARK_DIPS);
                    let top = (rect.top + rect.bottom - size) / 2;
                    SelectObject(dc, GetStockObject(DC_BRUSH));
                    SelectObject(dc, GetStockObject(DC_PEN));
                    SetDCBrushColor(dc, colorref(theme.alarm));
                    SetDCPenColor(dc, colorref(theme.alarm));
                    let _ = Ellipse(dc, rect.left, top, rect.left + size, top + size);
                    text_rect.left += size + s(6);
                }
                let colour = if offline { theme.alarm } else { theme.text };
                draw_text(dc, &text, text_rect, colour, DT_LEFT | DT_END_ELLIPSIS);
            } else if hwnd == controls.loss {
                draw_text(dc, &get_text(hwnd), rect, theme.muted, DT_RIGHT);
            } else if hwnd == controls.outages {
                let pane = Rect {
                    x: rect.left,
                    y: rect.top,
                    width: rect.right - rect.left,
                    height: rect.bottom - rect.top,
                };
                let pill = self
                    .incident_viewport
                    .input_page()
                    .and_then(|page| page.pill(pane, dpi));
                let text_right = pill.map_or(rect.right, |pill| pill.gutter.x);
                let rows = self
                    .with_state(|state| state.rows.clone())
                    .unwrap_or_default();
                SelectObject(dc, fonts.mono.into());
                let row_height = s(ROW_HEIGHT).max(1);
                // The locale decides how long a time is, so the durations
                // line up after the longest one.
                let widest = rows
                    .iter()
                    .filter_map(|row| match row {
                        IncidentRow::Outage { when, .. } => Some(text_width(dc, when)),
                        IncidentRow::Startup(_) => None,
                    })
                    .max()
                    .unwrap_or(0);
                let column = rect.left + widest + s(ROW_COLUMN_GAP_DIPS);
                let rows_top = incident_rows_top(rect.top, rect.bottom, rows.len(), row_height);
                for (index, row) in rows.iter().enumerate() {
                    let top = rows_top + index as i32 * row_height;
                    if top + row_height > rect.bottom {
                        break;
                    }
                    let line = RECT {
                        left: rect.left,
                        top,
                        right: text_right,
                        bottom: top + row_height,
                    };
                    match row {
                        IncidentRow::Startup(text) => {
                            SelectObject(dc, fonts.text.into());
                            draw_text(dc, text, line, theme.muted, DT_LEFT | DT_END_ELLIPSIS);
                        }
                        IncidentRow::Outage {
                            when,
                            duration,
                            emphasized,
                        } => {
                            SelectObject(dc, fonts.mono.into());
                            let (time_colour, duration_colour) = if *emphasized {
                                (theme.text, theme.alarm)
                            } else {
                                (theme.muted, theme.muted)
                            };
                            draw_text(dc, when, line, time_colour, DT_LEFT);
                            if column < text_right {
                                draw_text(
                                    dc,
                                    duration,
                                    RECT {
                                        left: column,
                                        ..line
                                    },
                                    duration_colour,
                                    DT_LEFT,
                                );
                            }
                        }
                    }
                }
                if let Some(pill) = pill {
                    self.draw_incident_pill(dc, pill, dpi, theme);
                }
                if GetFocus() == hwnd
                    && SendMessageW(controls.main, WM_QUERYUISTATE, None, None).0
                        & UISF_HIDEFOCUS as isize
                        == 0
                {
                    paint_focus(dc, &rect);
                }
            } else if hwnd == controls.folder {
                // A long path keeps its drive and its last folder.
                SelectObject(dc, fonts.mono.into());
                draw_text(
                    dc,
                    &get_text(hwnd),
                    rect,
                    theme.text,
                    DT_LEFT | DT_PATH_ELLIPSIS,
                );
            } else if hwnd == controls.unit {
                draw_text(dc, &get_text(hwnd), rect, theme.muted, DT_LEFT);
            } else if hwnd == controls.probes_caption
                || hwnd == controls.folder_caption
                || hwnd == controls.startup_caption
            {
                draw_text(
                    dc,
                    &get_text(hwnd),
                    rect,
                    theme.muted,
                    DT_LEFT | DT_END_ELLIPSIS,
                );
            } else if hwnd == controls.title {
                draw_text(
                    dc,
                    &get_text(hwnd),
                    rect,
                    theme.text,
                    DT_LEFT | DT_END_ELLIPSIS,
                );
            } else if hwnd == controls.incident_checkbox
                || hwnd == controls.startup_checkbox
                || hwnd == controls.tray_checkbox
            {
                let checked = if hwnd == controls.incident_checkbox {
                    self.show_incident_log.get()
                } else if hwnd == controls.startup_checkbox {
                    self.with_state(|state| state.startup_state.is_enabled()) == Some(true)
                } else {
                    self.with_state(|state| state.start_minimized) == Some(true)
                };
                let box_size = s(14);
                let box_left = rect.left + s(BUTTON_INSET_DIPS);
                let box_top = (rect.top + rect.bottom - box_size) / 2;
                let box_rect = RECT {
                    left: box_left,
                    top: box_top,
                    right: box_left + box_size,
                    bottom: box_top + box_size,
                };
                if checked {
                    fill(dc, &box_rect, enabled(theme.text));
                    let pen = CreatePen(PS_SOLID, s(2).max(1), colorref(surface));
                    let previous_pen = SelectObject(dc, pen.into());
                    let _ = MoveToEx(
                        dc,
                        box_left + box_size * 2 / 9,
                        box_top + box_size * 5 / 9,
                        None,
                    );
                    let _ = LineTo(dc, box_left + box_size * 4 / 9, box_top + box_size * 7 / 9);
                    let _ = LineTo(dc, box_left + box_size * 7 / 9, box_top + box_size * 3 / 9);
                    SelectObject(dc, previous_pen);
                    let _ = DeleteObject(pen.into());
                } else {
                    let brush = CreateSolidBrush(colorref(enabled(theme.muted)));
                    let _ = FrameRect(dc, &box_rect, brush);
                    let _ = DeleteObject(brush.into());
                }
                let text_rect = RECT {
                    left: box_rect.right + s(8),
                    ..rect
                };
                draw_text(
                    dc,
                    &get_text(hwnd),
                    text_rect,
                    enabled(theme.text),
                    DT_LEFT | DT_END_ELLIPSIS,
                );
                self.draw_focus(item);
            } else if hwnd == controls.hint
                || hwnd == controls.folder_hint
                || hwnd == controls.startup_hint
            {
                draw_text(
                    dc,
                    &get_text(hwnd),
                    rect,
                    theme.alarm,
                    DT_LEFT | DT_END_ELLIPSIS,
                );
            } else if let Some(index) = controls.addresses.iter().position(|row| *row == hwnd) {
                if let Some(view) = self.address_view(index) {
                    let address = view.address.to_string();
                    SelectObject(dc, fonts.mono.into());
                    draw_text(dc, &address, rect, theme.text, DT_LEFT | DT_END_ELLIPSIS);
                    if view.local {
                        let tag = RECT {
                            left: rect.left + text_width(dc, &address) + s(10),
                            ..rect
                        };
                        SelectObject(dc, fonts.text.into());
                        draw_text(dc, LOCAL_TAG, tag, theme.muted, DT_LEFT);
                    }
                }
            } else if let Some(index) = controls.states.iter().position(|row| *row == hwnd) {
                if let Some(view) = self.address_view(index) {
                    // Red only for an address that is not answering now.
                    let colour = if view.result == Some(None) {
                        theme.alarm
                    } else {
                        theme.muted
                    };
                    let text = RECT {
                        right: rect.right - s(8),
                        ..rect
                    };
                    draw_text(dc, &view.state_text(), text, colour, DT_RIGHT);
                }
            } else if hwnd == controls.back {
                SelectObject(dc, fonts.back.into());
                draw_text(dc, BACK_GLYPH, rect, theme.text, DT_CENTER);
                self.draw_focus(item);
            } else if controls.removes.contains(&hwnd) {
                draw_text(dc, REMOVE_GLYPH, rect, enabled(theme.muted), DT_CENTER);
                self.draw_focus(item);
            } else if hwnd == controls.restore {
                let text = RECT {
                    left: rect.left + s(BUTTON_INSET_DIPS),
                    ..rect
                };
                draw_text(
                    dc,
                    &get_text(hwnd),
                    text,
                    theme.muted,
                    DT_LEFT | DT_END_ELLIPSIS,
                );
                self.draw_focus(item);
            } else if hwnd == controls.reset_settings {
                let text = RECT {
                    right: rect.right - s(BUTTON_INSET_DIPS),
                    ..rect
                };
                draw_text(
                    dc,
                    &get_text(hwnd),
                    text,
                    theme.muted,
                    DT_RIGHT | DT_END_ELLIPSIS,
                );
                self.draw_focus(item);
            } else {
                // "Add" and "Change".
                draw_text(
                    dc,
                    &get_text(hwnd),
                    rect,
                    enabled(theme.text),
                    DT_CENTER | DT_END_ELLIPSIS,
                );
                self.draw_focus(item);
            }
            SelectObject(dc, previous_font);
        }
    }

    /// The standard dotted focus rectangle, which Windows asks for only once
    /// the keyboard is in use.
    fn draw_focus(&self, item: &DRAWITEMSTRUCT) {
        if item.itemState.0 & ODS_FOCUS.0 != 0 && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
            paint_focus(item.hDC, &item.rcItem);
        }
    }

    fn draw_incident_pill(&self, dc: HDC, pill: IncidentPill, dpi: u32, theme: &Theme) {
        let foreground = if self.incident_viewport.drag.get().is_some() {
            theme.pill_drag
        } else if self.incident_viewport.hover.get() {
            theme.pill_hover
        } else {
            theme.pill_idle
        };
        let result =
            self.pill_renderer
                .borrow_mut()
                .render(dc, pill, dpi as f32, theme.window, foreground);
        let already_reported = self.pill_render_failed.replace(result.is_err());
        if let Err(error) = result
            && !already_reported
        {
            self.app_log_write(
                &format!("Could not draw the messages scrollbar: {error}"),
                false,
            );
        }
    }

    /// `WM_CTLCOLOREDIT` (the field for a new address) and
    /// `WM_CTLCOLORSTATIC` (for a disabled field): the theme's edit colours.
    fn control_colours(&self, dc: HDC, control: HWND) -> LRESULT {
        let theme = self.theme();
        let (text, background) = if control != self.controls.field {
            (theme.text, theme.window)
        } else if self.field_invalid.get() {
            (theme.alarm, theme.field)
        } else {
            (theme.text, theme.field)
        };
        // SAFETY: `dc` is a valid HDC from `WM_CTLCOLOR*`; `DC_BRUSH` is a stock GDI object.
        unsafe {
            SetTextColor(dc, colorref(text));
            SetBkColor(dc, colorref(background));
            SetDCBrushColor(dc, colorref(background));
            LRESULT(GetStockObject(DC_BRUSH).0 as isize)
        }
    }

    fn erase_background(&self, dc: HDC) {
        let theme = self.theme();
        let (width, height) = client_size(self.controls.main);
        fill(
            dc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            theme.window,
        );
        if !self.settings_shown.get() {
            fill(dc, &to_rect(&self.hairline.get()), theme.hairline);
            return;
        }
        for rule in self.rules.get().iter().filter(|rule| rule.height > 0) {
            fill(dc, &to_rect(rule), theme.hairline);
        }
        // The field for a new address: a one-pixel outline around its
        // colour. The outline says what state the field is in: red when
        // what it holds could not be added, bright while it has the
        // keyboard, faint otherwise.
        let frame = self.field_frame.get();
        if frame.height > 2 {
            let field = self.controls.field;
            // SAFETY: `GetFocus` and `IsWindowEnabled` query UI-thread window state.
            let (focused, enabled) =
                unsafe { (GetFocus() == field, IsWindowEnabled(field).as_bool()) };
            let border = if self.field_invalid.get() {
                theme.alarm
            } else if focused {
                theme.text
            } else if !enabled {
                theme.hairline
            } else {
                theme.field_border
            };
            let outer = to_rect(&frame);
            fill(dc, &outer, border);
            let inner = RECT {
                left: outer.left + 1,
                top: outer.top + 1,
                right: outer.right - 1,
                bottom: outer.bottom - 1,
            };
            fill(dc, &inner, theme.field);
        }
    }

    /// Has the outline of the field for a new address drawn again.
    fn redraw_field_frame(&self) {
        let frame = to_rect(&self.field_frame.get());
        // SAFETY: `frame` is a live stack `RECT`.
        unsafe {
            let _ = InvalidateRect(Some(self.controls.main), Some(&frame), true);
        }
        invalidate(self.controls.field);
    }

    /// The pointer came over a button (`over`) or left it.
    fn on_button_pointer(&self, button: HWND, over: bool) {
        let hot = self.hot.get();
        if over && hot != button {
            self.hot.set(button);
            invalidate(button);
            if !hot.is_invalid() {
                invalidate(hot);
            }
            // WM_MOUSELEAVE is only sent to a window that asked for it, and
            // only once per request.
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: button,
                dwHoverTime: 0,
            };
            // SAFETY: `track` is a fully initialized `TRACKMOUSEEVENT` with `cbSize` set.
            unsafe {
                let _ = TrackMouseEvent(&mut track);
            }
        } else if !over && hot == button {
            self.hot.set(HWND::default());
            invalidate(button);
        }
    }

    fn address_view(&self, index: usize) -> Option<AddressView> {
        let probe_index = self.probe_scroll.get() + index;
        self.address_views
            .try_borrow()
            .ok()
            .and_then(|views| views.get(probe_index).cloned())
    }

    /// How many addresses the settings panel lists, and whether they are
    /// exactly the defaults.
    fn address_list(&self) -> (usize, bool) {
        let defaults = engine::default_probes();
        match self.address_views.try_borrow() {
            Ok(views) => (
                views.len().max(1),
                views
                    .iter()
                    .map(|view| view.address)
                    .eq(defaults.iter().copied()),
            ),
            Err(_) => (1, true),
        }
    }

    // ----- chart ----------------------------------------------------------

    fn invalidate_chart(&self) {
        invalidate(self.controls.chart);
    }

    /// Builds the current chart frame and hands it to `draw` with the
    /// renderer. `None` when there is no renderer or the state is in use.
    fn with_chart_frame<R>(
        &self,
        draw: impl FnOnce(&mut ChartRenderer, &ChartFrame) -> windows::core::Result<R>,
    ) -> Option<windows::core::Result<R>> {
        let palette = self.theme().chart;
        self.with_state(|state| {
            let frame = ChartFrame {
                bars: &state.bars,
                bucket_seconds: state.bucket_seconds,
                bounds: chart_model::scale_bounds(
                    state.top,
                    chart_model::highest_reply(&state.bars),
                ),
                times: &LocaleTimes,
                outages: &state.outage_spans,
                window_end: state.window_end,
                palette,
                hover: state.hover,
            };
            state
                .renderer
                .as_mut()
                .map(|renderer| draw(renderer, &frame))
        })
        .flatten()
    }

    fn paint_chart(&self, hwnd: HWND) {
        let mut paint = PAINTSTRUCT::default();
        // SAFETY: `BeginPaint` is called inside `WM_PAINT` and paired with `EndPaint` below.
        let dc = unsafe { BeginPaint(hwnd, &mut paint) };
        let result = self.with_chart_frame(|renderer, frame| renderer.render(dc, frame));
        let drawn = matches!(result, Some(Ok(())));
        // A persistent failure would otherwise be logged four times a second.
        let failed = matches!(result, Some(Err(_)));
        let already_reported = self
            .with_state(|state| std::mem::replace(&mut state.render_failed, failed))
            .unwrap_or(true);
        if !drawn {
            fill(dc, &paint.rcPaint, self.theme().window);
        }
        // EndPaint validates the window;
        // without it WM_PAINT would be sent again immediately, forever.
        // SAFETY: paired with `BeginPaint` above on the same `hwnd` and `paint`.
        unsafe {
            let _ = EndPaint(hwnd, &paint);
        }
        if let (Some(Err(error)), false) = (result, already_reported) {
            self.app_log_write(
                &format!("Could not draw the chart: {}", error.message()),
                true,
            );
        }
    }

    /// `WM_PRINTCLIENT`: the same drawing, into the DC of whoever asks.
    fn print_chart(&self, dc: HDC) {
        let _ = self.with_chart_frame(|renderer, frame| renderer.render(dc, frame));
    }

    fn on_chart_mouse_move(&self, hwnd: HWND, lparam: LPARAM) {
        // Signed 16-bit client coordinates: a captured or dragged pointer can
        // be left of or above the window.
        let x = (lparam.0 & 0xffff) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
        let start_tracking = self.with_state(|state| {
            state.hover = Some((x, y));
            !std::mem::replace(&mut state.tracking_mouse, true)
        });
        if start_tracking == Some(true) {
            // WM_MOUSELEAVE is only sent to a window that asked for it, and
            // only once per request.
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: `track` is a fully initialized `TRACKMOUSEEVENT` with `cbSize` set.
            if unsafe { TrackMouseEvent(&mut track) }.is_err() {
                self.with_state(|state| state.tracking_mouse = false);
            }
        }
        self.invalidate_chart();
    }

    fn on_chart_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint_chart(hwnd),
            WM_PRINTCLIENT => self.print_chart(HDC(wparam.0 as *mut c_void)),
            // The renderer paints every pixel; erasing first would flicker.
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                let (width, height) = (low_word(lparam.0 as usize), high_word(lparam.0 as usize));
                self.with_state(|state| {
                    state.chart_width = width;
                    if let Some(renderer) = state.renderer.as_mut() {
                        renderer.resize(width, height);
                    }
                });
                // The bucket length depends on the width.
                self.refresh_chart(Local::now());
            }
            WM_MOUSEMOVE => self.on_chart_mouse_move(hwnd, lparam),
            WM_MOUSELEAVE => {
                self.with_state(|state| {
                    state.hover = None;
                    state.tracking_mouse = false;
                });
                self.invalidate_chart();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    // ----- actions --------------------------------------------------------

    /// Shows a popup menu and waits for a choice. This runs a modal message
    /// loop: the window procedures keep being called while the menu is open.
    fn popup(
        &self,
        entries: &[MenuEntry],
        at: POINT,
        align: TRACK_POPUP_MENU_FLAGS,
    ) -> Option<usize> {
        let menu = match build_menu(entries) {
            Ok(menu) => menu,
            Err(error) => {
                self.app_log_write(&format!("Could not build the menu: {error}"), true);
                return None;
            }
        };
        // SAFETY: `menu` is a valid popup menu created above and destroyed immediately after.
        let chosen = unsafe {
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | align,
                at.x,
                at.y,
                None,
                self.controls.main,
                None,
            );
            let _ = DestroyMenu(menu);
            chosen
        };
        Some(chosen.0 as usize).filter(|id| *id != 0)
    }

    fn show_more_menu(&self) {
        let entries = [
            MenuEntry::Item {
                id: MENU_EXPORT,
                label: "Export samples",
                checked: false,
            },
            MenuEntry::Item {
                id: MENU_OPEN_LOGS,
                label: "Open logs folder",
                checked: false,
            },
            MenuEntry::Item {
                id: MENU_RESET,
                label: "Reset statistics",
                checked: false,
            },
            MenuEntry::Item {
                id: MENU_SETTINGS,
                label: "Settings",
                checked: false,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                id: MENU_MESSAGES,
                label: "Messages",
                checked: self.show_incident_log.get(),
            },
        ];
        // Under the button, lined up with its right edge.
        let mut rect = RECT::default();
        // SAFETY: `rect` is a live stack `RECT` out-parameter.
        unsafe {
            let _ = GetWindowRect(self.controls.more, &mut rect);
        }
        let at = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        match self.popup(&entries, at, TPM_RIGHTALIGN) {
            Some(MENU_EXPORT) => self.export_samples(),
            Some(MENU_OPEN_LOGS) => self.open_logs_folder(),
            Some(MENU_RESET) => {
                self.with_state(|state| state.engine.reset_stats(now_nanos()));
                self.refresh(Local::now());
            }
            Some(MENU_SETTINGS) => self.show_settings(true),
            Some(MENU_MESSAGES) => self.toggle_incident_log(),
            _ => {}
        }
    }

    fn select_range(&self, index: usize) {
        let changed =
            self.with_state(|state| std::mem::replace(&mut state.range_index, index) != index);
        if changed != Some(true) {
            return;
        }
        self.report_save(settings::save_time_range(
            &registry(),
            settings::PATH,
            TIME_RANGES[index].seconds,
        ));
        for range in &self.controls.ranges {
            invalidate(*range);
        }
        self.refresh(Local::now());
    }

    fn select_scale(&self, index: usize) {
        let top = SCALE_TOPS[index];
        let changed = self.with_state(|state| std::mem::replace(&mut state.top, top) != top);
        if changed != Some(true) {
            return;
        }
        self.report_save(settings::save_top(&registry(), settings::PATH, top));
        for scale in &self.controls.scales {
            invalidate(*scale);
        }
        self.invalidate_chart();
    }

    fn report_save(&self, saved: std::io::Result<()>) {
        if let Err(error) = saved {
            self.app_log_write(
                &format!(
                    "Could not save your settings: {:?}",
                    anyhow::Error::from(error)
                ),
                true,
            );
        }
    }

    fn refresh(&self, now: DateTime<Local>) {
        self.refresh_chart(now);
        let (width, height) = client_size(self.controls.main);
        if self
            .measure_chart_layout(width, height)
            .is_some_and(|(_, layout)| self.chart_layout.get() != Some(layout))
        {
            self.layout();
        } else if let Some(layout) = self.chart_layout.get() {
            self.update_incidents(now, layout, false);
        }
    }

    fn refresh_chart(&self, now: DateTime<Local>) {
        let derived = self.with_state(|state| {
            state.engine.sort_samples();
            let range = TIME_RANGES[state.range_index];
            let bucket = chart_model::bucket_seconds(range.seconds, state.chart_width);
            let window_end = chart_model::window_end(now, bucket);
            let bar_count = (range.seconds / bucket) as usize;
            state.bars = chart_model::bucket_samples(
                state.engine.counted_samples(),
                window_end,
                bucket,
                bar_count,
            );
            state.bucket_seconds = bucket;
            state.window_end = window_end;
            state.last_full_update = Instant::now();

            let offline_since = state.engine.offline_since();
            let mut outages: Vec<(DateTime<Local>, DateTime<Local>)> = state
                .engine
                .outages()
                .iter()
                .map(|outage| (outage.start, outage.end))
                .collect();
            if let Some(since) = offline_since {
                outages.push((since, now));
            }
            state.outage_spans = chart_model::outage_spans(&outages, window_end, bucket, bar_count);

            let (from, to) = chart_model::window_nanos(window_end, range.seconds);
            let stats = state.engine.range_stats(from, to);
            // By the clock that only runs forwards, like the outage itself.
            let offline_seconds = state.engine.offline_seconds(Instant::now());
            let status = engine::status_text(state.engine.last_reply(), offline_seconds, &stats);

            state.offline = offline_since.is_some();
            (status, stats.loss_text())
        });
        if let Some((status, loss)) = derived {
            self.set_caption(CAPTION_STATUS, self.controls.status, &status);
            self.set_caption(CAPTION_LOSS, self.controls.loss, &loss);
            self.invalidate_chart();
        }
    }

    fn leave_incidents(&self) {
        self.incident_viewport.leave();
        self.release_incident_capture();
    }

    fn release_incident_capture(&self) {
        // SAFETY: Capture is queried and released on our UI thread.
        unsafe {
            if GetCapture() == self.controls.outages
                && let Err(error) = ReleaseCapture()
            {
                self.app_log_write(
                    &format!("Could not release the messages scrollbar: {error}"),
                    false,
                );
            }
        }
    }

    fn move_focus_off_incidents(&self, fallback: HWND) {
        // SAFETY: GetFocus queries our UI thread; fallback is a shown child.
        let (active, remember) = incident_focus_redirect(
            self.controls.outages,
            unsafe { GetFocus() },
            self.last_focus.get(),
        );
        if remember {
            self.last_focus.set(fallback);
        }
        if active {
            // SAFETY: The pane has focus on this thread and fallback is a shown child.
            unsafe {
                let _ = SetFocus(Some(fallback));
            }
        }
    }

    fn set_pill_hover(&self, hover: bool) {
        if self.incident_viewport.hover.replace(hover) != hover {
            invalidate(self.controls.outages);
        }
    }

    fn update_pill_hover(&self, hwnd: HWND, hover: bool) {
        if hover && !self.incident_viewport.hover.get() {
            let mut event = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: The initialized event targets our child window.
            if let Err(error) = unsafe { TrackMouseEvent(&mut event) } {
                self.app_log_write(
                    &format!("Could not track the pointer over the messages scrollbar: {error}"),
                    false,
                );
                return;
            }
        }
        self.set_pill_hover(hover);
    }

    fn on_incident_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        let viewport = &self.incident_viewport;
        match msg {
            WM_GETDLGCODE => {
                // SAFETY: A nonzero lparam for WM_GETDLGCODE points to the live input MSG.
                let keydown = unsafe { (lparam.0 as *const MSG).as_ref() }
                    .filter(|message| message.message == WM_KEYDOWN)
                    .map(|message| message.wParam);
                return Some(incident_dialog_code(keydown));
            }
            WM_KEYDOWN => {
                let page = viewport.input_page()?;
                let next = incident_key_target(page, VIRTUAL_KEY(wparam.0 as u16))?;
                self.scroll_incidents(page, next);
            }
            WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE => {
                invalidate(hwnd);
                return None;
            }
            WM_LBUTTONDOWN | WM_MOUSEMOVE => {
                if msg == WM_LBUTTONDOWN {
                    // SAFETY: A click focuses this live child on our thread.
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                    }
                }
                let Some(page) = viewport.input_page() else {
                    return (msg == WM_LBUTTONDOWN).then_some(LRESULT(0));
                };
                let (width, height) = client_size(hwnd);
                let pill = page.pill(
                    Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    },
                    self.dpi(),
                )?;
                let x = low_word(lparam.0 as usize) as i16 as i32;
                let y = high_word(lparam.0 as usize) as i16 as i32;
                let over_thumb = pill.thumb.contains(x, y);
                if msg == WM_LBUTTONDOWN {
                    if over_thumb {
                        // SAFETY: This click targets our live child; verify capture before dragging.
                        let captured = unsafe {
                            SetCapture(hwnd);
                            GetCapture() == hwnd
                        };
                        if captured {
                            viewport.drag.set(Some(PillDrag {
                                grab: y - pill.thumb.y,
                                last_y: y,
                            }));
                            invalidate(hwnd);
                        } else {
                            self.app_log_write(
                                "Could not start dragging the messages scrollbar",
                                false,
                            );
                        }
                    } else if pill.gutter.contains(x, y) {
                        if y < pill.thumb.y {
                            self.scroll_incidents(page, page.top.saturating_sub(page.visible));
                        } else if y >= pill.thumb.y + pill.thumb.height {
                            self.scroll_incidents(page, page.top + page.visible);
                        }
                    }
                } else if let Some(mut drag) = viewport.drag.get() {
                    if y != drag.last_y {
                        drag.last_y = y;
                        viewport.drag.set(Some(drag));
                        self.scroll_incidents(page, pill.drag_row(y, drag.grab, page.bottom()));
                    }
                } else {
                    self.update_pill_hover(hwnd, over_thumb);
                }
            }
            WM_MOUSELEAVE => self.set_pill_hover(false),
            WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE => {
                let dragging = viewport.drag.take().is_some();
                if msg != WM_CAPTURECHANGED {
                    self.release_incident_capture();
                }
                if dragging {
                    self.set_pill_hover(false);
                    invalidate(hwnd);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn update_incidents(&self, now: DateTime<Local>, layout: ui_layout::Layout, resized: bool) {
        let visible = layout.incident_capacity;
        if visible == 0 || self.settings_shown.get() || self.hidden.get() {
            self.leave_incidents();
            return;
        }
        let updated = self.with_state(|state| {
            let outages = state.engine.outages();
            let page = state.incident_position.reconcile(
                state.engine.first_outage_sequence(),
                outages.len() + INCIDENT_STARTUP_ROWS,
                visible,
                resized && self.incident_viewport.grew(visible),
            );
            let range = TIME_RANGES[state.range_index];
            let window_start = state.window_end - Duration::seconds(range.seconds as i64);
            let rows = format_incident_rows(
                &state.incident_startup,
                outages,
                page,
                now,
                window_start,
                state.window_end,
            );
            (page, replace_incident_rows(&mut state.rows, rows))
        });
        let Some((page, text)) = updated else {
            return;
        };
        if self.incident_viewport.needs_sync(page) {
            if page.bottom() == 0 {
                self.incident_viewport.wheel.set(0);
                self.incident_viewport.drag.set(None);
                self.set_pill_hover(false);
                self.release_incident_capture();
            }
            invalidate(self.controls.outages);
        }
        if let Some(text) = text {
            self.set_caption(CAPTION_OUTAGES, self.controls.outages, &text);
            // Emphasis can change without changing the accessible text.
            invalidate(self.controls.outages);
        }
    }

    fn scroll_incidents(&self, page: IncidentPage, top: usize) {
        self.with_state(|state| {
            state
                .incident_position
                .select(state.engine.first_outage_sequence(), page, top);
        });
        if let Some(layout) = self.chart_layout.get() {
            self.update_incidents(Local::now(), layout, false);
        }
    }

    fn incident_wheel(&self, wparam: WPARAM, lparam: LPARAM) -> bool {
        let Some(page) = self.incident_viewport.input_page() else {
            return false;
        };
        let x = low_word(lparam.0 as usize) as i16 as i32;
        let y = high_word(lparam.0 as usize) as i16 as i32;
        let mut rect = RECT::default();
        // SAFETY: outages is our live child and rect is an output rectangle.
        if let Err(error) = unsafe { GetWindowRect(self.controls.outages, &mut rect) } {
            self.app_log_write(&format!("Could not scroll messages: {error}"), true);
            return true;
        }
        if x < rect.left || x >= rect.right || y < rect.top || y >= rect.bottom {
            return false;
        }
        let mut lines = 0u32;
        // SAFETY: SPI_GETWHEELSCROLLLINES writes one u32 to the supplied pointer.
        let result = unsafe {
            SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some((&mut lines as *mut u32).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if let Err(error) = result {
            self.app_log_write(
                &format!("Could not read the mouse wheel preference: {error}"),
                true,
            );
            return true;
        }
        let lines = if lines == WHEEL_PAGESCROLL {
            page.visible
        } else {
            lines as usize
        };
        let mut remainder = self.incident_viewport.wheel.get();
        let delta = high_word(wparam.0) as i16 as i32;
        let next = wheel_target(page, &mut remainder, delta, lines);
        self.incident_viewport.wheel.set(remainder);
        if next != page.top || (lines > 0 && delta < 0 && page.top == page.bottom()) {
            self.scroll_incidents(page, next);
        }
        true
    }

    fn on_timer(&self) {
        let events = self
            .with_state(|state| state.engine.poll())
            .unwrap_or_default();
        for sample_events in events {
            self.show_sample_events(sample_events);
        }

        self.update_tray_icon();

        let now = Local::now();
        let due = self.with_state(|state| {
            state.last_full_update.elapsed()
                > std::time::Duration::from_millis(GRAPH_REFRESH_MILLIS)
        });
        // Hidden in the notification area there is nobody to draw for. The
        // engine still records, notifies and saves.
        if due == Some(true) && !self.hidden.get() {
            self.refresh(now);
            if self.settings_shown.get() && self.fill_addresses() {
                self.layout();
            }
        }

        if self.with_state(|state| state.engine.autosave_due(now)) == Some(true) {
            self.write_timeouts_log();
        }
    }

    /// Saves the samples to the log folder, beside the timeouts log.
    fn write_samples_log(&self) -> bool {
        let documents = engine::documents_dir().ok();
        let saved = self.with_state(|state| {
            let State {
                engine, log_folder, ..
            } = state;
            engine::save_with_fallback(log_folder.as_deref(), documents.as_deref(), |folder| {
                engine.export_samples(folder)
            })
        });
        let (result, fell_back) = match saved {
            Some(saved) => saved,
            None => return false,
        };
        if let Some(message) = fell_back {
            self.app_log_write(&message, true);
        }
        match result {
            Ok(path) => {
                self.app_log_write(&format!("Saved samples to {}", path.display()), false);
                true
            }
            Err(error) => {
                self.app_log_write(&format!("Could not save the samples log: {error:#}"), true);
                false
            }
        }
    }

    fn export_samples(&self) {
        if self.write_samples_log() {
            self.tray.notify("Report saved");
        }
    }

    fn write_timeouts_log(&self) {
        let documents = engine::documents_dir().ok();
        let saved = self.with_state(|state| {
            let State {
                engine, log_folder, ..
            } = state;
            // If there turns out to be no folder to save to, the save is not
            // tried again before the next interval.
            engine.defer_autosave(Local::now());
            engine::save_with_fallback(log_folder.as_deref(), documents.as_deref(), |folder| {
                engine.save_timeouts_log(folder, Local::now())
            })
        });
        if let Some((result, fell_back)) = saved {
            if let Some(message) = fell_back {
                self.app_log_write(&message, true);
            }
            if let Err(error) = result {
                self.app_log_write(&format!("Could not save the outage log: {error:#?}"), true);
            }
        }
    }

    fn open_logs_folder(&self) {
        let chosen = self.with_state(|state| state.log_folder.clone()).flatten();
        let directory = match chosen
            .filter(|folder| folder.is_dir())
            .map(Ok)
            .unwrap_or_else(engine::documents_dir)
        {
            Ok(directory) => directory,
            Err(error) => {
                self.app_log_write(
                    &format!("Could not open the logs folder: {:#}", error),
                    true,
                );
                return;
            }
        };
        let path: Vec<u16> = directory
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `path` is NUL-terminated UTF-16 and `w!("open")` is a static literal.
        let result = unsafe {
            ShellExecuteW(
                Some(self.controls.main),
                w!("open"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecute reports failure as a value of 32 or less.
        if result.0 as usize <= 32 {
            self.app_log_write(&format!("Could not open {}", directory.display()), true);
        }
    }

    // ----- settings panel -------------------------------------------------

    /// Gives the whole window to the settings panel, or back to the chart.
    fn show_settings(&self, shown: bool) {
        if self.settings_shown.replace(shown) == shown {
            return;
        }
        if shown {
            self.leave_incidents();
            self.probe_scroll.set(0);
            self.fill_addresses();
            self.update_address_controls();
            self.fill_folder();
            self.refresh_startup_controls();
        } else {
            self.probe_scroll.set(0);
            // What was half typed is dropped, and so is what was wrong.
            set_text(self.controls.field, "");
            self.set_hint(None);
            self.set_folder_hint("");
            self.set_startup_hint("");
        }
        if shown {
            self.fit_active_panel();
        }
        self.layout();
        // The control that had the focus has just been hidden.
        self.focus(if shown {
            self.settings_home()
        } else {
            self.controls.more
        });
    }

    /// Where the keyboard starts in the settings panel: the field for a new
    /// address, or the way back when the list is full.
    fn settings_home(&self) -> HWND {
        let field = self.controls.field;
        // SAFETY: `field` is a valid child HWND owned by `self`.
        if unsafe { IsWindowEnabled(field) }.as_bool() {
            field
        } else {
            self.controls.back
        }
    }

    /// Updates the visible address row slots from `address_views` starting at
    /// `probe_scroll`.
    fn sync_address_slots(&self) {
        let views = match self.address_views.try_borrow() {
            Ok(views) => views.clone(),
            Err(_) => return,
        };
        let scroll = self.probe_scroll.get();
        let controls = &self.controls;
        for slot in 0..MAX_ADDRESS_ROWS {
            if let Some(view) = views.get(scroll + slot) {
                // The words are for WM_GETTEXT and screen readers; `draw_item`
                // draws from the view. A local address says so with its state.
                let state = if view.local {
                    format!("{}, {}", LOCAL_TAG, view.state_text())
                } else {
                    view.state_text()
                };
                if get_text(controls.states[slot]) != state {
                    set_text(controls.states[slot], &state);
                }
                invalidate(controls.states[slot]);
                let address = view.address.to_string();
                let name = address_name(&address, view.local);
                if get_text(controls.addresses[slot]) != name {
                    set_text(controls.addresses[slot], &name);
                    set_text(controls.removes[slot], &format!("Remove {}", address));
                    let tip = if view.local { LOCAL_TIP } else { "" };
                    self.set_tip(controls.addresses[slot], tip);
                    self.set_tip(controls.states[slot], tip);
                }
                invalidate(controls.addresses[slot]);
                invalidate(controls.removes[slot]);
            }
        }
    }

    fn update_probe_scrollbar(&self, total: usize, visible: usize) {
        let info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: total.saturating_sub(1) as i32,
            nPage: visible.max(1) as u32,
            nPos: self.probe_scroll.get() as i32,
            nTrackPos: 0,
        };
        // SAFETY: `probe_scrollbar` is a valid SCROLLBAR child HWND and `info.cbSize` is set.
        unsafe {
            SetScrollInfo(self.controls.probe_scrollbar, SB_CTL, &info, true);
        }
    }

    fn set_probe_scroll(&self, next: usize) {
        let (total, _) = self.address_list();
        let visible = self.probe_visible_rows.get().max(1);
        let max_scroll = total.saturating_sub(visible);
        let clamped = next.min(max_scroll);
        if self.probe_scroll.replace(clamped) != clamped {
            self.sync_address_slots();
            if total > visible {
                self.update_probe_scrollbar(total, visible);
            }
        }
    }

    /// Brings the address rows up to date with the engine: the list itself
    /// and what each address last answered. Returns whether the list is a
    /// different one, which needs a new layout.
    fn fill_addresses(&self) -> bool {
        let states = match self.with_state(|state| state.engine.probe_states()) {
            Some(states) => states,
            None => return false,
        };
        let views: Vec<AddressView> = states
            .into_iter()
            .map(|(address, result)| AddressView {
                address,
                local: engine::is_local(address),
                result,
            })
            .collect();
        let previous = match self.address_views.try_borrow_mut() {
            Ok(mut current) => std::mem::replace(&mut *current, views.clone()),
            Err(_) => return false,
        };
        let same_list = previous.len() == views.len()
            && previous
                .iter()
                .zip(views.iter())
                .all(|(before, now)| before.address == now.address);
        if previous != views {
            self.sync_address_slots();
        }
        if !same_list {
            self.update_address_controls();
        }
        !same_list
    }

    /// The last address cannot be removed and a full list cannot be added to.
    fn update_address_controls(&self) {
        let (count, _) = self.address_list();
        let controls = &self.controls;
        // SAFETY: all control HWNDs are valid children owned by `self`.
        unsafe {
            for remove in controls.removes.iter() {
                let _ = EnableWindow(*remove, count > 1);
                invalidate(*remove);
            }
            let _ = EnableWindow(controls.field, count < MAX_PROBES);
            let _ = EnableWindow(controls.add, count < MAX_PROBES);
        }
        invalidate(controls.add);
        self.redraw_field_frame();
    }

    /// Says what is wrong with the address that was typed, in red under the
    /// field, and turns the field red with it; `None` takes both away.
    fn set_hint(&self, hint: Option<&'static str>) {
        let text = hint.unwrap_or("");
        let marked = self.field_invalid.replace(hint.is_some()) != hint.is_some();
        if marked || get_text(self.controls.hint) != text {
            set_text(self.controls.hint, text);
            invalidate(self.controls.hint);
            self.redraw_field_frame();
        }
    }

    fn set_folder_hint(&self, text: &str) {
        if get_text(self.controls.folder_hint) != text {
            set_text(self.controls.folder_hint, text);
            invalidate(self.controls.folder_hint);
        }
    }

    fn set_startup_hint(&self, text: &str) {
        if get_text(self.controls.startup_hint) != text {
            set_text(self.controls.startup_hint, text);
            invalidate(self.controls.startup_hint);
        }
    }

    fn refresh_startup_controls(&self) {
        let state = startup::query();
        self.with_state(|s| {
            s.startup_state = state;
        });
        // SAFETY: `startup_checkbox` is a valid child HWND owned by `self`.
        unsafe {
            let _ = EnableWindow(self.controls.startup_checkbox, state.can_toggle());
        }
        invalidate(self.controls.startup_checkbox);
        self.set_startup_hint(state.hint().unwrap_or(""));
        invalidate(self.controls.tray_checkbox);
    }

    fn toggle_incident_log(&self) {
        let shown = !self.show_incident_log.get();
        if let Err(error) = settings::save_show_incident_log(&registry(), settings::PATH, shown) {
            self.app_log_write(
                &format!("Could not save the Show messages setting: {error}"),
                true,
            );
            return;
        }
        self.show_incident_log.set(shown);
        if shown {
            self.fit_active_panel();
        }
        self.layout();
    }

    fn toggle_startup(&self) {
        let current = self
            .with_state(|state| state.startup_state)
            .unwrap_or(StartupState::Disabled);
        if !current.can_toggle() {
            return;
        }
        match startup::set_enabled(!current.is_enabled()) {
            Ok(next) => {
                self.with_state(|state| state.startup_state = next);
                // SAFETY: `startup_checkbox` is a valid child HWND owned by `self`.
                unsafe {
                    let _ = EnableWindow(self.controls.startup_checkbox, next.can_toggle());
                }
                invalidate(self.controls.startup_checkbox);
                self.set_startup_hint(next.hint().unwrap_or(""));
            }
            Err(error) => {
                self.set_startup_hint(&format!("Could not update startup setting: {}", error));
            }
        }
    }

    fn toggle_start_minimized(&self) {
        let next = match self.with_state(|state| {
            state.start_minimized = !state.start_minimized;
            state.start_minimized
        }) {
            Some(next) => next,
            None => return,
        };
        self.report_save(settings::save_start_minimized(
            &registry(),
            settings::PATH,
            next,
        ));
        invalidate(self.controls.tray_checkbox);
    }

    fn reset_all_settings(&self) {
        if let Err(error) = settings::reset_all(&registry(), settings::PATH) {
            self.report_save(Err(error));
            return;
        }
        self.show_incident_log.set(true);
        let current_startup = self
            .with_state(|state| state.startup_state)
            .unwrap_or(StartupState::Disabled);
        let mut startup_error: Option<String> = None;
        if current_startup.is_enabled()
            && current_startup.can_toggle()
            && let Err(error) = startup::set_enabled(false)
        {
            startup_error = Some(format!("Could not update startup setting: {}", error));
        }

        self.last_saved_placement.set(None);
        self.was_maximized.set(false);
        // SAFETY: `self.controls.main` is a valid top-level HWND owned by `self`.
        unsafe {
            if IsZoomed(self.controls.main).as_bool() {
                let _ = ShowWindow(self.controls.main, SW_RESTORE);
            }
        }
        size_initial_window(self.controls.main, window_dpi(self.controls.main));
        self.with_state(|state| {
            state.top = settings::DEFAULT_TOP;
            state.range_index = 0;
            state.start_minimized = false;
            state.log_folder = None;
            let _ = state.engine.set_probes(engine::default_probes());
        });
        self.update_crash_folder();
        self.fill_folder();
        self.set_folder_hint("");
        set_text(self.controls.field, "");
        self.set_hint(None);
        self.refresh_startup_controls();
        if let Some(error) = startup_error {
            self.set_startup_hint(&error);
        }
        self.probe_scroll.set(0);
        self.fill_addresses();
        self.layout();
        self.refresh(Local::now());
    }

    /// The text a control's tooltip shows; none for an empty text.
    fn set_tip(&self, control: HWND, text: &str) {
        let tips = self.controls.tips;
        if tips.is_invalid() {
            return;
        }
        let mut text = wide(text);
        let tool = tool_info(self.controls.main, control, text.as_mut_ptr());
        // SAFETY: `tool` and `text` are live on the stack for the synchronous `SendMessageW`.
        unsafe {
            SendMessageW(
                tips,
                TTM_UPDATETIPTEXTW,
                None,
                Some(LPARAM(&tool as *const _ as isize)),
            );
        }
    }

    /// Adds what is in the field to the list. A usable address is probed at
    /// once and the field is emptied; anything else stays in the field, in
    /// red, with a line under it that says why, and nothing is saved.
    fn add_address(&self) {
        let typed = get_text(self.controls.field);
        match self.with_state(|state| state.engine.add_probe(&typed)) {
            Some(Ok(_)) => {
                set_text(self.controls.field, "");
                self.set_hint(None);
                // Scroll so the newly added probe is visible if the list overflows.
                let total = self
                    .with_state(|state| state.engine.probes().len())
                    .unwrap_or(0);
                let visible = self.probe_visible_rows.get().max(1);
                self.probe_scroll.set(total.saturating_sub(visible));
                self.address_list_changed();
            }
            Some(Err(error)) => self.set_hint(error.hint()),
            None => {}
        }
    }

    fn remove_address(&self, slot: usize) {
        let probe_index = self.probe_scroll.get() + slot;
        if self.with_state(|state| state.engine.remove_probe(probe_index)) == Some(true) {
            self.address_list_changed();
        }
    }

    fn restore_default_probes(&self) {
        let restored = self.with_state(|state| state.engine.set_probes(engine::default_probes()));
        if let Some(Ok(())) = restored {
            self.address_list_changed();
        }
    }

    /// After the engine has taken a different list: saves it, shows it, and
    /// leaves the keyboard on something that is still there.
    fn address_list_changed(&self) {
        let probes = match self.with_state(|state| state.engine.probes().to_vec()) {
            Some(probes) => probes,
            None => return,
        };
        // The defaults are not saved: no value means the defaults.
        let saved: Vec<String> = probes.iter().map(|probe| probe.to_string()).collect();
        let value = if probes == engine::default_probes() {
            None
        } else {
            Some(&saved[..])
        };
        self.report_save(settings::save_providers(&registry(), settings::PATH, value));
        self.fill_addresses();
        self.layout();
        self.fit_active_panel();
        let main = self.controls.main;
        let usable = |hwnd: HWND| {
            // SAFETY: querying visibility and enabled state of a UI-thread window handle.
            unsafe {
                hwnd != main
                    && !hwnd.is_invalid()
                    && IsWindowVisible(hwnd).as_bool()
                    && IsWindowEnabled(hwnd).as_bool()
            }
        };
        // SAFETY: `GetActiveWindow` and `GetFocus` query UI-thread window handles.
        let current = unsafe {
            if GetActiveWindow() == main {
                GetFocus()
            } else {
                self.last_focus.get()
            }
        };
        if !usable(current) {
            self.focus(self.settings_home());
        }
        // Which addresses count may have changed, and the numbers with it.
        self.refresh(Local::now());
    }

    /// Asks for a folder for the logs. One that cannot be written to is
    /// turned down, with a line that says so, and the logs stay where they
    /// were. Choosing Documents goes back to saving nothing.
    fn change_log_folder(&self) {
        let folder = match pick_folder(self.controls.main) {
            Some(folder) => folder,
            None => return,
        };
        if !folder_is_writable(&folder) {
            self.set_folder_hint(FOLDER_NOT_WRITABLE);
            return;
        }
        self.set_folder_hint("");
        let same = engine::documents_dir().is_ok_and(|documents| {
            match (
                std::fs::canonicalize(&folder),
                std::fs::canonicalize(&documents),
            ) {
                (Ok(chosen), Ok(default)) => chosen == default,
                _ => folder == documents,
            }
        });
        self.set_log_folder(if same { None } else { Some(folder) });
    }

    fn set_log_folder(&self, folder: Option<PathBuf>) {
        let changed = self
            .with_state(|state| std::mem::replace(&mut state.log_folder, folder.clone()) != folder);
        if changed == Some(true) {
            let text = folder.as_ref().map(|folder| folder.display().to_string());
            self.report_save(settings::save_log_folder(
                &registry(),
                settings::PATH,
                text.as_deref(),
            ));
        }
        self.update_crash_folder();
        self.fill_folder();
    }

    /// Keeps the crash log beside the other logs (see
    /// `utils::install_panic_hook`).
    fn update_crash_folder(&self) {
        let chosen = self.with_state(|state| state.log_folder.clone()).flatten();
        utils::set_crash_folder(chosen.or_else(|| engine::documents_dir().ok()));
    }

    fn fill_folder(&self) {
        let chosen = self.with_state(|state| state.log_folder.clone()).flatten();
        let path = match chosen.map(Ok).unwrap_or_else(engine::documents_dir) {
            Ok(folder) => folder.display().to_string(),
            // Nothing is chosen and Windows does not say where Documents is.
            Err(_) => "Documents (not found)".to_string(),
        };
        set_text(self.controls.folder, &path);
        // The row shows a long path with its middle left out.
        self.set_tip(self.controls.folder, &path);
        invalidate(self.controls.folder);
    }

    fn min_window_height(&self, dpi: u32) -> Option<i32> {
        let mode = incident_panel_mode(self.show_incident_log.get());
        let mut height = ui_layout::chart_min_client_height(dpi, mode);
        if self.settings_shown.get() {
            let (rows, _) = self.address_list();
            height = height.max(ui_layout::settings_min_client_height(dpi, rows));
        }
        let mut rect = RECT {
            bottom: height,
            ..Default::default()
        };
        // SAFETY: `rect` is a live stack `RECT` in/out parameter.
        match unsafe {
            AdjustWindowRectExForDpi(&mut rect, MAIN_STYLE, false, WINDOW_EX_STYLE(0), dpi)
        } {
            Ok(()) => Some(rect.bottom - rect.top),
            Err(error) => {
                self.app_log_write(
                    &format!("Could not measure the minimum window height: {error}"),
                    false,
                );
                None
            }
        }
    }

    /// Grow for the newly active panel without moving or activating the window.
    fn fit_active_panel(&self) {
        let main = self.controls.main;
        let needed = match self.min_window_height(window_dpi(main)) {
            Some(needed) => needed,
            None => return,
        };
        // SAFETY: `main` is a valid top-level HWND owned by `self`; `window` is a live stack `RECT`.
        unsafe {
            if IsZoomed(main).as_bool() || IsIconic(main).as_bool() {
                return;
            }
            let mut window = RECT::default();
            if let Err(error) = GetWindowRect(main, &mut window) {
                self.app_log_write(&format!("Could not measure the window: {error}"), true);
                return;
            }
            if window.bottom - window.top < needed
                && let Err(error) = SetWindowPos(
                    main,
                    None,
                    0,
                    0,
                    window.right - window.left,
                    needed,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            {
                self.app_log_write(&format!("Could not fit the active panel: {error}"), true);
            }
        }
    }

    // ----- window messages ------------------------------------------------

    /// Minimising sends the window to the notification area. A tray program
    /// spends nearly all its time there, so it lets go of what only drawing
    /// needs: the chart's Direct2D resources, and then every page of memory
    /// Windows can take back until it is touched again.
    fn hide_to_tray(&self) {
        let was_hidden = self.hidden.replace(true);
        self.leave_incidents();
        self.pill_renderer.take();
        // SAFETY: `self.controls.main` is a valid top-level HWND owned by `self`.
        unsafe {
            let _ = ShowWindow(self.controls.main, SW_HIDE);
        }
        if was_hidden {
            return;
        }
        let renderer = self.with_state(|state| state.renderer.take());
        drop(renderer);
        // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle;
        // passing `usize::MAX` for both bounds is the documented trim-working-set request.
        unsafe {
            // Both sizes at the maximum mean "trim the working set now".
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    fn save_window_placement(&self) {
        if !self.ready_to_save_placement.get() {
            return;
        }
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: `self.controls.main` is a valid top-level HWND and `wp.length` is set.
        if unsafe { GetWindowPlacement(self.controls.main, &mut wp) }.is_err() {
            return;
        }
        let rc = wp.rcNormalPosition;
        if rc.right <= rc.left || rc.bottom <= rc.top {
            return;
        }
        let placement = settings::WindowPlacement {
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
            maximized: self.was_maximized.get(),
        };
        if self.last_saved_placement.get() == Some(placement) {
            return;
        }
        if settings::save_window_placement(&registry(), settings::PATH, placement).is_ok() {
            self.last_saved_placement.set(Some(placement));
        }
    }

    fn restore_from_tray(&self) {
        if self.hidden.replace(false) {
            // Ready before the window is on screen, so it opens drawn.
            self.create_renderer();
            self.refresh(Local::now());
        }
        let show_cmd = if self.was_maximized.get() {
            SW_SHOWMAXIMIZED
        } else {
            SW_RESTORE
        };
        // SAFETY: `main` and `chart` are valid HWNDs owned by `self`.
        unsafe {
            let _ = ShowWindow(self.controls.main, show_cmd);
            let _ = SetForegroundWindow(self.controls.main);
            let _ = UpdateWindow(self.controls.main);
            let _ = UpdateWindow(self.controls.chart);
        }
    }

    /// Never fatal: without a renderer the chart area stays blank and the
    /// rest of the window works.
    fn create_renderer(&self) {
        let (width, height) = client_size(self.controls.chart);
        let dpi = window_dpi(self.controls.main);
        match ChartRenderer::new(width.max(0) as u32, height.max(0) as u32, dpi as f32) {
            Ok(renderer) => {
                self.with_state(|state| state.renderer = Some(renderer));
            }
            Err(error) => {
                self.app_log_write(&format!("Chart setup issue: {}", error.message()), true);
            }
        }
    }

    fn on_tray_message(&self, wparam: WPARAM, lparam: LPARAM) {
        match tray::decode_event(wparam, lparam) {
            Some(TrayEvent::Restore) => self.restore_from_tray(),
            Some(TrayEvent::Menu { x, y }) => {
                // Version 4 reports the anchor, but not on every Windows build
                // for every input; fall back to the pointer.
                let mut point = POINT { x, y };
                if (x, y) == (0, 0) {
                    // SAFETY: `point` is a live stack `POINT` out-parameter.
                    unsafe {
                        let _ = GetCursorPos(&mut point);
                    }
                }
                match self.tray.show_menu(point.x, point.y) {
                    Some(MenuCommand::SaveSamples) => self.export_samples(),
                    None => {}
                }
            }
            None => {}
        }
    }

    fn on_command(&self, wparam: WPARAM) {
        let (id, code) = (low_word(wparam.0) as usize, high_word(wparam.0));
        match (id, code) {
            // Enter. Owner-drawn buttons are not "push buttons" to the dialog
            // manager, so it reports a default-button press instead. In the
            // field Enter adds the address; on a button it presses that
            // button, except the back arrow: Enter never closes the settings
            // panel (a click, Esc and Alt+Left do).
            (ID_ENTER, _) => {
                // SAFETY: `GetFocus` queries the UI thread's focused window handle.
                let focus = unsafe { GetFocus() };
                if focus == self.controls.field {
                    self.add_address();
                } else if focus != self.controls.back && self.controls.is_button(focus) {
                    // SAFETY: `focus` is verified to be one of our child button controls.
                    unsafe {
                        SendMessageW(focus, BM_CLICK, None, None);
                    }
                }
            }
            // Esc.
            (ID_ESCAPE, _) => self.show_settings(false),
            (ID_MORE, BN_CLICKED) => self.show_more_menu(),
            (ID_SETTINGS, _) => self.show_settings(true),
            (id, _) if id == usize::from(ID_MESSAGES) => self.toggle_incident_log(),
            (ID_INCIDENT_TOGGLE, BN_CLICKED) => self.toggle_incident_log(),
            (ID_BACK, BN_CLICKED) => self.show_settings(false),
            (ID_ADD, BN_CLICKED) => self.add_address(),
            (ID_RESTORE, BN_CLICKED) => self.restore_default_probes(),
            (ID_CHANGE, BN_CLICKED) => self.change_log_folder(),
            (ID_STARTUP_TOGGLE, BN_CLICKED) => self.toggle_startup(),
            (ID_TRAY_TOGGLE, BN_CLICKED) => self.toggle_start_minimized(),
            (ID_RESET_SETTINGS, BN_CLICKED) => self.reset_all_settings(),
            (id, BN_CLICKED)
                if (ID_REMOVE_FIRST..ID_REMOVE_FIRST + MAX_ADDRESS_ROWS).contains(&id) =>
            {
                self.remove_address(id - ID_REMOVE_FIRST)
            }
            // Typing again takes away what was said about the last attempt.
            (ID_FIELD, EN_CHANGE) => self.set_hint(None),
            // The field's outline shows whether it has the keyboard.
            (ID_FIELD, EN_SETFOCUS) | (ID_FIELD, EN_KILLFOCUS) => self.redraw_field_frame(),
            (id, BN_CLICKED) if (ID_RANGE_FIRST..ID_RANGE_FIRST + RANGE_COUNT).contains(&id) => {
                self.select_range(id - ID_RANGE_FIRST)
            }
            (id, BN_CLICKED) if (ID_SCALE_FIRST..ID_SCALE_FIRST + SCALE_COUNT).contains(&id) => {
                self.select_scale(id - ID_SCALE_FIRST)
            }
            _ => {}
        }
    }

    fn on_main_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_SIZE => match wparam.0 as u32 {
                SIZE_MINIMIZED => self.hide_to_tray(),
                SIZE_MAXIMIZED => {
                    self.was_maximized.set(true);
                    self.layout_window(true);
                    self.save_window_placement();
                }
                SIZE_RESTORED => {
                    let changed = self.was_maximized.replace(false);
                    self.layout_window(true);
                    if changed {
                        self.save_window_placement();
                    }
                }
                _ => self.layout_window(true),
            },
            WM_EXITSIZEMOVE => self.save_window_placement(),
            WM_VSCROLL if HWND(lparam.0 as *mut c_void) == self.controls.probe_scrollbar => {
                let current = self.probe_scroll.get();
                let page = self.probe_visible_rows.get().max(1);
                let next = match SCROLLBAR_COMMAND(low_word(wparam.0) as i32) {
                    SB_LINEUP => current.saturating_sub(1),
                    SB_LINEDOWN => current.saturating_add(1),
                    SB_PAGEUP => current.saturating_sub(page),
                    SB_PAGEDOWN => current.saturating_add(page),
                    SB_THUMBTRACK | SB_THUMBPOSITION => high_word(wparam.0) as usize,
                    _ => current,
                };
                self.set_probe_scroll(next);
            }
            WM_MOUSEWHEEL if self.settings_shown.get() => {
                let delta = high_word(wparam.0) as i16;
                let current = self.probe_scroll.get();
                if delta > 0 {
                    self.set_probe_scroll(current.saturating_sub(1));
                } else if delta < 0 {
                    self.set_probe_scroll(current.saturating_add(1));
                }
            }
            WM_MOUSEWHEEL => {
                return self.incident_wheel(wparam, lparam).then_some(LRESULT(0));
            }
            WM_TIMER if wparam.0 == POLL_TIMER_ID => self.on_timer(),
            WM_COMMAND => self.on_command(wparam),
            WM_DRAWITEM => {
                // SAFETY: Windows passes a valid `DRAWITEMSTRUCT` pointer in `lparam` for `WM_DRAWITEM`.
                if let Some(item) = unsafe { (lparam.0 as *const DRAWITEMSTRUCT).as_ref() } {
                    self.draw_item(item);
                }
                return Some(LRESULT(1));
            }
            WM_ERASEBKGND => {
                self.erase_background(HDC(wparam.0 as *mut c_void));
                return Some(LRESULT(1));
            }
            // A read-only edit control asks with the "static" message.
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                let (dc, control) = (HDC(wparam.0 as *mut c_void), HWND(lparam.0 as *mut c_void));
                return Some(self.control_colours(dc, control));
            }
            tray::WM_TRAY => self.on_tray_message(wparam, lparam),
            WM_GETMINMAXINFO => {
                // SAFETY: Windows passes a valid mutable `MINMAXINFO` pointer in `lparam` for `WM_GETMINMAXINFO`.
                let info = unsafe { (lparam.0 as *mut MINMAXINFO).as_mut() };
                match (info, self.min_window_height(window_dpi(hwnd))) {
                    (Some(info), Some(least)) => {
                        info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(least);
                    }
                    _ => return None,
                }
            }
            WM_DPICHANGED => {
                // Ignore the DPI-scaled suggested rect while restoring a saved
                // placement across mixed-DPI monitors; otherwise Windows scales
                // the already-physical saved size by the DPI ratio on every launch.
                let suggested = if self.ready_to_save_placement.get() {
                    // SAFETY: Windows passes a valid `RECT` pointer in `lparam` for `WM_DPICHANGED`.
                    unsafe { (lparam.0 as *const RECT).as_ref() }.copied()
                } else {
                    None
                };
                self.on_dpi_changed(low_word(wparam.0), suggested);
            }
            WM_SETTINGCHANGE => {
                let setting = PCWSTR(lparam.0 as *const u16);
                // SAFETY: when non-null, `lparam` in `WM_SETTINGCHANGE` is a NUL-terminated UTF-16 string.
                let is_color_set = !setting.is_null()
                    && unsafe { setting.to_string() }.ok().as_deref() == Some("ImmersiveColorSet");
                if is_color_set {
                    self.apply_theme();
                }
                return None;
            }
            WM_ACTIVATE => {
                if low_word(wparam.0) == WA_INACTIVE {
                    // SAFETY: `GetFocus` and `IsChild` query UI-thread window handles.
                    let (focus, is_child) = unsafe {
                        let focus = GetFocus();
                        (focus, IsChild(hwnd, focus).as_bool())
                    };
                    if is_child {
                        self.last_focus.set(focus);
                    }
                }
                return None;
            }
            WM_SETFOCUS => {
                // SAFETY: `self.last_focus` holds a child HWND owned by `self`.
                unsafe {
                    let _ = SetFocus(Some(self.last_focus.get()));
                }
            }
            WM_CLOSE => {
                self.save_window_placement();
                self.write_timeouts_log();
                // SAFETY: `hwnd` is our main window receiving `WM_CLOSE`.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            WM_DESTROY => {
                self.leave_incidents();
                self.pill_renderer.take();
                self.tray.remove();
                // The renderer must go before its window does.
                let renderer = self.with_state(|state| state.renderer.take());
                drop(renderer);
                // SAFETY: `hwnd` is our main window being destroyed; stop the timer and exit the loop.
                unsafe {
                    let _ = KillTimer(Some(hwnd), POLL_TIMER_ID);
                    PostQuitMessage(0);
                }
            }
            _ if msg == self.taskbar_created => {
                // Explorer restarted and forgot every icon.
                self.register_tray();
            }
            _ if msg != 0 && msg == self.show_existing => {
                self.restore_from_tray();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// A panic must not unwind into USER32. Report it once; the
    /// message that failed gets default handling.
    fn report_panic(&self) {
        if !self.panic_reported.replace(true) {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                self.app_log_write("The Contrac window ran into a problem", true);
            }));
        }
    }

    /// Reads the saved settings. Anything unreadable or malformed falls back
    /// to its default and reports the problem.
    fn load_settings(&self) {
        let root = registry();
        let mut problems: Vec<String> = Vec::new();
        let top = settings::load_top(&root, settings::PATH).unwrap_or_else(|error| {
            problems.push(error.to_string());
            settings::DEFAULT_TOP
        });
        let range_index = match settings::load_time_range(&root, settings::PATH) {
            Ok(None) => 0,
            Ok(Some(seconds)) => match TIME_RANGES.iter().position(|r| r.seconds == seconds) {
                Some(index) => index,
                None => {
                    problems.push(format!(
                        "the saved time range ({} s) is not recognized; using the default",
                        seconds
                    ));
                    0
                }
            },
            Err(error) => {
                problems.push(error.to_string());
                0
            }
        };
        let start_minimized =
            settings::load_start_minimized(&root, settings::PATH).unwrap_or_else(|error| {
                problems.push(error.to_string());
                false
            });
        let probes = match settings::load_providers(&root, settings::PATH) {
            Ok(None) => None,
            Ok(Some(saved)) => {
                let probes = engine::parse_probes(&saved);
                if probes.is_none() {
                    problems.push(
                        "the saved probe addresses are not one to eight different IP addresses; using the defaults"
                            .to_string(),
                    );
                }
                probes
            }
            Err(error) => {
                problems.push(error.to_string());
                None
            }
        };
        let log_folder = settings::load_log_folder(&root, settings::PATH).unwrap_or_else(|error| {
            problems.push(error.to_string());
            None
        });
        self.show_incident_log.set(
            settings::load_show_incident_log(&root, settings::PATH).unwrap_or_else(|error| {
                problems.push(format!("Show messages: {error}"));
                true
            }),
        );
        let initial_placement = settings::load_window_placement(&root, settings::PATH)
            .unwrap_or_else(|error| {
                problems.push(error.to_string());
                None
            });
        self.with_state(|state| {
            state.top = top;
            state.range_index = range_index;
            state.start_minimized = start_minimized;
            state.initial_placement = initial_placement;
            state.log_folder = log_folder.map(PathBuf::from);
            if let Some(probes) = probes {
                // Cannot be refused: nothing has been sampled yet.
                let _ = state.engine.set_probes(probes);
            }
        });
        self.update_crash_folder();
        for problem in problems {
            self.app_log_write(&format!("Could not load a saved setting: {problem}"), true);
        }
    }

    /// Returns whether to start hidden in the system tray and any saved placement.
    fn start(&self) -> (bool, Option<settings::WindowPlacement>) {
        let release = utils::release_version();
        debug_line(&release.startup_message());
        self.with_state(|state| {
            let started = state.engine.started_at();
            state.incident_startup = [
                incident_start_line(
                    &LocaleTimes.date(&started),
                    &LocaleTimes.time(&started, true),
                ),
                format!("Contrac version: {}", release.header_version()),
            ];
        });
        self.load_settings();
        size_initial_window(self.controls.main, self.dpi());
        self.layout();

        let (start_minimized, initial_placement) = self
            .with_state(|state| (state.start_minimized, state.initial_placement))
            .unwrap_or((false, None));
        let start_minimized = start_minimized && std::env::var_os("CONTRAC_SHOW_WINDOW").is_none();
        if !start_minimized {
            self.create_renderer();
            self.refresh(Local::now());
        }
        self.app_log_write("Running", false);
        (start_minimized, initial_placement)
    }
}

type Handler = fn(&Shell, HWND, u32, WPARAM, LPARAM) -> Option<LRESULT>;

fn dispatch(handler: Handler, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        shell().and_then(|shell| handler(&shell, hwnd, msg, wparam, lparam))
    }));
    match handled {
        Ok(Some(result)) => result,
        Ok(None) => {
            // SAFETY: forwarding an unhandled window message to `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        Err(_) => {
            if let Some(shell) = shell() {
                shell.report_panic();
            }
            // SAFETY: forwarding a message whose handler panicked to `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

unsafe extern "system" fn main_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    dispatch(Shell::on_main_message, hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn chart_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    dispatch(Shell::on_chart_message, hwnd, msg, wparam, lparam)
}

fn load_icon(instance: HINSTANCE, size: i32, flags: IMAGE_FLAGS) -> HICON {
    // SAFETY: `w!("MAINICON")` is a static NUL-terminated resource name; `LR_SHARED`
    // returns a shared icon handle that does not need to be destroyed.
    unsafe {
        LoadImageW(
            Some(instance),
            w!("MAINICON"),
            IMAGE_ICON,
            size,
            size,
            flags | LR_SHARED,
        )
    }
    .map(|handle| HICON(handle.0))
    .unwrap_or_default()
}

/// One of the notification-area icons, at the size the taskbar draws them.
/// Not shared: a shared icon is cached at whatever size was asked for first.
fn load_tray_icon(id: u16) -> HICON {
    // SAFETY: querying the current module handle, system metrics, and loading an
    // embedded icon resource by integer ID.
    unsafe {
        let instance: HINSTANCE = match GetModuleHandleW(None) {
            Ok(module) => module.into(),
            Err(_) => return HICON::default(),
        };
        let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem());
        // A resource number travels in place of the pointer to a name.
        let resource = PCWSTR(id as usize as *const u16);
        LoadImageW(
            Some(instance),
            resource,
            IMAGE_ICON,
            size,
            size,
            IMAGE_FLAGS(0),
        )
        .map(|handle| HICON(handle.0))
        .unwrap_or_default()
    }
}

fn register_classes(instance: HINSTANCE, large_icon: HICON, small_icon: HICON) -> Result<()> {
    // SAFETY: `IDC_ARROW`, `MAIN_CLASS`, and `CHART_CLASS` are valid static identifiers;
    // `main_proc` and `chart_proc` are `extern "system"` window procedures.
    unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        // No class background brush for either: the main window erases itself in
        // the theme's colour and the chart paints every pixel.
        let main = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(main_proc),
            hInstance: instance,
            hIcon: large_icon,
            hIconSm: small_icon,
            hCursor: cursor,
            lpszClassName: MAIN_CLASS,
            ..Default::default()
        };
        let chart = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(chart_proc),
            hInstance: instance,
            hCursor: cursor,
            lpszClassName: CHART_CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&main) == 0 || RegisterClassExW(&chart) == 0 {
            return Err(anyhow!("Failed to register the window classes"));
        }
    }
    Ok(())
}

/// Sizes the window so its client area is the initial size at the DPI of the
/// monitor it opened on.
fn size_initial_window(main: HWND, dpi: u32) {
    let (width, height) = ui_layout::INITIAL_CLIENT_SIZE;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: ui_layout::scale(width, dpi),
        bottom: ui_layout::scale(height, dpi),
    };
    // SAFETY: `rect` is a live stack `RECT` and `main` is a valid top-level HWND.
    unsafe {
        if AdjustWindowRectExForDpi(&mut rect, MAIN_STYLE, false, WINDOW_EX_STYLE(0), dpi).is_ok() {
            let _ = SetWindowPos(
                main,
                None,
                0,
                0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

// WS_CLIPCHILDREN: the window's own background erase must not paint over the
// chart, which Direct2D presents outside WM_PAINT's clipping.
const MAIN_STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0);

/// Builds the window, starts the pingers and runs the message loop until the
/// window is closed.
pub fn run(engine: Engine) -> Result<()> {
    // The folder picker is a COM object and ShellExecuteW may hand the
    // folder to a COM shell extension; both need a single-threaded
    // apartment. Direct2D does not care.
    // SAFETY: initializing COM STA on the main UI thread before creating windows.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

    // SAFETY: `GetModuleHandleW(None)` returns the current executable's module handle.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .context("Failed to init app")?
        .into();
    let large_icon = load_icon(instance, 0, LR_DEFAULTSIZE);
    // SAFETY: `GetSystemMetrics` takes only a constant index.
    let small_icon = load_icon(
        instance,
        unsafe { GetSystemMetrics(SM_CXSMICON) },
        IMAGE_FLAGS(0),
    );
    register_classes(instance, large_icon, small_icon)?;

    // SAFETY: `MAIN_CLASS` was registered above and `WINDOW_TITLE` is a static PCWSTR.
    let main = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            MAIN_CLASS,
            WINDOW_TITLE,
            MAIN_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .context("Failed to build UI")?;
    let dpi = window_dpi(main);
    let controls = create_controls(main, instance).context("Failed to build UI")?;
    let fonts = Fonts::create(main, dpi);

    let now = Local::now();
    let shell = Rc::new(Shell {
        controls,
        tray: Tray::new(main, small_icon, large_icon),
        taskbar_created: tray::taskbar_created_message(),
        show_existing: show_existing_message(),
        last_focus: Cell::new(controls.ranges[0]),
        show_incident_log: Cell::new(true),
        problem_alerts: ProblemAlerts::new(),
        panic_reported: Cell::new(false),
        dark: Cell::new(false),
        fonts: Cell::new(fonts),
        hairline: Cell::new(Rect::default()),
        settings_shown: Cell::new(false),
        chart_layout: Cell::new(None),
        incident_viewport: IncidentViewport::default(),
        pill_renderer: RefCell::default(),
        pill_render_failed: Cell::new(false),
        rules: Cell::new([Rect::default(); MAX_RULES]),
        field_frame: Cell::new(Rect::default()),
        field_invalid: Cell::new(false),
        address_views: RefCell::new(Vec::new()),
        probe_scroll: Cell::new(0),
        probe_visible_rows: Cell::new(ui_layout::MIN_VISIBLE_ADDRESS_ROWS),
        hot: Cell::new(HWND::default()),
        hidden: Cell::new(false),
        was_maximized: Cell::new(false),
        ready_to_save_placement: Cell::new(false),
        last_saved_placement: Cell::new(None),
        taskbar_light: Cell::new(false),
        tray_icon: Cell::new((0, HICON::default())),
        state: RefCell::new(State {
            engine,
            top: settings::DEFAULT_TOP,
            log_folder: None,
            start_minimized: false,
            initial_placement: None,
            startup_state: StartupState::Disabled,
            range_index: 0,
            bucket_seconds: 1,
            chart_width: 0,
            last_full_update: Instant::now(),
            bars: Vec::new(),
            outage_spans: Vec::new(),
            window_end: chart_model::window_end(now, 1),
            hover: None,
            tracking_mouse: false,
            renderer: None,
            render_failed: false,
            incident_position: IncidentPosition::default(),
            incident_startup: Default::default(),
            rows: Vec::new(),
            offline: false,
            captions: Default::default(),
            dpi,
        }),
    });
    SHELL.with(|slot| *slot.borrow_mut() = Some(shell.clone()));

    // Every button reports the pointer, for its fill (see `button_proc`).
    for button in controls.buttons() {
        // SAFETY: `button` is a valid child button HWND and `button_proc` is a valid subclass proc.
        let _ = unsafe { SetWindowSubclass(button, Some(button_proc), BUTTON_SUBCLASS_ID, 0) };
    }
    // SAFETY: outages is our live child HWND and incident_proc is a valid subclass callback.
    if !unsafe {
        SetWindowSubclass(
            controls.outages,
            Some(incident_proc),
            INCIDENT_SUBCLASS_ID,
            0,
        )
    }
    .as_bool()
    {
        return Err(anyhow!("Could not set up scrolling for messages"));
    }
    if !controls.tips.is_invalid() {
        // Wide enough for the sentence about local addresses on two
        // lines; a long path wraps instead of running off the screen.
        let width = ui_layout::scale(320, dpi) as isize;
        // SAFETY: `controls.tips` is a valid tooltip control; `TTM_SETMAXTIPWIDTH` takes an integer width.
        unsafe {
            SendMessageW(controls.tips, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(width)));
        }
    }

    shell.apply_fonts(fonts);
    // Rounded corners are the Windows 11 default; asking is harmless and
    // fails cleanly on Windows 10 and Server 2022.
    let corners = DWMWCP_ROUND;
    // SAFETY: `corners` is a live stack value matching `DWMWA_WINDOW_CORNER_PREFERENCE`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            main,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corners as *const _ as *const c_void,
            std::mem::size_of_val(&corners) as u32,
        );
    }
    shell.apply_theme();
    let (start_minimized, saved_placement) = shell.start();

    shell.register_tray();
    // SAFETY: `main` is a valid top-level HWND; `KillTimer` is called in `WM_DESTROY`.
    if unsafe { SetTimer(Some(main), POLL_TIMER_ID, POLL_MILLIS, None) } == 0 {
        return Err(anyhow!("Failed to start the polling timer"));
    }
    if let Some(saved) = saved_placement {
        shell.last_saved_placement.set(Some(saved));
        shell.was_maximized.set(saved.maximized);
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: if start_minimized {
                SW_HIDE.0 as u32
            } else if saved.maximized {
                SW_SHOWMAXIMIZED.0 as u32
            } else {
                SW_SHOWNORMAL.0 as u32
            },
            rcNormalPosition: RECT {
                left: saved.left,
                top: saved.top,
                right: saved.right,
                bottom: saved.bottom,
            },
            ..Default::default()
        };
        // SAFETY: `main` is a valid top-level HWND and `wp.length` is set;
        // `SetWindowPlacement` automatically clamps off-screen coordinates onto a visible monitor.
        if let Err(error) = unsafe { SetWindowPlacement(main, &wp) } {
            shell.app_log_write(
                &format!("Could not restore the window placement: {error}"),
                false,
            );
        }
        let restored_dpi = window_dpi(main);
        if restored_dpi != dpi {
            shell.on_dpi_changed(restored_dpi, None);
        }
        let saved_bottom = wp.rcNormalPosition.bottom;
        if let Some(least) = shell.min_window_height(restored_dpi) {
            wp.rcNormalPosition.bottom =
                saved_bottom.max(wp.rcNormalPosition.top.saturating_add(least));
        }
        if restored_dpi != dpi || wp.rcNormalPosition.bottom != saved_bottom {
            // Re-apply once the window is on the target monitor's DPI so mixed-DPI
            // multi-monitor setups use the saved physical size, with the height floored.
            // SAFETY: `main` is a valid top-level HWND and `wp.length` is set.
            if let Err(error) = unsafe { SetWindowPlacement(main, &wp) } {
                shell.app_log_write(
                    &format!("Could not adjust the restored window placement: {error}"),
                    false,
                );
            }
        }
        if start_minimized {
            shell.hide_to_tray();
        }
    } else if start_minimized {
        shell.hide_to_tray();
    } else {
        // As whoever started the program asked (normally: shown and active).
        // A launcher that asks for "shown, not activated" gets that, so the
        // window never takes the keyboard from what the user is doing. The
        // focus goes to a control when the window is activated (WM_SETFOCUS).
        // SAFETY: `main` is a valid top-level HWND.
        unsafe {
            let _ = ShowWindow(main, SW_SHOWDEFAULT);
        }
    }
    shell.ready_to_save_placement.set(true);

    shell.with_state(|state| state.engine.spawn_pingers());

    let mut message = MSG::default();
    // 0 is WM_QUIT and -1 an error; either way the loop is over.
    // SAFETY: `message` is a live stack `MSG` used by the standard Win32 message loop on `main`.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        // Alt+Left goes back, as it does wherever there is a back arrow.
        if message.message == WM_SYSKEYDOWN
            && message.wParam.0 == VK_LEFT.0 as usize
            && shell.settings_shown.get()
        {
            shell.show_settings(false);
            continue;
        }
        // Gives the plain window a dialog's Tab, arrow, Enter and Esc handling.
        // SAFETY: `main` and `message` are valid on the UI thread.
        unsafe {
            if !IsDialogMessageW(main, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    SHELL.with(|slot| slot.borrow_mut().take());
    shell.fonts.get().delete();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_font_is_larger_than_text_and_fits_the_button() {
        use windows::Win32::Graphics::Gdi::{GetTextMetricsW, TEXTMETRICW};

        for (dpi, limit) in [(96, 24), (192, 48)] {
            let window = HWND::default();
            let fonts = Fonts::create(window, dpi);
            // SAFETY: A null HWND requests the screen DC. Restore each previous
            // selection and release the DC before deleting the fonts.
            let [back, text] = unsafe {
                let dc = GetDC(None);
                let heights = [fonts.back, fonts.text].map(|font| {
                    let previous = SelectObject(dc, font.into());
                    let mut metrics = TEXTMETRICW::default();
                    let measured = GetTextMetricsW(dc, &mut metrics);
                    SelectObject(dc, previous);
                    (!previous.is_invalid() && measured.as_bool()).then_some(metrics.tmHeight)
                });
                ReleaseDC(None, dc);
                heights
            };
            fonts.delete();
            let back = back.expect("measure back font");
            let text = text.expect("measure text font");
            assert!(back > text && back <= limit, "{dpi} DPI: {back} vs {text}");
        }
    }

    #[test]
    fn build_menu_preserves_separator_and_checked_states() {
        struct OwnedMenu(HMENU);

        impl Drop for OwnedMenu {
            fn drop(&mut self) {
                // SAFETY: This guard owns the popup menu.
                let _ = unsafe { DestroyMenu(self.0) };
            }
        }

        for (checked, expected) in [(true, MFS_CHECKED), (false, MFS_UNCHECKED)] {
            let menu = OwnedMenu(
                build_menu(&[
                    MenuEntry::Separator,
                    MenuEntry::Item {
                        id: MENU_MESSAGES,
                        label: "Messages",
                        checked,
                    },
                ])
                .expect("build popup menu"),
            );
            let info = |position| {
                let mut info = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STATE,
                    ..Default::default()
                };
                // SAFETY: The guard keeps the menu live, and `info` is a valid output buffer.
                unsafe { GetMenuItemInfoW(menu.0, position, true, &mut info) }
                    .expect("read native menu item");
                info
            };
            assert_eq!(info(0).fType, MFT_SEPARATOR);
            assert_eq!(info(1).fState & MFS_CHECKED, expected);
        }
    }

    #[test]
    fn incident_rows_use_the_bottom_slots_when_the_pane_is_partly_filled() {
        assert_eq!(incident_rows_top(10, 100, 2, 18), 64);
        assert_eq!(incident_rows_top(10, 100, 5, 18), 10);
        assert_eq!(incident_rows_top(10, 100, 6, 18), 10);
        assert_eq!(incident_rows_top(10, 10, 2, 18), 10);
        assert_eq!(incident_rows_top(10, 9, 2, 18), 10);
    }

    #[test]
    fn incident_start_copy_uses_the_localized_date_and_time() {
        assert_eq!(
            incident_start_line("12/11/2026", "7:32:09 AM"),
            "Started on 12/11/2026 7:32:09 AM"
        );
    }

    #[test]
    fn incident_keyboard_claims_only_scroll_keys_and_end_resumes_following() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
        let mut position = IncidentPosition::Inspecting(ScrollAnchor::Incident(6));
        let page = position.reconcile(0, 24, 5, false);
        for (key, target) in [
            (VK_UP, 7),
            (VK_DOWN, 9),
            (VK_PRIOR, 3),
            (VK_NEXT, 13),
            (VK_HOME, 0),
            (VK_END, 19),
        ] {
            assert_eq!(incident_key_target(page, key), Some(target));
            assert_eq!(
                incident_dialog_code(Some(WPARAM(key.0 as usize))).0,
                (DLGC_WANTARROWS | DLGC_WANTMESSAGE) as isize
            );
        }
        assert_eq!(incident_dialog_code(None).0, DLGC_WANTARROWS as isize);
        assert_eq!(
            incident_dialog_code(Some(WPARAM(VK_TAB.0 as usize))).0,
            DLGC_WANTARROWS as isize
        );
        assert_eq!(incident_key_target(page, VK_TAB), None);
        position.select(0, page, incident_key_target(page, VK_END).unwrap());
        assert_eq!(position, IncidentPosition::FollowLatest);
    }

    #[test]
    fn incident_visibility_tracks_the_checkbox_and_active_panel() {
        for (shown, settings, visible) in [
            (true, false, true),
            (true, true, false),
            (false, true, false),
            (false, false, false),
            (true, false, true),
        ] {
            let layout = ui_layout::layout(640, 480, 96, incident_panel_mode(shown));
            assert_eq!(
                incident_pane_visible(settings, layout.incident_capacity),
                visible
            );
        }
    }

    #[test]
    fn empty_problem_bodies_neither_queue_nor_send() {
        let alerts = ProblemAlerts::new();
        let now = Instant::now();
        for message in ["", "\0detail"] {
            alerts.report(message, now, |_| panic!("sent before registration"));
        }
        assert!(
            alerts
                .pending_problem_alerts
                .borrow()
                .as_ref()
                .unwrap()
                .is_empty()
        );
        alerts.finish_registration(true, |_| panic!("drained an empty alert"));
        for message in ["", "\0detail"] {
            alerts.report(message, now, |_| panic!("sent an empty alert"));
        }
        assert!(alerts.recent_attempts.borrow().is_empty());
    }

    #[test]
    fn startup_and_live_problem_alerts_deduplicate_only_invisible_differences() {
        let full = "x".repeat(255);
        let short = "y".repeat(63);
        let visible_a = format!("{short}A");
        let visible_b = format!("{short}B");
        let messages = [
            format!("{full}A"),
            format!("{full}B"),
            "problem\0A".to_string(),
            "problem\0B".to_string(),
            visible_a.clone(),
            visible_b.clone(),
        ];
        let expected = [full, "problem".to_string(), visible_a, visible_b];
        for registered in [false, true] {
            let alerts = ProblemAlerts::new();
            let mut sent = Vec::new();
            let now = Instant::now();
            if registered {
                alerts.finish_registration(true, |_| panic!("nothing is queued"));
            }
            for message in &messages {
                alerts.report(message, now, |body| sent.push(body.to_owned()));
            }
            if !registered {
                assert!(sent.is_empty());
                alerts.finish_registration(true, |body| sent.push(body.to_owned()));
            }
            assert_eq!(sent, expected);
        }
    }

    #[test]
    fn startup_alerts_drain_once_after_success_and_seed_live_suppression() {
        let alerts = ProblemAlerts::new();
        let now = Instant::now();
        let mut sent = Vec::new();
        for message in ["A", "A", "B"] {
            alerts.report(message, now, |body| sent.push(body.to_owned()));
        }
        alerts.finish_registration(false, |body| sent.push(body.to_owned()));
        assert!(sent.is_empty());
        alerts.finish_registration(true, |body| sent.push(body.to_owned()));
        alerts.finish_registration(true, |body| sent.push(body.to_owned()));
        for message in ["A", "B"] {
            alerts.report(message, now, |body| sent.push(body.to_owned()));
        }
        assert_eq!(sent, ["A", "B"]);
    }

    #[test]
    fn startup_queue_keeps_the_newest_32_distinct_alerts() {
        let alerts = ProblemAlerts::new();
        let now = Instant::now();
        for i in (0..32).chain([0, 32, 33]) {
            alerts.report(&i.to_string(), now, |_| panic!("sent before registration"));
        }
        let mut sent = Vec::new();
        alerts.finish_registration(true, |body| sent.push(body.parse::<u32>().unwrap()));
        assert_eq!(sent, (2..34).collect::<Vec<_>>());
    }

    #[test]
    fn live_repeats_do_not_extend_the_30_second_window() {
        use std::time::Duration;
        let alerts = ProblemAlerts::new();
        alerts.finish_registration(true, |_| panic!("nothing is queued"));
        let now = Instant::now();
        let mut sent = Vec::new();
        for (body, millis) in [("A", 0), ("B", 1), ("A", 2), ("A", 29_999)] {
            alerts.report(body, now + Duration::from_millis(millis), |body| {
                sent.push(body.to_owned())
            });
        }
        assert_eq!(sent, ["A", "B"]);
        alerts.report("A", now + Duration::from_secs(30), |body| {
            sent.push(body.to_owned())
        });
        assert_eq!(sent, ["A", "B", "A"]);
    }

    #[test]
    fn live_overflow_evicts_the_oldest_active_attempt_not_the_resent_alert() {
        use std::time::Duration;
        let alerts = ProblemAlerts::new();
        alerts.finish_registration(true, |_| panic!("nothing is queued"));
        let now = Instant::now();
        let later = now + Duration::from_secs(30);
        alerts.report("A", now, |_| {});
        alerts.report("B", now + Duration::from_secs(1), |_| {});
        for i in 0..30 {
            alerts.report(&i.to_string(), now + Duration::from_secs(2), |_| {});
        }
        let mut sent = Vec::new();
        for body in ["1", "A", "new", "A", "B"] {
            alerts.report(body, later, |body| sent.push(body.to_owned()));
        }
        assert_eq!(sent, ["A", "new", "B"]);
    }

    #[test]
    fn recording_a_live_attempt_before_sending_allows_reentrant_reports() {
        let alerts = ProblemAlerts::new();
        alerts.finish_registration(true, |_| panic!("nothing is queued"));
        let now = Instant::now();
        let mut sent = Vec::new();
        alerts.report("A", now, |body| {
            sent.push(body.to_owned());
            alerts.report("A", now, |_| panic!("repeated an in-flight attempt"));
            alerts.report("B", now, |body| sent.push(body.to_owned()));
        });
        assert_eq!(sent, ["A", "B"]);
    }

    #[test]
    fn hiding_incidents_redirects_active_and_remembered_focus_independently() {
        let pane = HWND(std::ptr::without_provenance_mut(1));
        let other = HWND(std::ptr::without_provenance_mut(2));
        assert_eq!(incident_focus_redirect(pane, pane, pane), (true, true));
        assert_eq!(incident_focus_redirect(pane, pane, other), (true, true));
        assert_eq!(incident_focus_redirect(pane, other, pane), (false, true));
        assert_eq!(incident_focus_redirect(pane, other, other), (false, false));
    }

    #[test]
    fn following_tracks_the_last_page_and_inspecting_keeps_its_anchor_through_eviction() {
        let mut position = IncidentPosition::default();
        let page = position.reconcile(0, 501, 5, false);
        assert_eq!(page.top, 496);
        for header in 0..2 {
            position.select(0, page, header);
            assert_eq!(
                position,
                IncidentPosition::Inspecting(ScrollAnchor::Header(header))
            );
            assert_eq!(position.reconcile(0, 502, 5, false).top, header);
            assert_eq!(position.reconcile(1, 502, 5, false).top, header);
        }
        position.select(0, page, 4);
        assert_eq!(position.reconcile(0, 502, 5, false).top, 4);
        assert_eq!(position.reconcile(1, 502, 5, false).top, 3);
        assert_eq!(position.reconcile(2, 502, 5, false).top, 2);
        let page = position.reconcile(3, 502, 5, false);
        assert_eq!(
            position,
            IncidentPosition::Inspecting(ScrollAnchor::Incident(2))
        );
        assert_eq!(page.top, 2);
        position.select(3, page, page.bottom());
        assert_eq!(position, IncidentPosition::FollowLatest);
        assert_eq!(position.reconcile(4, 502, 5, false).top, 497);
    }

    #[test]
    fn growing_the_visible_page_can_resume_follow_without_temporary_bounds_doing_so() {
        let mut position = IncidentPosition::Inspecting(ScrollAnchor::Incident(2));
        assert_eq!(position.reconcile(0, 7, 5, false).top, 2);
        assert_eq!(
            position,
            IncidentPosition::Inspecting(ScrollAnchor::Incident(2))
        );
        assert_eq!(position.reconcile(0, 7, 2, false).top, 4);
        assert_eq!(position.reconcile(0, 7, 5, true).top, 2);
        assert_eq!(position, IncidentPosition::FollowLatest);
        assert_eq!(position.reconcile(0, 8, 5, false).top, 3);

        let mut position = IncidentPosition::Inspecting(ScrollAnchor::Header(0));
        assert_eq!(position.reconcile(0, 5, 5, true).top, 0);
        assert_eq!(position.reconcile(0, 6, 5, false).top, 1);
    }

    #[test]
    fn leaving_incidents_resets_input_and_forces_scrollbar_sync_on_return() {
        let viewport = IncidentViewport::default();
        let mut position = IncidentPosition::Inspecting(ScrollAnchor::Header(1));
        let page = position.reconcile(0, 6, 3, false);
        assert!(viewport.needs_sync(page));
        assert_eq!(viewport.input_page(), Some(page));
        assert!(!viewport.needs_sync(page));
        viewport.wheel.set(60);
        viewport.hover.set(true);
        viewport.drag.set(Some(PillDrag { grab: 3, last_y: 7 }));
        viewport.leave();
        assert_eq!(viewport.input_page(), None);
        assert_eq!(viewport.wheel.get(), 0);
        assert!(!viewport.hover.get());
        assert!(viewport.drag.get().is_none());
        let grew = viewport.grew(5);
        assert!(!grew);
        assert_eq!(position.reconcile(0, 6, 5, grew).top, 1);
        assert_eq!(
            position,
            IncidentPosition::Inspecting(ScrollAnchor::Header(1))
        );
        assert!(viewport.needs_sync(page));
        let fits = position.reconcile(0, 3, 5, false);
        assert!(viewport.needs_sync(fits));
        assert_eq!(viewport.input_page(), None);
        assert!(!viewport.needs_sync(fits));
        viewport.leave();
        assert!(viewport.needs_sync(fits));
    }

    #[test]
    fn wheel_accumulates_signed_deltas_and_discards_outward_motion_at_the_edges() {
        let mut page = IncidentPage {
            total_rows: 20,
            visible: 5,
            top: 7,
        };
        let mut remainder = 0;
        assert_eq!(wheel_target(page, &mut remainder, -60, 3), 7);
        assert_eq!(wheel_target(page, &mut remainder, 30, 3), 7);
        assert_eq!(wheel_target(page, &mut remainder, -240, 3), 13);
        assert_eq!(remainder, -30);
        page.top = 13;
        assert_eq!(wheel_target(page, &mut remainder, -120, page.visible), 15);
        assert_eq!(remainder, 0);
        page.top = 15;
        assert_eq!(wheel_target(page, &mut remainder, -60, 3), 15);
        assert_eq!(remainder, 0);
        assert_eq!(wheel_target(page, &mut remainder, 60, 3), 15);
        assert_eq!(wheel_target(page, &mut remainder, 60, 3), 12);
        page.top = 0;
        assert_eq!(wheel_target(page, &mut remainder, 60, 3), 0);
        assert_eq!(remainder, 0);
        assert_eq!(wheel_target(page, &mut remainder, -120, 0), 0);
        page.total_rows = 5;
        assert_eq!(wheel_target(page, &mut remainder, -120, 3), 0);
    }

    #[test]
    fn rows_preserve_insertion_order_and_only_emphasize_the_newest_in_range() {
        let now = Local::now();
        let outages = [
            Outage {
                start: now - Duration::seconds(30),
                end: now - Duration::seconds(20),
            },
            Outage {
                start: now - Duration::seconds(50),
                end: now - Duration::seconds(35),
            },
        ];
        let startup = ["Started".to_string(), "Version".to_string()];
        let window_start = now - Duration::minutes(1);
        let page = IncidentPage {
            total_rows: 4,
            visible: 4,
            top: 0,
        };
        let rows = format_incident_rows(&startup, &outages, page, now, window_start, now);
        assert!(
            matches!(&rows[2], IncidentRow::Outage { duration, emphasized: false, .. }
            if *duration == outages[0].duration_text())
        );
        assert!(
            matches!(&rows[3], IncidentRow::Outage { duration, emphasized: true, .. }
            if *duration == outages[1].duration_text())
        );
        let mut painted = Vec::new();
        let caption = replace_incident_rows(&mut painted, rows.clone()).unwrap();
        assert_eq!(replace_incident_rows(&mut painted, rows), None);
        let no_overlap = format_incident_rows(
            &startup,
            &outages,
            page,
            now,
            window_start,
            now - Duration::seconds(55),
        );
        assert!(matches!(
            &no_overlap[3],
            IncidentRow::Outage {
                emphasized: false,
                ..
            }
        ));
        assert_eq!(
            replace_incident_rows(&mut painted, no_overlap),
            Some(caption)
        );
    }

    #[test]
    fn visible_rows_and_caption_follow_the_unified_page() {
        let now = Local::now();
        let startup = ["Started".to_string(), "Version".to_string()];
        let outages = [Outage {
            start: now - Duration::seconds(8),
            end: now,
        }; 4];
        let line = format!(
            "{}   {}",
            outages[0].start_text(now, &LocaleTimes),
            outages[0].duration_text()
        );
        for retained in [0, 1, 4] {
            let total = retained + 2;
            let mut all = vec![startup[0].clone(), startup[1].clone()];
            all.extend(std::iter::repeat_n(line.clone(), retained));
            for slots in [1, 2, 3, 5] {
                let mut position = IncidentPosition::FollowLatest;
                let page = position.reconcile(0, total, slots, false);
                let rows = format_incident_rows(
                    &startup,
                    &outages[..retained],
                    page,
                    now,
                    now - Duration::minutes(1),
                    now,
                );
                assert_eq!(page.visible, slots);
                assert_eq!(
                    replace_incident_rows(&mut Vec::new(), rows),
                    Some(all[total.saturating_sub(slots)..].join("\r\n"))
                );
            }
        }
    }

    #[test]
    fn a_five_slot_viewport_only_scrolls_after_the_fifth_row() {
        let mut inspecting = IncidentPosition::FollowLatest;
        let short = inspecting.reconcile(0, 2, 1, false);
        inspecting.select(0, short, 0);

        for mut position in [IncidentPosition::FollowLatest, inspecting] {
            let following = position == IncidentPosition::FollowLatest;
            let viewport = IncidentViewport::default();
            for total in 2..=6 {
                assert!(!viewport.grew(5));
                let page = position.reconcile(0, total, 5, viewport.grew(5));
                assert_eq!(page.visible, 5);
                assert_eq!(page.bottom(), usize::from(total == 6));
                assert_eq!(page.top, usize::from(following && total == 6));
                assert!(viewport.needs_sync(page));
                assert_eq!(viewport.input_page(), (total == 6).then_some(page));
            }
            if !following {
                assert_eq!(
                    position,
                    IncidentPosition::Inspecting(ScrollAnchor::Header(0))
                );
            }
        }
    }
}
