//! The saved settings, all under one registry key. Every value is optional:
//! an absent one means its default, and nothing is written until the user
//! changes something.

use std::io::{self, ErrorKind};
use winreg::RegKey;
use winreg::enums::{KEY_QUERY_VALUE, KEY_SET_VALUE};
use winreg::types::{FromRegValue, ToRegValue};

pub const PATH: &str = "SOFTWARE\\Vivitap\\Contrac";
/// Top of the latency scale when nothing is saved: 0 means automatic
/// (`chart_model::AUTO_TOP`). No setting saved before the automatic scale
/// existed changes what it shows, because 0 never drew anything.
pub const DEFAULT_TOP: u16 = 0;

const TOP: &str = "GraphMax";
const TIME_RANGE: &str = "TimeRange";
const PROVIDERS: &str = "Providers";
const LOG_FOLDER: &str = "LogFolder";
const SHOW_INCIDENT_LOG: &str = "ShowIncidentLog";
const START_MINIMIZED: &str = "StartMinimized";
const WINDOW_PLACEMENT: &str = "WindowPlacement";

/// Saved top-level window normal bounds (in Win32 workspace coordinates) and
/// maximized state, matching `WINDOWPLACEMENT::rcNormalPosition`.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct WindowPlacement {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

impl WindowPlacement {
    fn format(self) -> String {
        format!(
            "{},{},{},{},{}",
            self.left,
            self.top,
            self.right,
            self.bottom,
            u8::from(self.maximized)
        )
    }

    fn parse(raw: &str) -> io::Result<Self> {
        let mut parts = raw.split(',');
        let mut next_i32 = || -> io::Result<i32> {
            parts
                .next()
                .ok_or_else(|| {
                    io::Error::new(ErrorKind::InvalidData, "incomplete WindowPlacement")
                })?
                .trim()
                .parse::<i32>()
                .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid WindowPlacement"))
        };
        let left = next_i32()?;
        let top = next_i32()?;
        let right = next_i32()?;
        let bottom = next_i32()?;
        let maximized = match parts.next().map(str::trim) {
            Some("0") => false,
            Some("1") => true,
            _ => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "invalid WindowPlacement maximized flag",
                ));
            }
        };
        if parts.next().is_some() || right <= left || bottom <= top {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid WindowPlacement bounds",
            ));
        }
        Ok(Self {
            left,
            top,
            right,
            bottom,
            maximized,
        })
    }
}

/// Reads one value. `None` when the key or the value is absent.
fn read<T: FromRegValue>(root: &RegKey, path: &str, name: &str) -> io::Result<Option<T>> {
    match absent_is_none(root.open_subkey_with_flags(path, KEY_QUERY_VALUE))? {
        Some(key) => absent_is_none(key.get_value(name)),
        None => Ok(None),
    }
}

/// Only "not found" means absent. Any other failure, such as access denied,
/// is reported and never mistaken for a setting that was not saved.
fn absent_is_none<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write<T: ToRegValue>(root: &RegKey, path: &str, name: &str, value: &T) -> io::Result<()> {
    // KEY_ALL_ACCESS (create_subkey's default) can be denied in a Store package.
    let (key, _) = root.create_subkey_with_flags(path, KEY_SET_VALUE)?;
    key.set_value(name, value)
}

/// Removes a value, so that its default applies again. Already absent is fine.
fn clear(root: &RegKey, path: &str, name: &str) -> io::Result<()> {
    let key = match root.open_subkey_with_flags(path, KEY_SET_VALUE) {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match key.delete_value(name) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The saved top of the latency scale.
///
/// Only `GraphMax` is read. Earlier versions also saved a bottom of the
/// scale as `GraphMin`; the bottom is now always 0, so that value is ignored
/// and left exactly as it is, never rewritten or deleted.
pub fn load_top(root: &RegKey, path: &str) -> io::Result<u16> {
    match read::<u32>(root, path, TOP)? {
        Some(value) => u16::try_from(value)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "Graph setting exceeds u16 range")),
        None => Ok(DEFAULT_TOP),
    }
}

pub fn save_top(root: &RegKey, path: &str, top: u16) -> io::Result<()> {
    write(root, path, TOP, &u32::from(top))
}

