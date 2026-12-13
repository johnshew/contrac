//! Notification-area icon: tooltip, click and menu events, balloon
//! notifications. The icon belongs to a window, which receives `WM_TRAY`.

use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_LARGE_ICON, NIIF_USER, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HICON, MF_STRING, PostMessageW,
    RegisterWindowMessageW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL,
};
use windows::core::{PCWSTR, w};

/// The message the icon's window receives for pointer and keyboard events.
pub const WM_TRAY: u32 = WM_APP + 1;

const ICON_ID: u32 = 1;
const TOOLTIP: &str = "Connection Tracker";
/// The status balloon's body line; its message goes in the title.
const BALLOON_TEXT: &str = "Status";
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

/// A command chosen from the icon's context menu.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum MenuCommand {
    SaveSamples,
}

const MENU_ITEMS: [(MenuCommand, &str, PCWSTR); 1] =
    [(MenuCommand::SaveSamples, "Save Samples", w!("Save Samples"))];

/// What the user did to the icon.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum TrayEvent {
    /// Left click, or Enter/Space with the icon focused.
    Restore,
    /// Right click or the keyboard's menu key; where to anchor the menu, in
    /// screen coordinates.
    Menu { x: i32, y: i32 },
}

/// Decodes a `WM_TRAY` message as `NOTIFYICON_VERSION_4` sends it: the event
/// in the low word of `lparam`, the anchor point packed into `wparam`.
pub fn decode_event(wparam: WPARAM, lparam: LPARAM) -> Option<TrayEvent> {
    match (lparam.0 as u32) & 0xffff {
        WM_LBUTTONUP | NIN_KEYSELECT => Some(TrayEvent::Restore),
        WM_CONTEXTMENU => Some(TrayEvent::Menu {
            // Signed: monitors left of or above the primary have negative coordinates.
            x: (wparam.0 & 0xffff) as u16 as i16 as i32,
            y: ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32,
        }),
        _ => None,
    }
}

