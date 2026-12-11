//! Pure chart data and geometry: time ranges and bucketing, the latency
//! scale, axis ticks, outage spans and hover hit-testing. No Windows or UI
//! types, so any renderer can reuse it.

use chrono::{DateTime, Duration, DurationRound, Local, TimeZone, Timelike};
#[cfg(test)]
use std::collections::VecDeque;

use crate::engine::StoredSample;
use crate::stats::Stats;

/// One bucket of the chart.
pub type Bar = Stats;

const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// A selectable chart window.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct TimeRange {
    pub label: &'static str,
    pub seconds: u32,
}

pub const TIME_RANGES: [TimeRange; 4] = [
    TimeRange {
        label: "1m",
        seconds: 60,
    },
    TimeRange {
        label: "10m",
        seconds: 600,
    },
    TimeRange {
        label: "1h",
        seconds: 3_600,
    },
    TimeRange {
        label: "24h",
        seconds: 86_400,
    },
];

/// Bucket lengths to choose from. Every one divides every `TIME_RANGES`
/// length that is at least as long, so a range is a whole number of buckets.
const BUCKET_SECONDS: [u32; 13] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1_800, 3_600];
/// Narrowest a bucket may be drawn, in physical pixels.
const MIN_BUCKET_PIXELS: u32 = 3;

/// Seconds per bucket for a range drawn `plot_width_pixels` wide: the finest
/// that keeps each bucket at least three pixels wide. A range of a minute or
/// less always uses one-second buckets.
pub fn bucket_seconds(range_seconds: u32, plot_width_pixels: u32) -> u32 {
    if range_seconds <= 60 {
        return 1;
    }
    let max_buckets = (plot_width_pixels / MIN_BUCKET_PIXELS).max(1);
    for seconds in &BUCKET_SECONDS {
        if range_seconds.is_multiple_of(*seconds) && range_seconds / seconds <= max_buckets {
            return *seconds;
        }
    }
    range_seconds
}

/// The end of the newest bucket: the next clock multiple of the bucket
/// length after `now`.
pub fn window_end(now: DateTime<Local>, bucket_seconds: u32) -> DateTime<Local> {
    let interval = Duration::seconds(bucket_seconds.max(1) as i64);
    (now + interval).duration_trunc(interval).unwrap_or(now)
}

/// When bucket `index` of `bar_count` starts, given the end of the newest
/// bucket (see `window_end`).
pub fn bucket_start<Tz: TimeZone>(
    window_end: &DateTime<Tz>,
    bucket_seconds: u32,
    bar_count: usize,
    index: usize,
) -> DateTime<Tz> {
    let buckets_back = bar_count.saturating_sub(index) as i64;
    window_end.clone() - Duration::seconds(bucket_seconds as i64 * buckets_back)
}

fn nanos(time: &DateTime<Local>) -> u128 {
    time.timestamp_nanos_opt().unwrap_or(0).max(0) as u128
}

/// Groups samples into `bar_count` buckets of `bucket_seconds`, the last one
/// ending at `window_end`. `samples` must be sorted oldest first.
///
/// A sample dated at or after `window_end` is left out. That happens when
/// the system clock is moved back while samples are held.
pub fn bucket_samples<'a, I>(
    samples: I,
    window_end: DateTime<Local>,
    bucket_seconds: u32,
    bar_count: usize,
) -> Vec<Bar>
where
    I: IntoIterator<Item = &'a StoredSample>,
    I::IntoIter: DoubleEndedIterator,
{
    let mut bars = vec![Bar::default(); bar_count];
    let bucket = bucket_seconds.max(1) as u128 * NANOS_PER_SECOND;
    let end = nanos(&window_end);
    let start = end.saturating_sub(bucket * bar_count as u128);
    for sample in samples.into_iter().rev() {
        let timestamp = sample.time();
        if timestamp < start {
            break;
        }
        if timestamp < end {
            let index = ((timestamp - start) / bucket) as usize;
            if let Some(bar) = bars.get_mut(index) {
                bar.update(sample.reply());
            }
        }
    }
    bars
}

