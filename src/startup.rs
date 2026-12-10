//! Run-at-Windows-startup integration.
//!
//! Packaged (MSIX / Microsoft Store) builds use `Windows.ApplicationModel.StartupTask`
//! backed by the `ContracStartup` extension in `AppxManifest.xml`, so the toggle stays
//! synchronized with Windows Settings > Apps > Startup. Unpackaged builds fall back to
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use std::io::{self, ErrorKind};
use std::path::Path;
use windows::core::HSTRING;
use windows::ApplicationModel::{StartupTask, StartupTaskState};
use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
use winreg::RegKey;

use crate::utils;

pub const STARTUP_TASK_ID: &str = "ContracStartup";
const RUN_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "Contrac";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupState {
    Enabled,
    Disabled,
    DisabledByUser,
    DisabledByPolicy,
    Unavailable,
}

impl StartupState {
    pub fn is_enabled(self) -> bool {
        matches!(self, StartupState::Enabled)
    }

    pub fn can_toggle(self) -> bool {
        matches!(self, StartupState::Enabled | StartupState::Disabled)
    }

    pub fn label(self) -> &'static str {
        if self.is_enabled() {
            "On"
        } else {
            "Off"
        }
    }

    pub fn hint(self) -> Option<&'static str> {
        match self {
            StartupState::DisabledByUser => Some("Disabled in Windows Settings > Apps > Startup."),
            StartupState::DisabledByPolicy => Some("Disabled by system policy."),
            StartupState::Unavailable => Some("Startup setting is unavailable."),
            StartupState::Enabled | StartupState::Disabled => None,
        }
    }
}

fn map_task_state(state: StartupTaskState) -> StartupState {
    match state {
        StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy => StartupState::Enabled,
        StartupTaskState::Disabled => StartupState::Disabled,
        StartupTaskState::DisabledByUser => StartupState::DisabledByUser,
        StartupTaskState::DisabledByPolicy => StartupState::DisabledByPolicy,
        _ => StartupState::Unavailable,
    }
}

/// Queries the current run-at-startup state.
pub fn query() -> StartupState {
    if utils::is_packaged() {
        query_packaged().unwrap_or(StartupState::Unavailable)
    } else {
        match load_run_entry(&RegKey::predef(HKEY_CURRENT_USER), RUN_PATH, RUN_VALUE) {
            Ok(true) => StartupState::Enabled,
            Ok(false) => StartupState::Disabled,
            Err(_) => StartupState::Unavailable,
        }
    }
}

/// Enables or disables run-at-startup and returns the resulting state.
pub fn set_enabled(enable: bool) -> Result<StartupState, String> {
    if utils::is_packaged() {
        set_packaged(enable).map_err(|error| error.message().to_string())
    } else {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        set_run_entry(
            &RegKey::predef(HKEY_CURRENT_USER),
            RUN_PATH,
            RUN_VALUE,
            &exe,
            enable,
        )
        .map_err(|error| error.to_string())?;
        Ok(if enable {
            StartupState::Enabled
        } else {
            StartupState::Disabled
        })
    }
}

fn query_packaged() -> windows::core::Result<StartupState> {
    let task = StartupTask::GetAsync(&HSTRING::from(STARTUP_TASK_ID))?.join()?;
    Ok(map_task_state(task.State()?))
}

fn set_packaged(enable: bool) -> windows::core::Result<StartupState> {
    let task = StartupTask::GetAsync(&HSTRING::from(STARTUP_TASK_ID))?.join()?;
    if enable {
        let state = task.RequestEnableAsync()?.join()?;
        Ok(map_task_state(state))
    } else {
        task.Disable()?;
        Ok(map_task_state(task.State()?))
    }
}

fn format_run_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

fn load_run_entry(root: &RegKey, path: &str, name: &str) -> io::Result<bool> {
    let key = match root.open_subkey_with_flags(path, KEY_QUERY_VALUE) {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match key.get_value::<String, _>(name) {
        Ok(value) => Ok(!value.trim().is_empty()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn set_run_entry(
    root: &RegKey,
    path: &str,
    name: &str,
    exe: &Path,
    enable: bool,
) -> io::Result<()> {
    if enable {
        let (key, _) = root.create_subkey_with_flags(path, KEY_SET_VALUE)?;
        key.set_value(name, &format_run_command(exe))
    } else {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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
                    "SOFTWARE\\Vivitap\\Contrac-startup-test-{}-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos(),
                    NEXT_KEY.fetch_add(1, Ordering::Relaxed)
                ),
            }
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            let _ = self.root.delete_subkey_all(&self.path);
        }
    }

    #[test]
    fn startup_state_labels_and_hints_reflect_toggleability() {
        assert!(StartupState::Enabled.is_enabled());
        assert!(StartupState::Enabled.can_toggle());
        assert_eq!(StartupState::Enabled.label(), "On");
        assert_eq!(StartupState::Enabled.hint(), None);

        assert!(!StartupState::Disabled.is_enabled());
        assert!(StartupState::Disabled.can_toggle());
        assert_eq!(StartupState::Disabled.label(), "Off");
        assert_eq!(StartupState::Disabled.hint(), None);

        assert!(!StartupState::DisabledByUser.can_toggle());
        assert!(StartupState::DisabledByUser.hint().is_some());
        assert!(!StartupState::DisabledByPolicy.can_toggle());
        assert!(StartupState::DisabledByPolicy.hint().is_some());
    }

    #[test]
    fn unpackaged_run_entry_round_trips_and_clears() {
        let test = TestKey::new();
        let exe = PathBuf::from(r"C:\Program Files\Contrac\contrac.exe");
        assert!(!load_run_entry(&test.root, &test.path, RUN_VALUE).unwrap());

        set_run_entry(&test.root, &test.path, RUN_VALUE, &exe, true).unwrap();
        assert!(load_run_entry(&test.root, &test.path, RUN_VALUE).unwrap());
        let saved: String = test
            .root
            .open_subkey(&test.path)
            .unwrap()
            .get_value(RUN_VALUE)
            .unwrap();
        assert_eq!(saved, "\"C:\\Program Files\\Contrac\\contrac.exe\"");

        set_run_entry(&test.root, &test.path, RUN_VALUE, &exe, false).unwrap();
        assert!(!load_run_entry(&test.root, &test.path, RUN_VALUE).unwrap());
        // Disabling when already absent is a no-op.
        set_run_entry(&test.root, &test.path, RUN_VALUE, &exe, false).unwrap();
    }
}