/// The message Explorer broadcasts to top-level windows when the taskbar is
/// (re)created; every icon has to be added again then.
pub fn taskbar_created_message() -> u32 {
    // SAFETY: the name is a terminated constant string.
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

fn display_text_prefix(text: &str, mut capacity: usize) -> &str {
    for (index, ch) in text.char_indices() {
        if ch == '\0' || ch.len_utf16() > capacity {
            return &text[..index];
        }
        capacity -= ch.len_utf16();
    }
    text
}

/// Copies the visible prefix into a fixed UTF-16 field, leaving a terminator.
fn copy_text(field: &mut [u16], text: &str) {
    let prefix = display_text_prefix(text, field.len().saturating_sub(1));
    field.fill(0);
    for (slot, unit) in field.iter_mut().zip(prefix.encode_utf16()) {
        *slot = unit;
    }
}

pub fn problem_body_text(message: &str) -> &str {
    display_text_prefix(message, NOTIFYICONDATAW::default().szInfo.len() - 1)
}

/// The resource number of the notification-area icon to show: drawn for a
/// light or a dark taskbar, and saying whether an outage is in progress.
/// The numbers are the ones in `embed_resources.rc`.
pub fn icon_id(taskbar_light: bool, offline: bool) -> u16 {
    match (taskbar_light, offline) {
        (false, false) => 101,
        (false, true) => 102,
        (true, false) => 103,
        (true, true) => 104,
    }
}

pub struct Tray {
    hwnd: HWND,
    small_icon: Cell<HICON>,
    large_icon: HICON,
}

impl Tray {
    /// Describes the icon without showing it; call `add` for that. The window
    /// and the icons must outlive the `Tray`.
    pub fn new(hwnd: HWND, small_icon: HICON, large_icon: HICON) -> Tray {
        Tray {
            hwnd,
            small_icon: Cell::new(small_icon),
            large_icon,
        }
    }

    /// Swaps the picture of the icon, shown or not. The icon is modified in
    /// place: removing and adding it again would make it jump about.
    pub fn set_icon(&self, icon: HICON) {
        self.small_icon.set(icon);
        let mut data = self.data();
        data.uFlags = NIF_ICON;
        data.hIcon = icon;
        // SAFETY: `data` is a whole NOTIFYICONDATAW with its size set, alive
        // for the call.
        unsafe {
            // Fails when the icon is not shown (no taskbar); `add` uses the
            // new picture when there is one.
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    /// Shows the icon. Returns false when there is no taskbar to show it on
    /// (Explorer not running); `TaskbarCreated` is the cue to try again.
    pub fn add(&self) -> bool {
        let mut data = self.data();
        // NIF_SHOWTIP: version 4 otherwise leaves the tooltip to the application.
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = self.small_icon.get();
        copy_text(&mut data.szTip, TOOLTIP);
        // SAFETY: `data` is a whole NOTIFYICONDATAW with its size set and a
        // terminated tip, alive for both calls; `uVersion` is the member of
        // the union that NIM_SETVERSION reads.
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                return false;
            }
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool()
        }
    }

    pub fn remove(&self) {
        // SAFETY: the data is a whole NOTIFYICONDATAW with its size set,
        // alive for the call.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }

    /// Raises a balloon (a toast on current Windows) titled `message`.
    pub fn notify(&self, message: &str) -> bool {
        Self::send_notification(&self.notification_data(message, BALLOON_TEXT))
    }

    pub fn notify_problem(&self, message: &str) -> bool {
        self.problem_notification_data(message)
            .is_some_and(|data| Self::send_notification(&data))
    }

    fn problem_notification_data(&self, message: &str) -> Option<NOTIFYICONDATAW> {
        let data = self.notification_data("Contrac", message);
        // An empty NIF_INFO body dismisses the active notification.
        (data.szInfo[0] != 0).then_some(data)
    }

    fn notification_data(&self, title: &str, body: &str) -> NOTIFYICONDATAW {
        let mut data = self.data();
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON;
        data.hBalloonIcon = self.large_icon;
        copy_text(&mut data.szInfo, body);
        copy_text(&mut data.szInfoTitle, title);
        data
    }

    fn send_notification(data: &NOTIFYICONDATAW) -> bool {
        // SAFETY: `data` is a whole NOTIFYICONDATAW with its size set and
        // terminated texts, alive for the call.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, data) }.as_bool()
    }

    /// Shows the context menu at a screen position and waits for a choice.
    /// This runs a modal message loop: the owner's window procedure keeps
    /// being called while the menu is open.
    pub fn show_menu(&self, x: i32, y: i32) -> Option<MenuCommand> {
        // SAFETY: the menu handle is made here, used only while it is valid
        // and destroyed before returning; the item texts are terminated
        // constants and the owner window outlives the `Tray`.
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (index, (_command, _label, text)) in MENU_ITEMS.iter().enumerate() {
                let _ = AppendMenuW(menu, MF_STRING, index + 1, *text);
            }
            // Without a foreground owner the menu does not close when the
            // user clicks elsewhere; the WM_NULL afterwards is the documented
            // other half of that workaround.
            let _ = SetForegroundWindow(self.hwnd);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                x,
                y,
                None,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            let index = (chosen.0 as usize).checked_sub(1)?;
            MENU_ITEMS.get(index).map(|(command, _, _)| *command)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONUP};

    fn event(code: u32, x: i16, y: i16) -> Option<TrayEvent> {
        let point = (x as u16 as usize) | ((y as u16 as usize) << 16);
        // The high word of lparam carries the icon id.
        decode_event(WPARAM(point), LPARAM(((ICON_ID << 16) | code) as isize))
    }

    #[test]
    fn the_icon_follows_the_taskbar_theme_and_the_connection() {
        assert_eq!(icon_id(false, false), 101); // tray-dark-ok
        assert_eq!(icon_id(false, true), 102); // tray-dark-offline
        assert_eq!(icon_id(true, false), 103); // tray-light-ok
        assert_eq!(icon_id(true, true), 104); // tray-light-offline
        // The resource script must embed exactly these.
        let script = include_str!("../embed_resources.rc");
        for (id, file) in [
            (101, "tray-dark-ok"),
            (102, "tray-dark-offline"),
            (103, "tray-light-ok"),
            (104, "tray-light-offline"),
        ] {
            let line = format!("{} ICON \"resources/{}.ico\"", id, file);
            assert!(script.contains(&line), "{}", line);
        }
    }

    #[test]
    fn left_click_and_keyboard_select_restore_the_window() {
        assert_eq!(event(WM_LBUTTONUP, 10, 20), Some(TrayEvent::Restore));
        assert_eq!(event(NIN_KEYSELECT, 10, 20), Some(TrayEvent::Restore));
    }

    #[test]
    fn context_menu_carries_signed_screen_coordinates() {
        assert_eq!(
            event(WM_CONTEXTMENU, 1800, 1050),
            Some(TrayEvent::Menu { x: 1800, y: 1050 })
        );
        assert_eq!(
            event(WM_CONTEXTMENU, -1200, -30),
            Some(TrayEvent::Menu { x: -1200, y: -30 })
        );
    }

    #[test]
    fn other_pointer_traffic_is_ignored() {
        // A left click also sends NIN_SELECT and a right click WM_RBUTTONUP;
        // acting on those as well would handle each click twice.
        for code in &[WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_RBUTTONUP, NIN_SELECT] {
            assert_eq!(event(*code, 1, 1), None);
        }
    }

    #[test]
    fn text_is_truncated_with_a_terminator_and_whole_characters() {
        let mut field = [0xffffu16; 6];
        copy_text(&mut field, "abc");
        assert_eq!(field, [97, 98, 99, 0, 0, 0]);

        copy_text(&mut field, "abcdefgh");
        assert_eq!(field, [97, 98, 99, 100, 101, 0]);

        // The fifth slot cannot hold half of a surrogate pair.
        copy_text(&mut field, "abcd\u{1F600}");
        assert_eq!(field, [97, 98, 99, 100, 0, 0]);

        copy_text(&mut field, "ab\0cd");
        assert_eq!(field, [97, 98, 0, 0, 0, 0]);

        let mut empty: [u16; 0] = [];
        copy_text(&mut empty, "abc");
    }

    fn test_tray() -> Tray {
        Tray::new(
            HWND(std::ptr::without_provenance_mut(1)),
            HICON(std::ptr::without_provenance_mut(2)),
            HICON(std::ptr::without_provenance_mut(3)),
        )
    }

    fn assert_notification(tray: &Tray, data: &NOTIFYICONDATAW, title: &str, body: &str) {
        assert_eq!(data.cbSize as usize, std::mem::size_of::<NOTIFYICONDATAW>());
        assert_eq!(data.hWnd, tray.hwnd);
        assert_eq!(data.uID, ICON_ID);
        assert_eq!(data.uFlags, NIF_INFO);
        assert_eq!(data.dwInfoFlags, NIIF_USER | NIIF_LARGE_ICON);
        assert_eq!(data.hBalloonIcon, tray.large_icon);
        assert_ne!(data.hBalloonIcon, tray.small_icon.get());
        for (field, text) in [(&data.szInfoTitle[..], title), (&data.szInfo[..], body)] {
            let expected: Vec<u16> = text.encode_utf16().collect();
            assert_eq!(&field[..expected.len()], expected);
            assert_eq!(field[expected.len()], 0);
            assert!(field[expected.len()..].iter().all(|&unit| unit == 0));
        }
    }

    #[test]
    fn problem_notification_uses_the_body_and_preserves_whole_utf16_characters() {
        let tray = test_tray();
        let over_title_limit = "x".repeat(80);
        let ascii_full = "x".repeat(255);
        let emoji_fits = format!("{}\u{1F600}", "x".repeat(253));
        let emoji_does_not_fit = "x".repeat(254);
        for (message, expected_body) in [
            (over_title_limit.clone(), over_title_limit.as_str()),
            (format!("{ascii_full}suffix"), ascii_full.as_str()),
            (format!("{emoji_fits}x"), emoji_fits.as_str()),
            (
                format!("{emoji_does_not_fit}\u{1F600}x"),
                emoji_does_not_fit.as_str(),
            ),
            ("Could not save\0more details".to_string(), "Could not save"),
        ] {
            let data = tray.problem_notification_data(&message).unwrap();
            assert_notification(&tray, &data, "Contrac", expected_body);
        }
    }

    #[test]
    fn empty_problem_body_does_not_build_a_notification() {
        let tray = test_tray();
        for message in ["", "\0detail"] {
            assert!(tray.problem_notification_data(message).is_none());
        }
    }

    #[test]
    fn status_notifications_keep_the_message_in_the_title() {
        let tray = test_tray();
        for title in [crate::engine::DISCONNECTED, "Report saved"] {
            let data = tray.notification_data(title, BALLOON_TEXT);
            assert_notification(&tray, &data, title, "Status");
        }
    }

    #[test]
    fn the_menu_is_the_one_item_the_tray_always_had() {
        assert_eq!(MENU_ITEMS.len(), 1);
        assert_eq!(MENU_ITEMS[0].0, MenuCommand::SaveSamples);
        assert_eq!(MENU_ITEMS[0].1, "Save Samples");
    }

    #[test]
    fn taskbar_created_is_a_registered_message() {
        let message = taskbar_created_message();
        assert!(message >= 0xC000);
        assert_eq!(message, taskbar_created_message());
    }
}