/// The saved chart time window in seconds (`REG_DWORD`). `None` when none is
/// saved, which means the shortest window (`1m`).
pub fn load_time_range(root: &RegKey, path: &str) -> io::Result<Option<u32>> {
    read(root, path, TIME_RANGE)
}

pub fn save_time_range(root: &RegKey, path: &str, seconds: u32) -> io::Result<()> {
    write(root, path, TIME_RANGE, &seconds)
}

/// Whether the app should launch closed/hidden in the system tray (`REG_DWORD`).
/// Absent or 0 means show the window normally.
pub fn load_start_minimized(root: &RegKey, path: &str) -> io::Result<bool> {
    Ok(matches!(read::<u32>(root, path, START_MINIMIZED)?, Some(value) if value != 0))
}

/// Saves whether to start hidden in the system tray, clearing the value when
/// false so the default leaves nothing behind.
pub fn save_start_minimized(root: &RegKey, path: &str, minimized: bool) -> io::Result<()> {
    if minimized {
        write(root, path, START_MINIMIZED, &1u32)
    } else {
        clear(root, path, START_MINIMIZED)
    }
}

/// The saved probe addresses as text (`REG_MULTI_SZ`), unchecked. `None`
/// when none are saved.
pub fn load_providers(root: &RegKey, path: &str) -> io::Result<Option<Vec<String>>> {
    read(root, path, PROVIDERS)
}

/// Saves the probe addresses, or with `None` goes back to the defaults by
/// removing the value.
pub fn save_providers(root: &RegKey, path: &str, providers: Option<&[String]>) -> io::Result<()> {
    match providers {
        Some(providers) => write(root, path, PROVIDERS, &providers.to_vec()),
        None => clear(root, path, PROVIDERS),
    }
}

/// The saved log folder (`REG_SZ`). `None` when none is saved, which means
/// the Documents folder.
pub fn load_log_folder(root: &RegKey, path: &str) -> io::Result<Option<String>> {
    Ok(read::<String>(root, path, LOG_FOLDER)?.filter(|folder| !folder.trim().is_empty()))
}

/// Saves the log folder, or with `None` goes back to Documents by removing
/// the value.
pub fn save_log_folder(root: &RegKey, path: &str, folder: Option<&str>) -> io::Result<()> {
    match folder {
        Some(folder) => write(root, path, LOG_FOLDER, &folder.to_string()),
        None => clear(root, path, LOG_FOLDER),
    }
}

/// Only an explicit `REG_DWORD` 0 hides the incident log.
pub fn load_show_incident_log(root: &RegKey, path: &str) -> io::Result<bool> {
    Ok(read::<u32>(root, path, SHOW_INCIDENT_LOG)? != Some(0))
}

pub fn save_show_incident_log(root: &RegKey, path: &str, shown: bool) -> io::Result<()> {
    if shown {
        clear(root, path, SHOW_INCIDENT_LOG)
    } else {
        write(root, path, SHOW_INCIDENT_LOG, &0u32)
    }
}

const PERSONALIZE_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

/// Whether the user's "app mode" is dark. `root` is `HKEY_CURRENT_USER`.
pub fn apps_use_dark_theme(root: &RegKey) -> bool {
    dark_theme_from(
        root.open_subkey_with_flags(PERSONALIZE_PATH, KEY_QUERY_VALUE)
            .and_then(|key| key.get_value("AppsUseLightTheme")),
    )
}

/// Whether the taskbar, and so the notification area, is light. That is the
/// "Windows mode" setting, which is separate from the app mode. Light only on
/// an explicit non-zero value: Windows versions without the setting have a
/// dark taskbar.
pub fn taskbar_uses_light_theme(root: &RegKey) -> bool {
    light_taskbar_from(
        root.open_subkey_with_flags(PERSONALIZE_PATH, KEY_QUERY_VALUE)
            .and_then(|key| key.get_value("SystemUsesLightTheme")),
    )
}

/// Reads the saved window placement (`left,top,right,bottom,maximized`).
/// `None` when nothing has been saved yet.
pub fn load_window_placement(root: &RegKey, path: &str) -> io::Result<Option<WindowPlacement>> {
    match read::<String>(root, path, WINDOW_PLACEMENT)? {
        Some(raw) => WindowPlacement::parse(&raw).map(Some),
        None => Ok(None),
    }
}

