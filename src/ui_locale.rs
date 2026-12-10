//! Times and dates written the way the user's Windows settings ask for:
//! 12 or 24 hour, the AM and PM words, separators and the short date order.

use chrono::{DateTime, Datelike, Local, Timelike};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS, TIME_NOSECONDS,
};
use windows::core::PCWSTR;

use crate::chart_model::TimeText;

/// The user's default locale, as Windows formats it.
pub struct LocaleTimes;

#[derive(Clone, Copy)]
enum Part {
    Time { seconds: bool },
    Date,
}

/// The one place that asks Windows. `None` if it cannot format the value.
fn format(time: &DateTime<Local>, part: Part) -> Option<String> {
    // The wall-clock fields as they are: Windows only formats them, it does
    // no time zone conversion.
    let fields = SYSTEMTIME {
        wYear: time.year() as u16,
        wMonth: time.month() as u16,
        wDayOfWeek: time.weekday().num_days_from_sunday() as u16,
        wDay: time.day() as u16,
        wHour: time.hour() as u16,
        wMinute: time.minute() as u16,
        wSecond: time.second() as u16,
        wMilliseconds: 0,
    };
    let mut text = [0u16; 80];
    // SAFETY: `fields` and `text` are stack-allocated and live for the call;
    // a null locale name selects `LOCALE_NAME_USER_DEFAULT`.
    let length = unsafe {
        match part {
            Part::Time { seconds } => GetTimeFormatEx(
                PCWSTR::null(),
                if seconds {
                    TIME_FORMAT_FLAGS(0)
                } else {
                    TIME_NOSECONDS
                },
                Some(&fields),
                PCWSTR::null(),
                Some(&mut text),
            ),
            Part::Date => GetDateFormatEx(
                PCWSTR::null(),
                DATE_SHORTDATE,
                Some(&fields),
                PCWSTR::null(),
                Some(&mut text),
                PCWSTR::null(),
            ),
        }
    };
    // The length counts the terminating null; zero is failure.
    if length <= 1 {
        return None;
    }
    Some(String::from_utf16_lossy(&text[..length as usize - 1]))
}

impl TimeText for LocaleTimes {
    fn time(&self, time: &DateTime<Local>, seconds: bool) -> String {
        format(time, Part::Time { seconds }).unwrap_or_else(|| {
            time.format(if seconds { "%H:%M:%S" } else { "%H:%M" })
                .to_string()
        })
    }

    fn date(&self, time: &DateTime<Local>) -> String {
        format(time, Part::Date).unwrap_or_else(|| time.format("%Y-%m-%d").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn the_locale_formats_carry_the_fields_they_were_given() {
        // The format itself is the user's; only what must hold in any locale
        // is checked: the minutes appear, seconds only when asked for, and
        // the date is not empty and is not the time.
        let time = Local.with_ymd_and_hms(2026, 12, 9, 17, 16, 43).unwrap();
        let with_seconds = LocaleTimes.time(&time, true);
        let without = LocaleTimes.time(&time, false);
        assert!(
            with_seconds.contains("16") && with_seconds.contains("43"),
            "{}",
            with_seconds
        );
        assert!(
            without.contains("16") && !without.contains("43"),
            "{}",
            without
        );
        assert!(with_seconds.len() > without.len());
        let date = LocaleTimes.date(&time);
        assert!(
            !date.is_empty() && date != with_seconds && date.contains('9'),
            "{}",
            date
        );
    }
}