/// Vertical position of `value`, as a distance down from the top of a plot
/// `plot_height` tall that shows `min` at the bottom and `max` at the top.
/// Values outside the bounds land on the nearest edge.
pub fn value_y(value: f32, min: u16, max: u16, plot_height: f32) -> f32 {
    if max <= min {
        return plot_height;
    }
    let (min, max) = (min as f32, max as f32);
    let ratio = (clip(value, min, max) - min) / (max - min);
    plot_height * (1.0 - ratio)
}

/// The smallest step of the form 1, 2 or 5 times a power of ten that divides
/// `span` into at most `max_intervals` intervals.
fn nice_step(span: u32, max_intervals: u32) -> u32 {
    let max_intervals = max_intervals.max(1);
    let mut magnitude = 1u32;
    loop {
        for factor in &[1u32, 2, 5] {
            let step = factor * magnitude;
            if span / step <= max_intervals {
                return step;
            }
        }
        magnitude *= 10;
    }
}

/// Whether `step` reads as a round number: one or two significant digits
/// (25, 500, 7500) or 125 times a power of ten.
fn is_round(step: u32) -> bool {
    let mut digits = step;
    while digits != 0 && digits.is_multiple_of(10) {
        digits /= 10;
    }
    digits != 0 && (digits < 100 || digits == 125)
}

/// The labelled gridlines of a scale from 0 to `top`, lowest first: at most
/// four, evenly spaced, ending exactly at `top`, and none at 0. The spacing
/// is the finest that gives round values; a top with no round fraction has
/// only itself.
pub fn y_ticks(top: u16) -> Vec<u16> {
    if top == 0 {
        return Vec::new();
    }
    let top = top as u32;
    let intervals = [4u32, 3, 2]
        .iter()
        .copied()
        .find(|n| top.is_multiple_of(*n) && is_round(top / n))
        .unwrap_or(1);
    (1..=intervals)
        .map(|index| (top / intervals * index) as u16)
        .collect()
}

/// The saved "top of scale" value that means automatic. Zero was never a
/// usable top (it drew nothing), so no earlier setting changes meaning.
pub const AUTO_TOP: u16 = 0;
/// The lowest top the automatic scale uses, in milliseconds.
pub const AUTO_TOP_FLOOR: u32 = 100;

/// The tops the scale buttons offer, as saved, and what each button says.
pub const SCALE_TOPS: [u16; 5] = [AUTO_TOP, 50, 100, 250, 1_000];
pub const SCALE_LABELS: [&str; 5] = ["auto", "50", "100", "250", "1000"];

/// Which scale button is in force for a saved top. `None` for a saved value
/// that is not one of the buttons: it is still used, with nothing selected.
pub fn selected_scale(saved_top: u16) -> Option<usize> {
    SCALE_TOPS.iter().position(|top| *top == saved_top)
}

/// The highest reply in any bucket, if there was one.
pub fn highest_reply(bars: &[Bar]) -> Option<u32> {
    bars.iter()
        .filter(|bar| bar.count > 0)
        .map(|bar| u32::from(bar.max))
        .max()
}

/// The latency range to draw, lowest and highest. The bottom is always 0.
///
/// A saved top is used as it is. `AUTO_TOP` gives an automatic top: a round
/// number at or above the highest reply on show, never below 100 ms.
pub fn scale_bounds(saved_top: u16, highest: Option<u32>) -> (u16, u16) {
    if saved_top != AUTO_TOP {
        return (0, saved_top);
    }
    let needed = highest.unwrap_or(0).max(1);
    let step = nice_step(needed, 4);
    let round = needed.div_ceil(step) * step;
    (0, round.max(AUTO_TOP_FLOOR).min(u16::MAX as u32) as u16)
}

/// How times and dates are written for the user. The shell supplies the
/// Windows locale's formats; everything that builds text takes this, so it
/// can be tested without them.
pub trait TimeText {
    /// A time of day, with or without seconds.
    fn time(&self, time: &DateTime<Local>, seconds: bool) -> String;
    /// A short date.
    fn date(&self, time: &DateTime<Local>) -> String;
}

/// Fixed 24-hour formats, for tests.
#[cfg(test)]
pub struct PlainTimes;

#[cfg(test)]
impl TimeText for PlainTimes {
    fn time(&self, time: &DateTime<Local>, seconds: bool) -> String {
        time.format(if seconds { "%H:%M:%S" } else { "%H:%M" })
            .to_string()
    }