pub fn save_window_placement(
    root: &RegKey,
    path: &str,
    placement: WindowPlacement,
) -> io::Result<()> {
    write(root, path, WINDOW_PLACEMENT, &placement.format())
}

/// Deletes every saved Contrac preference so the application returns to its
/// initial defaults. Leaves any unrelated values in the key untouched.
pub fn reset_all(root: &RegKey, path: &str) -> io::Result<()> {
    for name in [
        TOP,
        TIME_RANGE,
        PROVIDERS,
        LOG_FOLDER,
        START_MINIMIZED,
        WINDOW_PLACEMENT,
        SHOW_INCIDENT_LOG,
    ] {
        clear(root, path, name)?;
    }
    Ok(())
}

fn light_taskbar_from(system_uses_light_theme: io::Result<u32>) -> bool {
    matches!(system_uses_light_theme, Ok(value) if value != 0)
}

/// Dark only on an explicit 0: a missing or unreadable value means light,
/// which is all that Windows versions without the setting have.
fn dark_theme_from(apps_use_light_theme: io::Result<u32>) -> bool {
    matches!(apps_use_light_theme, Ok(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use winreg::enums::HKEY_CURRENT_USER;

    static NEXT_KEY: AtomicU64 = AtomicU64::new(0);

    struct TestKey {
        root: RegKey,
        path: String,
    }

    impl TestKey {
        fn new() -> Self {
            Self {
                root: RegKey::predef(HKEY_CURRENT_USER),
                path: format!(
                    "SOFTWARE\\Vivitap\\Contrac-test-{}-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos(),
                    NEXT_KEY.fetch_add(1, Ordering::Relaxed)
                ),
            }
        }

        fn key(&self) -> RegKey {
            self.root.create_subkey(&self.path).unwrap().0
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            let _ = self.root.delete_subkey_all(&self.path);
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn missing_and_empty_keys_use_defaults() {
        let test = TestKey::new();
        assert_eq!(load_top(&test.root, &test.path).unwrap(), DEFAULT_TOP);
        assert_eq!(load_time_range(&test.root, &test.path).unwrap(), None);
        assert_eq!(load_providers(&test.root, &test.path).unwrap(), None);
        assert_eq!(load_log_folder(&test.root, &test.path).unwrap(), None);
        assert!(load_show_incident_log(&test.root, &test.path).unwrap());
        assert!(!load_start_minimized(&test.root, &test.path).unwrap());
        assert_eq!(load_window_placement(&test.root, &test.path).unwrap(), None);
        // Reading creates nothing.
        assert!(test.root.open_subkey(&test.path).is_err());
        let _key = test.key();
        assert_eq!(load_top(&test.root, &test.path).unwrap(), DEFAULT_TOP);
        assert_eq!(load_time_range(&test.root, &test.path).unwrap(), None);
        assert_eq!(load_providers(&test.root, &test.path).unwrap(), None);
        assert_eq!(load_log_folder(&test.root, &test.path).unwrap(), None);
        assert!(!load_start_minimized(&test.root, &test.path).unwrap());
        assert_eq!(load_window_placement(&test.root, &test.path).unwrap(), None);
    }

    #[test]
    fn window_placement_round_trips_and_validates() {
        let test = TestKey::new();
        // Negative coordinates are normal for monitors left of or above primary.
        let saved = WindowPlacement {
            left: -1200,
            top: 40,
            right: -400,
            bottom: 640,
            maximized: true,
        };
        save_window_placement(&test.root, &test.path, saved).unwrap();
        assert_eq!(
            load_window_placement(&test.root, &test.path).unwrap(),
            Some(saved)
        );

        let key = test.key();
        for bad in ["1,2,3", "100,100,50,200,0", "1,2,3,4,2", "a,b,c,d,0"] {
            key.set_value(WINDOW_PLACEMENT, &bad).unwrap();
            assert!(load_window_placement(&test.root, &test.path).is_err());
        }
    }

    #[test]
    fn reset_all_clears_every_saved_setting() {
        let test = TestKey::new();
        save_top(&test.root, &test.path, 250).unwrap();
        save_time_range(&test.root, &test.path, 3600).unwrap();
        save_providers(&test.root, &test.path, Some(&["1.1.1.1".into()])).unwrap();
        save_log_folder(&test.root, &test.path, Some(r"C:\Logs")).unwrap();
        save_start_minimized(&test.root, &test.path, true).unwrap();
        save_show_incident_log(&test.root, &test.path, false).unwrap();
        save_window_placement(
            &test.root,
            &test.path,
            WindowPlacement {
                left: 10,
                top: 20,
                right: 700,
                bottom: 520,
                maximized: false,
            },
        )
        .unwrap();

        reset_all(&test.root, &test.path).unwrap();

        assert_eq!(load_top(&test.root, &test.path).unwrap(), DEFAULT_TOP);
        assert_eq!(load_time_range(&test.root, &test.path).unwrap(), None);
        assert_eq!(load_providers(&test.root, &test.path).unwrap(), None);
        assert_eq!(load_log_folder(&test.root, &test.path).unwrap(), None);
        assert!(!load_start_minimized(&test.root, &test.path).unwrap());
        assert!(load_show_incident_log(&test.root, &test.path).unwrap());
        assert_eq!(
            test.key()
                .get_raw_value(SHOW_INCIDENT_LOG)
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(load_window_placement(&test.root, &test.path).unwrap(), None);
    }

    #[test]
    fn time_range_and_start_minimized_round_trip_and_validate() {
        let test = TestKey::new();
        save_time_range(&test.root, &test.path, 3600).unwrap();
        assert_eq!(load_time_range(&test.root, &test.path).unwrap(), Some(3600));
        save_start_minimized(&test.root, &test.path, true).unwrap();
        assert!(load_start_minimized(&test.root, &test.path).unwrap());
        save_start_minimized(&test.root, &test.path, false).unwrap();
        assert!(!load_start_minimized(&test.root, &test.path).unwrap());
        assert!(test.key().get_raw_value(START_MINIMIZED).is_err());

        let key = test.key();
        key.set_value(TIME_RANGE, &"not a number").unwrap();
        assert!(load_time_range(&test.root, &test.path).is_err());
        key.set_value(START_MINIMIZED, &"not a number").unwrap();
        assert!(load_start_minimized(&test.root, &test.path).is_err());
    }

    #[test]
    fn incident_log_visibility_round_trips_and_clears_to_default() {
        let test = TestKey::new();
        save_show_incident_log(&test.root, &test.path, false).unwrap();
        let key = test.key();
        assert_eq!(key.get_value::<u32, _>(SHOW_INCIDENT_LOG).unwrap(), 0);
        assert!(!load_show_incident_log(&test.root, &test.path).unwrap());

        save_show_incident_log(&test.root, &test.path, true).unwrap();
        assert_eq!(
            key.get_raw_value(SHOW_INCIDENT_LOG).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert!(load_show_incident_log(&test.root, &test.path).unwrap());

        key.set_value(SHOW_INCIDENT_LOG, &"not a number").unwrap();
        assert!(load_show_incident_log(&test.root, &test.path).is_err());
    }

    #[test]
    fn first_save_creates_key_and_later_saves_update_it() {
        let test = TestKey::new();
        save_top(&test.root, &test.path, 250).unwrap();
        assert_eq!(load_top(&test.root, &test.path).unwrap(), 250);
        save_top(&test.root, &test.path, 0).unwrap();
        assert_eq!(load_top(&test.root, &test.path).unwrap(), 0);
    }

    #[test]
    fn the_old_bottom_of_scale_is_ignored_and_left_alone() {
        let test = TestKey::new();
        let key = test.key();
        key.set_value("GraphMin", &25u32).unwrap();
        assert_eq!(load_top(&test.root, &test.path).unwrap(), DEFAULT_TOP);
        save_top(&test.root, &test.path, 100).unwrap();
        save_providers(&test.root, &test.path, Some(&strings(&["a"]))).unwrap();
        save_log_folder(&test.root, &test.path, Some("C:\\Logs")).unwrap();
        save_providers(&test.root, &test.path, None).unwrap();
        save_log_folder(&test.root, &test.path, None).unwrap();
        assert_eq!(key.get_value::<u32, _>("GraphMin").unwrap(), 25);
        assert_eq!(load_top(&test.root, &test.path).unwrap(), 100);
        // Even a malformed one does not matter.
        key.set_value("GraphMin", &"not a number").unwrap();
        assert_eq!(load_top(&test.root, &test.path).unwrap(), 100);
    }

    #[test]
    fn malformed_settings_are_reported() {
        let test = TestKey::new();
        let key = test.key();
        key.set_value("GraphMax", &"not a number").unwrap();
        assert!(load_top(&test.root, &test.path).is_err());
        key.set_value("GraphMax", &u32::MAX).unwrap();
        assert_eq!(
            load_top(&test.root, &test.path).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        key.set_value("Providers", &7u32).unwrap();
        assert!(load_providers(&test.root, &test.path).is_err());
        key.set_value("LogFolder", &7u32).unwrap();
        assert!(load_log_folder(&test.root, &test.path).is_err());
    }

    #[test]
    fn providers_round_trip_as_a_list_and_clear_back_to_absent() {
        let test = TestKey::new();
        let providers = strings(&["192.0.2.1", "2001:db8::1", "192.0.2.2", "192.0.2.3"]);
        save_providers(&test.root, &test.path, Some(&providers)).unwrap();
        assert_eq!(
            load_providers(&test.root, &test.path).unwrap(),
            Some(providers)
        );
        let raw = test.key().get_raw_value("Providers").unwrap();
        assert_eq!(raw.vtype, winreg::enums::REG_MULTI_SZ);
        save_providers(&test.root, &test.path, None).unwrap();
        assert_eq!(load_providers(&test.root, &test.path).unwrap(), None);
        // Clearing what is not there, with or without a key, is not an error.
        save_providers(&test.root, &test.path, None).unwrap();
        let other = TestKey::new();
        save_providers(&other.root, &other.path, None).unwrap();
        assert!(other.root.open_subkey(&other.path).is_err());
    }

    #[test]
    fn the_log_folder_round_trips_and_clears_back_to_absent() {
        let test = TestKey::new();
        save_log_folder(&test.root, &test.path, Some("D:\\Logs\\Contrac")).unwrap();
        assert_eq!(
            load_log_folder(&test.root, &test.path).unwrap().as_deref(),
            Some("D:\\Logs\\Contrac")
        );
        assert_eq!(
            test.key().get_raw_value("LogFolder").unwrap().vtype,
            winreg::enums::REG_SZ
        );
        save_log_folder(&test.root, &test.path, None).unwrap();
        assert_eq!(load_log_folder(&test.root, &test.path).unwrap(), None);
        // An empty saved folder means the default.
        test.key().set_value("LogFolder", &"  ").unwrap();
        assert_eq!(load_log_folder(&test.root, &test.path).unwrap(), None);
    }

    #[test]
    fn permission_errors_are_not_treated_as_missing_settings() {
        let denied: io::Result<u32> = Err(io::Error::from(ErrorKind::PermissionDenied));
        assert_eq!(
            absent_is_none(denied).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        let missing: io::Result<u32> = Err(io::Error::from(ErrorKind::NotFound));
        assert_eq!(absent_is_none(missing).unwrap(), None);
        assert_eq!(absent_is_none(Ok(5u32)).unwrap(), Some(5));
    }

    #[test]
    fn only_an_explicit_zero_selects_the_dark_theme() {
        assert!(dark_theme_from(Ok(0)));
        assert!(!dark_theme_from(Ok(1)));
        assert!(!dark_theme_from(Err(io::Error::from(ErrorKind::NotFound))));
        assert!(!dark_theme_from(Err(io::Error::from(
            ErrorKind::PermissionDenied
        ))));
        // Reads the real setting: either answer is fine, it must not fail.
        let _ = apps_use_dark_theme(&RegKey::predef(HKEY_CURRENT_USER));
    }

    #[test]
    fn the_taskbar_is_dark_unless_the_setting_says_light() {
        assert!(light_taskbar_from(Ok(1)));
        assert!(!light_taskbar_from(Ok(0)));
        assert!(!light_taskbar_from(Err(io::Error::from(
            ErrorKind::NotFound
        ))));
        assert!(!light_taskbar_from(Err(io::Error::from(
            ErrorKind::PermissionDenied
        ))));
        let _ = taskbar_uses_light_theme(&RegKey::predef(HKEY_CURRENT_USER));
    }
}
