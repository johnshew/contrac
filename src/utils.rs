use chrono::{DateTime, Local, Utc};

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, TryLockError};

use windows::Win32::Foundation::{
    APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};
use windows::core::PWSTR;

/// One on-screen log entry: a new line, the local time, then the message.
pub fn log_entry(now: DateTime<Local>, message: &str) -> String {
    format!("\r\n{}: {}", now.format("%F %r"), message)
}

/// Whether the process is running inside an MSIX / Store package.
pub fn is_packaged() -> bool {
    let mut length = 0;
    // SAFETY: `length` is a live u32; with no buffer and a length of 0 the
    // call only reports whether the process has package identity.
    let status = unsafe { GetCurrentPackageFullName(&mut length, None) };
    status == ERROR_INSUFFICIENT_BUFFER && length > 0
}

pub enum ReleaseVersion {
    Packaged(String),
    Unpackaged(&'static str),
    Unavailable(String),
}

impl ReleaseVersion {
    pub fn startup_message(&self) -> String {
        match self {
            Self::Packaged(version) => format!("Starting Contrac release {version}"),
            Self::Unpackaged(version) => format!("Starting Contrac {version} (unpackaged)"),
            Self::Unavailable(reason) => {
                format!("Starting Contrac (release unavailable: {reason})")
            }
        }
    }

    pub fn header_version(&self) -> String {
        match self {
            Self::Packaged(version) => version.clone(),
            Self::Unpackaged(version) => version.to_string(),
            Self::Unavailable(reason) => format!("unavailable: {reason}"),
        }
    }
}

/// Resolves the release once for the startup message and incident header.
pub fn release_version() -> ReleaseVersion {
    let unavailable =
        |status: WIN32_ERROR| ReleaseVersion::Unavailable(format!("Windows error {}", status.0));

    let mut length = 0;
    // SAFETY: `length` is a live u32; with no buffer and a length of 0 the
    // call only writes the length it needs.
    let status = unsafe { GetCurrentPackageFullName(&mut length, None) };
    if status == APPMODEL_ERROR_NO_PACKAGE {
        return ReleaseVersion::Unpackaged(env!("CARGO_PKG_VERSION"));
    }
    if status != ERROR_INSUFFICIENT_BUFFER || length == 0 {
        return unavailable(status);
    }

    let mut name = vec![0u16; length as usize];
    // SAFETY: `name` holds `length` UTF-16 units, the size the call is told
    // it may write, and both outlive the call.
    let status = unsafe { GetCurrentPackageFullName(&mut length, Some(PWSTR(name.as_mut_ptr()))) };
    if status != ERROR_SUCCESS {
        return unavailable(status);
    }
    package_version(&String::from_utf16_lossy(&name))
}

/// The package full name is `name_version_architecture_resource_publisher`.
fn package_version(package_full_name: &str) -> ReleaseVersion {
    match package_full_name.split('_').nth(1) {
        Some(version)
            if version.split('.').count() == 4
                && version.split('.').all(|part| part.parse::<u16>().is_ok()) =>
        {
            ReleaseVersion::Packaged(version.to_string())
        }
        _ => ReleaseVersion::Unavailable("invalid package identity".to_string()),
    }
}

/// The last second of the year 9999, in seconds since the Unix epoch. Later
/// times than any clock gives are read as this one, which every time zone
/// can still express.
const LATEST_SECONDS: u128 = 253_402_300_799;

/// The local time of a count of nanoseconds since the Unix epoch. Never
/// panics: a count too large for a date is the end of the year 9999.
pub fn timestamp_to_datetime(timestamp_in_nanoseconds: u128) -> DateTime<Local> {
    let seconds = (timestamp_in_nanoseconds / 1_000_000_000).min(LATEST_SECONDS) as i64;
    let nanoseconds = (timestamp_in_nanoseconds % 1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(seconds, nanoseconds)
        .unwrap_or_default()
        .with_timezone(&Local)
}

/// The computer's DNS host name, or `UNKNOWN_HOST` when Windows will not
/// give one.
pub fn host_name() -> OsString {
    use std::os::windows::ffi::OsStringExt;

    let mut buffer_size: u32 = 0;

    // SAFETY: `buffer_size` is a live u32; with no buffer the call only
    // writes the size it needs.
    unsafe {
        // This call always fails with ERROR_MORE_DATA, because we pass no
        // buffer to get the required buffer size.
        let _ = GetComputerNameExW(ComputerNamePhysicalDnsHostname, None, &mut buffer_size);
    };

    let mut buffer = vec![0u16; buffer_size as usize];
    // SAFETY: `buffer` holds `buffer_size` UTF-16 units, the size the call
    // is told it may write, and both outlive the call.
    let result = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut buffer_size,
        )
    };
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    // The name only goes into the log files' names, so that logs from
    // several machines can share a folder; not having one is no reason to
    // stop.
    if result.is_err() || end == 0 {
        return OsString::from(UNKNOWN_HOST);
    }
    OsString::from_wide(&buffer[0..end])
}

/// The host name used when Windows will not say what it is.
pub const UNKNOWN_HOST: &str = "unknown";

/// Where a panic is recorded, beside the other logs.
pub const CRASH_LOG_NAME: &str = "contrac crash.log";

/// The folder the crash log goes to: the log folder in force. The panic
/// hook cannot ask the window for it.
static CRASH_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Tells the panic hook where the logs are kept now.
pub fn set_crash_folder(folder: Option<PathBuf>) {
    // A poisoned lock only means a panic happened while it was held; the
    // value is a plain path either way.
    *CRASH_FOLDER.lock().unwrap_or_else(PoisonError::into_inner) = folder;
}