    fn date(&self, time: &DateTime<Local>) -> String {
        time.format("%Y-%m-%d").to_string()
    }
}

/// A zone offset as `UTC`, `UTC-5` or `UTC+5:30`, from seconds east of UTC.
pub fn utc_offset_text(offset_seconds: i32) -> String {
    let minutes = offset_seconds.abs() / 60;
    let sign = if offset_seconds < 0 { '-' } else { '+' };
    match (minutes / 60, minutes % 60) {
        (0, 0) => "UTC".to_string(),
        (hours, 0) => format!("UTC{}{}", sign, hours),
        (hours, minutes) => format!("UTC{}{}:{:02}", sign, hours, minutes),
    }
}

/// A window's start and end in nanoseconds since the Unix epoch.
pub fn window_nanos(window_end: DateTime<Local>, window_seconds: u32) -> (u128, u128) {
    let end = nanos(&window_end);
    (
        end.saturating_sub(window_seconds as u128 * NANOS_PER_SECOND),
        end,
    )
}

const X_TICK_STEPS_SECONDS: [u32; 16] = [
    1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1_800, 3_600, 7_200, 10_800, 21_600,
];

/// Seconds between X-axis ticks so that a window of `window_seconds` carries
/// at most `max_ticks` of them.
pub fn x_tick_step(window_seconds: u32, max_ticks: usize) -> u32 {
    let max_ticks = max_ticks.max(1) as u32;
    for step in &X_TICK_STEPS_SECONDS {
        if window_seconds / step <= max_ticks {
            return *step;
        }
    }
    X_TICK_STEPS_SECONDS[X_TICK_STEPS_SECONDS.len() - 1]
}

/// The wall-clock multiples of `step_seconds` inside the window that ends at
/// `window_end`, each with its position across the window from 0.0 (left)
/// to 1.0 (right).
pub fn x_ticks<Tz: TimeZone>(
    window_end: &DateTime<Tz>,
    window_seconds: u32,
    step_seconds: u32,
) -> Vec<(f32, DateTime<Tz>)> {
    if window_seconds == 0 {
        return Vec::new();
    }
    let step = step_seconds.max(1);
    let start = window_end.clone() - Duration::seconds(window_seconds as i64);
    let past_step = start.num_seconds_from_midnight() % step;
    let mut offset = if past_step == 0 { 0 } else { step - past_step };
    let mut ticks = Vec::new();
    while offset < window_seconds {
        ticks.push((
            offset as f32 / window_seconds as f32,
            start.clone() + Duration::seconds(offset as i64),
        ));
        offset += step;
    }
    ticks
}

/// A run of buckets, `start..end`, during which the connection was down.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct OutageSpan {
    pub start: usize,
    pub end: usize,
}

/// The buckets each outage touches, for a chart of `bar_count` buckets of
/// `bucket_seconds` ending at `window_end`. `outages` are (start, end) times,
/// oldest first; ones outside the window are dropped and adjoining ones are
/// joined.
pub fn outage_spans(
    outages: &[(DateTime<Local>, DateTime<Local>)],
    window_end: DateTime<Local>,
    bucket_seconds: u32,
    bar_count: usize,
) -> Vec<OutageSpan> {
    let bucket = bucket_seconds.max(1) as u128 * NANOS_PER_SECOND;
    let window_end = nanos(&window_end);
    let window_start = window_end.saturating_sub(bucket * bar_count as u128);
    let mut spans: Vec<OutageSpan> = Vec::new();
    for (from, to) in outages {
        let (from, to) = (nanos(from), nanos(to));
        if to < window_start || from >= window_end || to < from {
            continue;
        }
        let start = (from.saturating_sub(window_start) / bucket) as usize;
        // The bucket holding the last instant is included.
        let end = (((to.min(window_end - 1) - window_start) / bucket) as usize + 1).min(bar_count);
        match spans.last_mut() {
            Some(span) if span.end >= start => span.end = span.end.max(end),
            _ => spans.push(OutageSpan { start, end }),
        }
    }
    spans
}

/// The bucket under `x`, measured from the left edge of a plot `plot_width`
/// wide. `None` outside the plot.
pub fn bucket_at(x: f32, plot_width: f32, bar_count: usize) -> Option<usize> {
    // Written as negations so that a NaN width or position is rejected too.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    if bar_count == 0 || !(plot_width > 0.0) || !(x >= 0.0 && x < plot_width) {
        return None;
    }
    let index = (x / plot_width * bar_count as f32) as usize;
    Some(index.min(bar_count - 1))
}

/// The first line of a bucket's hover text: when it starts (to the second
/// for buckets shorter than a minute) and the zone, as `5:16:04 PM UTC-5`.
/// This is the one place the zone is shown.
pub fn tooltip_time(start: &DateTime<Local>, bucket_seconds: u32, times: &dyn TimeText) -> String {
    format!(
        "{} {}",
        times.time(start, bucket_seconds < 60),
        utc_offset_text(start.offset().local_minus_utc())
    )
}

/// Two-line hover text for a bucket: `time` (see `tooltip_time`), then the
/// lowest, average and highest reply or "timeout". `None` for a bucket with
/// no samples.
pub fn tooltip_text(bar: &Bar, time: &str) -> Option<String> {
    match bar.average() {
        Some(average) => Some(format!(
            "{}\nmin {}  avg {}  max {} ms{}",
            time,
            bar.min,
            average,
            bar.max,
            if bar.timeout { "  (timeouts)" } else { "" }
        )),
        None if bar.timeout => Some(format!("{}\ntimeout", time)),
        None => None,
    }
}