/// One entry of the crash log: when, which version, where and what.
pub fn crash_report(
    when: DateTime<Local>,
    version: &str,
    location: Option<(&str, u32, u32)>,
    message: &str,
) -> String {
    let place = match location {
        Some((file, line, column)) => format!("{}:{}:{}", file, line, column),
        None => "an unknown place".to_string(),
    };
    format!(
        "{} Contrac {} panicked at {}: {}\r\n",
        when.format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
        version,
        place,
        message
    )
}

fn append_to(path: &Path, text: &str) -> bool {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .is_ok()
}

/// Makes a panic leave a trace. The program has no console, so without
/// this a panic on a thread nobody waits for is never seen. Each panic adds
/// an entry to the crash log in the log folder, or in the temporary folder
/// if that cannot be written, and then goes on as it would have.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("no message");
        let location = info
            .location()
            .map(|location| (location.file(), location.line(), location.column()));
        let report = crash_report(Local::now(), env!("CARGO_PKG_VERSION"), location, message);
        // Never wait here: the panic may have happened with the lock held.
        let folder = match CRASH_FOLDER.try_lock() {
            Ok(folder) => folder.clone(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().clone(),
            Err(TryLockError::WouldBlock) => None,
        };
        let written = folder.is_some_and(|folder| append_to(&folder.join(CRASH_LOG_NAME), &report));
        if !written {
            append_to(&std::env::temp_dir().join(CRASH_LOG_NAME), &report);
        }
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_name_is_not_empty_and_has_no_terminator() {
        let name = host_name()
            .into_string()
            .expect("host name is valid Unicode");
        assert!(!name.is_empty());
        assert!(!name.contains('\0'));
    }

    #[test]
    fn the_startup_line_names_the_release_from_the_package_identity() {
        let packaged = package_version("Vivitap.Contrac_2.0.0.0_x64__abcdefghjkmnp\0");
        assert_eq!(
            packaged.startup_message(),
            "Starting Contrac release 2.0.0.0"
        );
        assert_eq!(packaged.header_version(), "2.0.0.0");
        let invalid = "Starting Contrac (release unavailable: invalid package identity)";
        assert_eq!(
            package_version("nothing to split").startup_message(),
            invalid
        );
        assert_eq!(package_version("name__x64").startup_message(), invalid);
        assert_eq!(
            package_version("name_2.0.0_x64").header_version(),
            "unavailable: invalid package identity"
        );
        let unpackaged = ReleaseVersion::Unpackaged("2.0.0");
        assert_eq!(
            unpackaged.startup_message(),
            "Starting Contrac 2.0.0 (unpackaged)"
        );
        assert_eq!(unpackaged.header_version(), "2.0.0");
        assert!(
            release_version()
                .startup_message()
                .starts_with("Starting Contrac ")
        );
    }

    #[test]
    fn a_crash_report_says_when_which_version_where_and_what() {
        use chrono::TimeZone;
        let when = Local.with_ymd_and_hms(2026, 12, 9, 15, 4, 5).unwrap();
        let report = crash_report(
            when,
            "2.0.0",
            Some(("src\\engine.rs", 12, 5)),
            "index out of bounds",
        );
        let offset = when.format("%:z").to_string();
        assert_eq!(
            report,
            format!(
                "2026-12-09T15:04:05.000{} Contrac 2.0.0 panicked at src\\engine.rs:12:5: index out of bounds\r\n",
                offset
            )
        );
        let nowhere = crash_report(when, "2.0.0", None, "no message");
        assert!(nowhere.ends_with(" Contrac 2.0.0 panicked at an unknown place: no message\r\n"));
    }

    #[test]
    fn crash_reports_are_added_to_the_end_of_the_file() {
        let path =
            std::env::temp_dir().join(format!("contrac-crash-test-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(append_to(&path, "one\r\n"));
        assert!(append_to(&path, "two\r\n"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\r\ntwo\r\n");
        let _ = std::fs::remove_file(&path);
        // A folder that is not there is reported, not panicked over.
        assert!(!append_to(&path.join("missing").join("file"), "three"));
    }

    #[test]
    fn log_entries_start_a_line_with_the_date_and_twelve_hour_time() {
        use chrono::TimeZone;
        let now = Local.with_ymd_and_hms(2026, 12, 9, 15, 4, 5).unwrap();
        assert_eq!(
            log_entry(now, "Running"),
            "\r\n2026-12-09 03:04:05 PM: Running"
        );
    }

    #[test]
    fn timestamps_convert_with_sub_second_precision() {
        let earlier = timestamp_to_datetime(1_700_000_000_250_000_000);
        let later = timestamp_to_datetime(1_700_000_001_750_000_000);
        assert_eq!((later - earlier).num_milliseconds(), 1_500);
        assert_eq!(earlier.timestamp(), 1_700_000_000);
        assert_eq!(timestamp_to_datetime(0).timestamp(), 0);
    }

    #[test]
    fn a_timestamp_too_large_for_a_date_is_the_end_of_the_year_9999() {
        use chrono::Datelike;
        for nanoseconds in [
            u128::MAX,
            u64::MAX as u128 * 1_000_000_000,
            253_402_300_800_000_000_000,
        ] {
            let time = timestamp_to_datetime(nanoseconds);
            assert_eq!(time.with_timezone(&Utc).year(), 9999, "{}", nanoseconds);
        }
    }
}