fn clip<T: PartialOrd>(value: T, min: T, max: T) -> T {
    let mut result = value;
    if result < min {
        result = min;
    };
    if result > max {
        result = max;
    };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils;

    const SECOND: u128 = 1_000_000_000;
    /// A whole minute, so bucket edges are easy to reason about.
    const T0: u128 = 1_700_000_040 * SECOND;

    fn sample(offset_millis: u128, rtt: Option<u16>) -> StoredSample {
        StoredSample::new(T0 + offset_millis * 1_000_000, rtt, 0)
    }

    fn at(offset_millis: u128) -> DateTime<Local> {
        utils::timestamp_to_datetime(T0 + offset_millis * 1_000_000)
    }

    fn stats(values: &[u16]) -> Bar {
        let mut stats = Bar::default();
        for value in values {
            stats.update(Some(*value));
        }
        stats
    }

    #[test]
    fn the_four_ranges_are_a_minute_to_a_day() {
        let labels: Vec<&str> = TIME_RANGES.iter().map(|range| range.label).collect();
        assert_eq!(labels, ["1m", "10m", "1h", "24h"]);
        let seconds: Vec<u32> = TIME_RANGES.iter().map(|range| range.seconds).collect();
        assert_eq!(seconds, [60, 600, 3_600, 86_400]);
    }

    #[test]
    fn buckets_widen_so_they_stay_at_least_three_pixels_wide() {
        // One minute is always one-second buckets, however narrow the plot.
        assert_eq!(bucket_seconds(60, 600), 1);
        assert_eq!(bucket_seconds(60, 30), 1);
        // 600 px holds 200 buckets.
        assert_eq!(bucket_seconds(600, 600), 5);
        assert_eq!(bucket_seconds(3_600, 600), 30);
        assert_eq!(bucket_seconds(86_400, 600), 600);
        assert_eq!(bucket_seconds(600, 1_800), 1);
        assert_eq!(bucket_seconds(86_400, 4_000), 120);
        // Degenerate widths still give a whole number of buckets.
        assert_eq!(bucket_seconds(600, 0), 600);
        assert_eq!(bucket_seconds(86_400, 3), 86_400);
        for range in &TIME_RANGES {
            for width in &[0u32, 1, 100, 304, 608, 1_000, 3_840] {
                let bucket = bucket_seconds(range.seconds, *width);
                assert_eq!(range.seconds % bucket, 0);
                let count = range.seconds / bucket;
                assert!(count == 1 || range.seconds <= 60 || count * 3 <= *width);
            }
        }
    }

    #[test]
    fn samples_fall_into_clock_aligned_one_second_buckets() {
        let mut samples = VecDeque::new();
        samples.push_back(sample(0, Some(10))); // second 0
        samples.push_back(sample(250, Some(30))); // second 0
        samples.push_back(sample(1_000, None)); // second 1
        samples.push_back(sample(3_100, Some(40))); // second 3
        samples.push_back(sample(3_900, Some(20))); // second 3
        let end = window_end(at(3_950), 1);
        assert_eq!(end, at(4_000));

        let bars = bucket_samples(&samples, end, 1, 5);
        assert_eq!(bars.len(), 5);
        // Buckets cover seconds -1, 0, 1, 2, 3.
        assert_eq!(bars[0].count, 0);
        assert_eq!(
            (bars[1].count, bars[1].min, bars[1].max, bars[1].total),
            (2, 10, 30, 40)
        );
        assert!(!bars[1].timeout);
        assert_eq!(bars[2].count, 0);
        assert!(bars[2].timeout);
        assert_eq!(bars[3].count, 0);
        assert!(!bars[3].timeout);
        assert_eq!((bars[4].count, bars[4].min, bars[4].max), (2, 20, 40));
    }

    #[test]
    fn longer_buckets_collect_everything_in_their_span() {
        let mut samples = VecDeque::new();
        samples.push_back(sample(0, Some(10)));
        samples.push_back(sample(29_999, Some(50)));
        samples.push_back(sample(30_000, None));
        // The slowest reply a stored sample can hold.
        const SLOWEST: u16 = u16::MAX - 1;
        samples.push_back(sample(65_000, Some(SLOWEST)));
        samples.push_back(sample(66_000, Some(SLOWEST)));
        let end = window_end(at(70_000), 30);
        assert_eq!(end, at(90_000));
        // Buckets: -30..0, 0..30, 30..60, 60..90 seconds.
        let bars = bucket_samples(&samples, end, 30, 4);
        assert_eq!(bars[0].count, 0);
        assert_eq!((bars[1].count, bars[1].min, bars[1].max), (2, 10, 50));
        assert_eq!((bars[2].count, bars[2].timeout), (0, true));
        // Two of the slowest possible replies do not overflow the total.
        assert_eq!((bars[3].count, bars[3].total), (2, 2 * SLOWEST as u32));
        assert_eq!(bars[3].average(), Some(SLOWEST));
    }

    #[test]
    fn samples_older_than_the_window_are_left_out() {
        let mut samples = VecDeque::new();
        samples.push_back(sample(0, Some(10)));
        samples.push_back(sample(5_000, Some(20)));
        let bars = bucket_samples(&samples, window_end(at(5_500), 1), 1, 2);
        assert_eq!(bars[0].count, 0);
        assert_eq!((bars[1].count, bars[1].min), (1, 20));
    }

    #[test]
    fn no_samples_and_no_bars_are_both_fine() {
        let end = window_end(at(0), 1);
        let empty = VecDeque::new();
        assert!(
            bucket_samples(&empty, end, 1, 3)
                .iter()
                .all(|bar| bar.count == 0)
        );
        let mut samples = VecDeque::new();
        samples.push_back(sample(0, Some(10)));
        assert!(bucket_samples(&samples, end, 1, 0).is_empty());
    }

    #[test]
    fn a_whole_second_now_still_ends_the_last_bucket_one_second_later() {
        let mut samples = VecDeque::new();
        samples.push_back(sample(0, Some(10)));
        let end = window_end(at(0), 1);
        assert_eq!(end, at(1_000));
        assert_eq!(bucket_samples(&samples, end, 1, 1)[0].count, 1);
    }

    #[test]
    fn samples_from_after_the_window_are_left_out() {
        // The clock moved back: the newest samples are dated in the future.
        let mut samples = VecDeque::new();
        samples.push_back(sample(0, Some(10)));
        samples.push_back(sample(60_000, Some(99)));
        samples.push_back(sample(1_000, Some(20)));
        let bars = bucket_samples(&samples, window_end(at(1_500), 1), 1, 2);
        assert_eq!((bars[0].count, bars[0].min), (1, 10));
        assert_eq!((bars[1].count, bars[1].min), (1, 20));
    }

    #[test]
    fn bucket_times_step_back_from_the_window_end() {
        let end = window_end(at(3_950), 1);
        assert_eq!(bucket_start(&end, 1, 5, 4), at(3_000));
        assert_eq!(bucket_start(&end, 1, 5, 0), at(0) - Duration::seconds(1));
        assert_eq!(bucket_start(&end, 1, 5, 5), end);
        let end = window_end(at(70_000), 30);
        assert_eq!(bucket_start(&end, 30, 4, 1), at(0));
        assert_eq!(bucket_start(&end, 30, 4, 3), at(60_000));
    }

    #[test]
    fn values_map_to_a_distance_from_the_top_and_clip_to_the_plot() {
        assert_eq!(value_y(0.0, 0, 100, 200.0), 200.0);
        assert_eq!(value_y(100.0, 0, 100, 200.0), 0.0);
        assert_eq!(value_y(25.0, 0, 100, 200.0), 150.0);
        assert_eq!(value_y(60.0, 10, 110, 200.0), 100.0);
        assert_eq!(value_y(500.0, 0, 100, 200.0), 0.0);
        assert_eq!(value_y(5.0, 10, 110, 200.0), 200.0);
        assert_eq!(value_y(30.0, 30, 30, 200.0), 200.0);
        assert_eq!(value_y(30.0, 50, 20, 200.0), 200.0);
    }

    #[test]
    fn y_ticks_are_at_most_four_round_values_ending_at_the_top() {
        assert_eq!(y_ticks(100), vec![25, 50, 75, 100]);
        assert_eq!(y_ticks(50), vec![25, 50]);
        assert_eq!(y_ticks(250), vec![125, 250]);
        assert_eq!(y_ticks(1_000), vec![250, 500, 750, 1_000]);
        // Tops the automatic scale produces.
        assert_eq!(y_ticks(150), vec![50, 100, 150]);
        assert_eq!(y_ticks(400), vec![100, 200, 300, 400]);
        assert_eq!(y_ticks(1_500), vec![500, 1_000, 1_500]);
        // A saved top with no round fraction is labelled alone.
        assert_eq!(y_ticks(137), vec![137]);
        assert_eq!(y_ticks(u16::MAX), vec![u16::MAX]);
        assert_eq!(y_ticks(1), vec![1]);
        assert!(y_ticks(0).is_empty());
        for top in 1..=u16::MAX {
            let ticks = y_ticks(top);
            assert!(!ticks.is_empty() && ticks.len() <= 4, "{:?}", ticks);
            assert_eq!(ticks.last(), Some(&top));
            assert!(ticks[0] > 0 && ticks.windows(2).all(|pair| pair[1] - pair[0] == ticks[0]));
        }
    }

    #[test]
    fn the_automatic_top_is_a_round_number_of_at_least_100() {
        assert_eq!(scale_bounds(AUTO_TOP, None), (0, 100));
        assert_eq!(scale_bounds(AUTO_TOP, Some(13)), (0, 100));
        assert_eq!(scale_bounds(AUTO_TOP, Some(100)), (0, 100));
        // It grows with a spike and comes back when the spike has gone.
        assert_eq!(scale_bounds(AUTO_TOP, Some(101)), (0, 150));
        assert_eq!(scale_bounds(AUTO_TOP, Some(120)), (0, 150));
        assert_eq!(scale_bounds(AUTO_TOP, Some(340)), (0, 400));
        assert_eq!(scale_bounds(AUTO_TOP, Some(1_100)), (0, 1_500));
        assert_eq!(scale_bounds(AUTO_TOP, Some(40)), (0, 100));
        assert_eq!(scale_bounds(AUTO_TOP, Some(u16::MAX as u32)), (0, u16::MAX));
    }

    #[test]
    fn a_saved_top_is_used_as_it_is() {
        assert_eq!(scale_bounds(100, Some(900)), (0, 100));
        assert_eq!(scale_bounds(50, Some(900)), (0, 50));
        assert_eq!(scale_bounds(250, None), (0, 250));
        // Not one of the buttons: a value the old inputs saved.
        assert_eq!(scale_bounds(1_500, Some(3)), (0, 1_500));
        assert_eq!(scale_bounds(1, Some(3)), (0, 1));
    }

    #[test]
    fn the_scale_buttons_are_auto_and_four_fixed_tops() {
        assert_eq!(SCALE_LABELS, ["auto", "50", "100", "250", "1000"]);
        assert_eq!(SCALE_TOPS, [AUTO_TOP, 50, 100, 250, 1_000]);
        assert_eq!(selected_scale(AUTO_TOP), Some(0));
        assert_eq!(selected_scale(100), Some(2));
        assert_eq!(selected_scale(1_000), Some(4));
        // A saved top that is not a button leaves none selected.
        assert_eq!(selected_scale(300), None);
        for (top, label) in SCALE_TOPS.iter().zip(SCALE_LABELS.iter()).skip(1) {
            assert_eq!(top.to_string(), *label);
        }
    }

    #[test]
    fn zone_offsets_are_short() {
        assert_eq!(utc_offset_text(0), "UTC");
        assert_eq!(utc_offset_text(-5 * 3_600), "UTC-5");
        assert_eq!(utc_offset_text(10 * 3_600), "UTC+10");
        assert_eq!(utc_offset_text(5 * 3_600 + 30 * 60), "UTC+5:30");
        assert_eq!(utc_offset_text(-(3 * 3_600 + 30 * 60)), "UTC-3:30");
        assert_eq!(utc_offset_text(45 * 60), "UTC+0:45");
    }

    #[test]
    fn a_window_is_its_length_before_its_end() {
        assert_eq!(window_nanos(at(0), 60), (T0 - 60 * SECOND, T0));
        assert_eq!(window_nanos(at(1_000), 0), (T0 + SECOND, T0 + SECOND));
    }

    #[test]
    fn the_highest_reply_ignores_buckets_without_one() {
        let mut timeout_only = Bar::default();
        timeout_only.update(None);
        assert_eq!(highest_reply(&[]), None);
        assert_eq!(highest_reply(&[timeout_only, stats(&[])]), None);
        assert_eq!(
            highest_reply(&[stats(&[12, 38]), timeout_only, stats(&[20])]),
            Some(38)
        );
    }

    #[test]
    fn x_tick_steps_keep_the_tick_count_down() {
        assert_eq!(x_tick_step(60, 60), 1);
        assert_eq!(x_tick_step(60, 6), 10);
        assert_eq!(x_tick_step(60, 3), 30);
        assert_eq!(x_tick_step(600, 6), 120);
        assert_eq!(x_tick_step(3_600, 6), 600);
        assert_eq!(x_tick_step(86_400, 6), 21_600);
        assert_eq!(x_tick_step(86_400, 12), 7_200);
        assert_eq!(x_tick_step(60, 0), 60);
        assert_eq!(x_tick_step(10_000_000, 2), 21_600);
    }

    #[test]
    fn x_ticks_sit_on_wall_clock_multiples_of_the_step() {
        use chrono::Utc;
        let end = Utc.with_ymd_and_hms(2026, 12, 9, 14, 3, 27).unwrap();
        // The window runs 14:02:47 .. 14:03:27.
        let actual: Vec<(f32, String)> = x_ticks(&end, 40, 10)
            .iter()
            .map(|(position, time)| (*position, time.format("%H:%M:%S").to_string()))
            .collect();
        let expected = vec![
            (3.0 / 40.0, "14:02:50".to_string()),
            (13.0 / 40.0, "14:03:00".to_string()),
            (23.0 / 40.0, "14:03:10".to_string()),
            (33.0 / 40.0, "14:03:20".to_string()),
        ];
        assert_eq!(actual, expected);
        assert_eq!(x_ticks(&end, 40, 60).len(), 1);
        assert_eq!(x_ticks(&end, 40, 1).len(), 40);
        assert!(x_ticks(&end, 0, 10).is_empty());

        // A day in six-hour steps, whatever the bucket length is.
        let end = Utc.with_ymd_and_hms(2026, 12, 9, 14, 10, 0).unwrap();
        let day: Vec<String> = x_ticks(&end, 86_400, 21_600)
            .iter()
            .map(|(_position, time)| time.format("%d %H:%M").to_string())
            .collect();
        assert_eq!(day, ["08 18:00", "09 00:00", "09 06:00", "09 12:00"]);
        // A tick exactly at the left edge is kept, one at the right edge is not.
        let end = Utc.with_ymd_and_hms(2026, 12, 9, 14, 0, 0).unwrap();
        let hour: Vec<f32> = x_ticks(&end, 3_600, 1_800)
            .iter()
            .map(|tick| tick.0)
            .collect();
        assert_eq!(hour, [0.0, 0.5]);
    }

    #[test]
    fn outage_spans_cover_the_buckets_each_outage_touches() {
        let end = at(10_000);
        // Ten one-second buckets covering seconds 0..10.
        let spans = |outages: &[(u128, u128)]| {
            let outages: Vec<_> = outages
                .iter()
                .map(|(from, to)| (at(*from), at(*to)))
                .collect();
            outage_spans(&outages, end, 1, 10)
        };
        assert_eq!(spans(&[]), vec![]);
        assert_eq!(
            spans(&[(2_200, 4_100)]),
            vec![OutageSpan { start: 2, end: 5 }]
        );
        // Within one bucket it still shows.
        assert_eq!(
            spans(&[(2_200, 2_300)]),
            vec![OutageSpan { start: 2, end: 3 }]
        );
        // Adjoining outages are joined; separate ones are not.
        assert_eq!(
            spans(&[(1_000, 1_900), (2_000, 2_500), (7_000, 7_500)]),
            vec![
                OutageSpan { start: 1, end: 3 },
                OutageSpan { start: 7, end: 8 }
            ]
        );
        // Clipped to the window at both ends.
        assert_eq!(
            spans(&[(0, 500), (9_500, 30_000)]),
            vec![
                OutageSpan { start: 0, end: 1 },
                OutageSpan { start: 9, end: 10 }
            ]
        );
        // Entirely outside the window.
        assert_eq!(spans(&[(10_000, 12_000)]), vec![]);

        // Coarse buckets: 30 s each over 0..120 s.
        let coarse = outage_spans(&[(at(31_000), at(45_000))], at(120_000), 30, 4);
        assert_eq!(coarse, vec![OutageSpan { start: 1, end: 2 }]);
        // An outage that began before the window opens at its first bucket.
        let old = outage_spans(&[(at(0), at(70_000))], at(180_000), 30, 4);
        assert_eq!(old, vec![OutageSpan { start: 0, end: 1 }]);
        assert_eq!(
            outage_spans(&[(at(0), at(50_000))], at(180_000), 30, 4),
            vec![]
        );
        assert_eq!(
            outage_spans(&[(at(0), at(1_000))], at(10_000), 1, 0),
            vec![]
        );
    }

    #[test]
    fn hit_testing_maps_a_pixel_to_its_bucket() {
        assert_eq!(bucket_at(0.0, 400.0, 40), Some(0));
        assert_eq!(bucket_at(9.9, 400.0, 40), Some(0));
        assert_eq!(bucket_at(10.0, 400.0, 40), Some(1));
        assert_eq!(bucket_at(399.9, 400.0, 40), Some(39));
        assert_eq!(bucket_at(400.0, 400.0, 40), None);
        assert_eq!(bucket_at(-0.1, 400.0, 40), None);
        assert_eq!(bucket_at(f32::NAN, 400.0, 40), None);
        assert_eq!(bucket_at(5.0, 0.0, 40), None);
        assert_eq!(bucket_at(5.0, 400.0, 0), None);
    }

    #[test]
    fn tooltips_give_the_time_and_the_replies_or_timeout() {
        assert_eq!(
            tooltip_text(&stats(&[12, 20, 13]), "5:16:04 PM UTC-5"),
            Some("5:16:04 PM UTC-5\nmin 12  avg 15  max 20 ms".to_string())
        );
        let mut lossy = stats(&[12]);
        lossy.update(None);
        assert_eq!(
            tooltip_text(&lossy, "14:03:07"),
            Some("14:03:07\nmin 12  avg 12  max 12 ms  (timeouts)".to_string())
        );
        let mut out = Bar::default();
        out.update(None);
        assert_eq!(
            tooltip_text(&out, "14:03"),
            Some("14:03\ntimeout".to_string())
        );
        assert_eq!(tooltip_text(&Bar::default(), "14:03"), None);
    }

    #[test]
    fn the_tooltip_time_has_seconds_for_short_buckets_and_the_zone() {
        let start = at(7_000);
        let zone = utc_offset_text(start.offset().local_minus_utc());
        assert_eq!(
            tooltip_time(&start, 1, &PlainTimes),
            format!("{} {}", start.format("%H:%M:%S"), zone)
        );
        assert_eq!(
            tooltip_time(&start, 60, &PlainTimes),
            format!("{} {}", start.format("%H:%M"), zone)
        );
    }
}
