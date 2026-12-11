//! UI-agnostic sampling core: pingers, the sample buffer, outage tracking,
//! running totals and the two log files. Nothing here may depend on a UI crate.

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Duration, Local};
use directories::UserDirs;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use winping::{Buffer, Pinger};

use crate::chart_model::TimeText;
use crate::utils;

pub const MIN_PING_TIME_MILLIS: u32 = 1010;
const MIN_TIMEOUT_INTERVAL_NANOS: u128 = 1_000_000_000;
const AUTO_SAVE_MINS: i64 = 5;
/// Samples older than this, measured from the newest sample, are dropped.
pub const RETENTION_HOURS: u128 = 24;
const RETENTION_NANOS: u128 = RETENTION_HOURS * 60 * 60 * 1_000_000_000;

/// How both log files write a time: RFC 3339 local time with its offset, to
/// the millisecond, as in `2026-12-09T16:32:00.352-05:00`.
const LOG_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.3f%:z";

fn log_time<Tz: chrono::TimeZone>(time: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    time.format(LOG_TIME_FORMAT).to_string()
}

/// The default probe addresses: CloudFlare, Google, Cisco OpenDNS, Quad9.
pub const PROVIDERS: [IpAddr; 4] = [
    IpAddr::V4(Ipv4Addr::new(1, 1, 1, 2)),
    IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
    IpAddr::V4(Ipv4Addr::new(208, 67, 222, 222)),
    IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)),
];
/// The list of probe addresses is never empty and never longer than this.
pub const MAX_PROBES: usize = 8;

/// The addresses being probed, in the order the user sees them.
pub type Probes = Vec<IpAddr>;

pub fn default_probes() -> Probes {
    PROVIDERS.to_vec()
}

/// Whether `address` is on this machine or its own network rather than out
/// on the internet: private, link-local, loopback and carrier-grade NAT
/// addresses, and IPv6 loopback, link-local and unique-local ones. A router
/// goes on answering when the connection behind it is down, so these
/// addresses say nothing about an outage.
pub fn is_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 10
                || a == 127
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 169 && b == 254)
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || first & 0xffc0 == 0xfe80 || first & 0xfe00 == 0xfc00
        }
    }
}

/// Why an address cannot be added to the list of probes.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum AddressError {
    Empty,
    NotAnAddress,
    /// It is already in the list.
    Duplicate,
    /// The list already has `MAX_PROBES` addresses.
    ListFull,
    /// More different addresses have samples in the buffer than it can tell
    /// apart (see `MAX_ADDRESSES`).
    TooManyToday,
}

impl AddressError {
    /// What to tell the person who typed it. `None` for nothing typed.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            AddressError::Empty => None,
            AddressError::NotAnAddress => {
                Some("Not an address. Use a form like 8.8.8.8 or 2001:4860:4860::8888.")
            }
            AddressError::Duplicate => Some("Already in the list."),
            AddressError::ListFull => Some("The list is full."),
            AddressError::TooManyToday => {
                Some("Too many different addresses in one day. Try again tomorrow.")
            }
        }
    }
}

/// Checks text typed as a new probe address: an IPv4 or IPv6 address that
/// is not in `current`. Surrounding spaces are ignored.
pub fn validate_address(text: &str, current: &[IpAddr]) -> Result<IpAddr, AddressError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(AddressError::Empty);
    }
    let address: IpAddr = text.parse().map_err(|_| AddressError::NotAnAddress)?;
    if current.contains(&address) {
        Err(AddressError::Duplicate)
    } else if current.len() >= MAX_PROBES {
        Err(AddressError::ListFull)
    } else {
        Ok(address)
    }
}

/// A saved list of probe addresses, if it is one to `MAX_PROBES` distinct
/// addresses.
pub fn parse_probes<S: AsRef<str>>(saved: &[S]) -> Option<Probes> {
    if saved.is_empty() || saved.len() > MAX_PROBES {
        return None;
    }
    let mut probes = Probes::new();
    for text in saved {
        let address: IpAddr = text.as_ref().trim().parse().ok()?;
        if probes.contains(&address) {
            return None;
        }
        probes.push(address);
    }
    Some(probes)
}

/// Runs `save` on the chosen log folder. If that fails and the folder is not
/// the default one, runs it on the default instead and returns a line to
/// show the user as well.
///
/// `default` is `None` when the Documents folder cannot be found (see
/// `documents_dir`). Then only a chosen folder can be saved to, and with no
/// folder chosen nothing is: that is an error, like any other failed save.
pub fn save_with_fallback<T>(
    chosen: Option<&Path>,
    default: Option<&Path>,
    mut save: impl FnMut(&Path) -> Result<T>,
) -> (Result<T>, Option<String>) {
    let (chosen, default) = match (chosen, default) {
        (Some(chosen), Some(default)) if chosen != default => (chosen, default),
        (Some(only), None) | (_, Some(only)) => return (save(only), None),
        (None, None) => return (Err(anyhow!(NO_DOCUMENTS)), None),
    };
    match save(chosen) {
        Ok(saved) => (Ok(saved), None),
        Err(error) => (
            save(default),
            Some(format!(
                "Could not write to {} ({:#}); used {} instead",
                chosen.display(),
                error,
                default.display()
            )),
        ),
    }
}

pub const DISCONNECTED: &str = "Disconnected";

/// The time from one tick to a later one (see `Engine::process_sample_at`).
/// Never negative, and never too long for a date to be moved by.
fn outage_length(start_tick: u128, end_tick: u128) -> Duration {
    Duration::nanoseconds(end_tick.saturating_sub(start_tick).min(i64::MAX as u128) as i64)
}

/// Destination, send time in nanoseconds since the Unix epoch, round trip in
/// milliseconds (`None` for a timeout).
pub type Sample = (IpAddr, u128, Option<u16>);

/// A sample as a pinger reports it: with the moment its probe was sent by
/// the clock that only runs forwards, taken together with the send time.
pub type TimedSample = (Sample, Instant);

/// A sample as the buffer keeps it. A day of samples is a third of a million
/// of these, so each is 12 bytes where a `Sample` is 48: the send time as
/// whole nanoseconds in two halves (which keeps the alignment at four bytes
/// and loses nothing the samples log prints), the reply, and the index of the
/// address in the engine's table.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct StoredSample {
    time_low: u32,
    time_high: u32,
    /// Milliseconds, or `NO_REPLY`.
    reply: u16,
    address: u8,
}

const NO_REPLY: u16 = u16::MAX;

impl StoredSample {
    /// A reply of 65,535 ms or more is stored as 65,534.
    pub fn new(time: u128, reply: Option<u16>, address: u8) -> Self {
        let time = time.min(u64::MAX as u128) as u64;
        StoredSample {
            time_low: time as u32,
            time_high: (time >> 32) as u32,
            reply: reply.map_or(NO_REPLY, |rtt| rtt.min(NO_REPLY - 1)),
            address,
        }
    }

    /// Send time in nanoseconds since the Unix epoch.
    pub fn time(&self) -> u128 {
        (((self.time_high as u64) << 32) | self.time_low as u64) as u128
    }

    /// Round trip in milliseconds; `None` for a timeout.
    pub fn reply(&self) -> Option<u16> {
        if self.reply == NO_REPLY {
            None
        } else {
            Some(self.reply)
        }
    }
}

/// The buffer grows by an eighth of its length at a time (at least
/// `BUFFER_SLACK_FLOOR` samples) instead of doubling, and gives room back
/// once more than twice that is spare.
const BUFFER_SLACK_DIVISOR: usize = 8;
const BUFFER_SLACK_FLOOR: usize = 1_024;

fn buffer_slack(length: usize) -> usize {
    (length / BUFFER_SLACK_DIVISOR).max(BUFFER_SLACK_FLOOR)
}

/// The most addresses one byte can tell apart.
const MAX_ADDRESSES: usize = u8::MAX as usize + 1;

/// What the UI should do after one sample has been processed.
#[derive(Debug, PartialEq, Default)]
pub struct SampleEvents {
    /// A line for the on-screen messages, when a notified outage has just ended.
    pub log: Option<String>,
    /// A tray notification to raise.
    pub notification: Option<&'static str>,
    /// A line for the messages about something that went wrong, which the
    /// user should be shown.
    pub problem: Option<String>,
}

/// A finished outage that lasted long enough to be notified.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Outage {
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
}

/// The most finished outages kept for display; the timeouts log has them all.
const MAX_OUTAGES: usize = 500;

/// What happened to the probes sent in some span of time.
#[derive(Debug, PartialEq, Clone, Copy, Default)]
pub struct RangeStats {
    pub replies: u32,
    pub timeouts: u32,
    /// Fastest and slowest reply; meaningless when `replies` is zero.
    pub min: u16,
    pub max: u16,
    pub total: u64,
}

impl RangeStats {
    pub fn average(&self) -> Option<f32> {
        if self.replies == 0 {
            None
        } else {
            Some(self.total as f32 / self.replies as f32)
        }
    }

    /// For example `2.3% lost`. A loss too small to show at one decimal is
    /// `<0.1% lost`, so that only no loss at all reads as `0% lost`.
    pub fn loss_text(&self) -> String {
        let probes = self.replies as u64 + self.timeouts as u64;
        if self.timeouts == 0 || probes == 0 {
            return "0% lost".to_string();
        }
        let percent = self.timeouts as f64 * 100.0 / probes as f64;
        if percent < 0.05 {
            "<0.1% lost".to_string()
        } else if self.timeouts as u64 == probes {
            "100% lost".to_string()
        } else {
            format!("{:.1}% lost", percent.min(99.9))
        }
    }
}

/// The status line. `offline_seconds` is how long a notified outage has
/// lasted so far; `stats` describes the time range on show.
///
/// The state is always in the words, never only in a colour: `Offline 14 s`,
/// `Connecting` before the first reply, otherwise the latest reply with the
/// range's fastest, slowest and average, as `12 ms (range 11 to 50) average
/// 13.2`. With no reply in the range yet, the latest reply stands for all three.
pub fn status_text(
    last_reply: Option<u16>,
    offline_seconds: Option<i64>,
    stats: &RangeStats,
) -> String {
    if let Some(seconds) = offline_seconds {
        return format!("Offline {}", duration_text(seconds));
    }
    let latest = match last_reply {
        Some(latest) => latest,
        None => return "Connecting".to_string(),
    };
    match stats.average() {
        Some(average) => format!(
            "{} ms (range {} to {}) average {:.1}",
            latest, stats.min, stats.max, average
        ),
        None => format!(
            "{} ms (range {} to {}) average {:.1}",
            latest, latest, latest, latest as f32
        ),
    }
}

/// `14 s`, `1 m 52 s`, `2 h 5 m`.
pub fn duration_text(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds < 60 {
        format!("{} s", seconds)
    } else if seconds < 3_600 {
        format!("{} m {} s", seconds / 60, seconds % 60)
    } else {
        format!("{} h {} m", seconds / 3_600, seconds % 3_600 / 60)
    }
}

impl Outage {
    /// Whole seconds, rounded, and never shown as zero.
    pub fn seconds(&self) -> i64 {
        (((self.end - self.start).num_milliseconds() + 500) / 1_000).max(1)
    }

    /// When it began, relative to `now`: `today 3:47:31 PM`, `yesterday
    /// 10:15 PM`, or the short date and the time for anything older, each
    /// written as `times` writes them.
    pub fn start_text(&self, now: DateTime<Local>, times: &dyn TimeText) -> String {
        let (day, today) = (self.start.date_naive(), now.date_naive());
        if day == today {
            format!("today {}", times.time(&self.start, true))
        } else if Some(day) == today.pred_opt() {
            format!("yesterday {}", times.time(&self.start, false))
        } else {
            format!(
                "{} {}",
                times.date(&self.start),
                times.time(&self.start, false)
            )
        }
    }

    pub fn duration_text(&self) -> String {
        format!("offline {}", duration_text(self.seconds()))
    }
}

pub struct Engine {
    /// The latest reply of each address in `probes` and when its probe was
    /// sent.
    latest_replies: Vec<Option<(u128, u16)>>,
    /// Statistics leave out samples sent before this (see `reset_stats`).
    stats_since: u128,
    samples: VecDeque<StoredSample>,
    /// Whether `samples` is known to be in time order.
    samples_sorted: bool,
    /// Every address a stored sample refers to, by its index.
    addresses: Vec<IpAddr>,
    disconnect_notified: bool,
    /// When the earliest probe that timed out since the latest reply was
    /// sent: as a tick (see `process_sample_at`), which is what is measured
    /// from, and by the wall clock, which is what is shown and logged.
    timeout_start: Option<(u128, DateTime<Local>)>,
    /// The moment ticks are counted from.
    started: Instant,
    /// Whether, since the latest reply, there has been a moment when no
    /// address in the list was answering. Only then is there an outage.
    none_answered: bool,
    /// When the probe that brought the latest reply was sent.
    last_reply_sent: Option<u128>,
    /// What the most recent probe of each address in `probes` came to:
    /// `None` before its first result, `Some(None)` for a timeout.
    last_results: Vec<Option<Option<u16>>>,
    /// Completed outages (start, end) not yet appended to the timeouts log.
    unsaved_outages: Vec<(DateTime<Local>, DateTime<Local>)>,
    /// Notified outages that have ended, oldest first.
    outages: Vec<Outage>,
    first_outage_sequence: u64,
    started_at: DateTime<Local>,
    samples_receiver: Receiver<TimedSample>,
    samples_sender: Sender<TimedSample>,
    /// Pinger threads that could not start say so here: the address and why.
    failures_receiver: Receiver<(IpAddr, String)>,
    failures_sender: Sender<(IpAddr, String)>,
    probes: Probes,
    /// Counts sets of pinger threads; only the newest set keeps running.
    pinger_generation: Arc<AtomicU64>,
    pingers_started: bool,
    log_identifier: String,
    last_saved: DateTime<Local>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Retires the pingers, which otherwise only notice at their next send.
        self.pinger_generation.fetch_add(1, Ordering::SeqCst);
    }
}

impl Engine {
    pub fn new(host_name: &str, started: DateTime<Local>) -> Self {
        let (samples_sender, samples_receiver) = channel::<TimedSample>();
        let (failures_sender, failures_receiver) = channel();
        Self {
            latest_replies: vec![None; PROVIDERS.len()],
            stats_since: 0,
            samples: VecDeque::new(),
            samples_sorted: true,
            // The probes always have their places in the table.
            addresses: default_probes(),
            disconnect_notified: false,
            timeout_start: None,
            started: Instant::now(),
            none_answered: false,
            last_reply_sent: None,
            last_results: vec![None; PROVIDERS.len()],
            unsaved_outages: Vec::new(),
            outages: Vec::new(),
            first_outage_sequence: 0,
            started_at: started,
            samples_receiver,
            samples_sender,
            failures_receiver,
            failures_sender,
            probes: default_probes(),
            pinger_generation: Arc::new(AtomicU64::new(0)),
            pingers_started: false,
            log_identifier: format!(
                "{} {}",
                host_name,
                started.format("%Y-%m-%d %H-%M-%S-%3f %z")
            ),
            last_saved: started,
        }
    }

    /// Starts the statistics afresh from `now` (nanoseconds since the Unix
    /// epoch). Samples, the chart and the outage state are untouched.
    pub fn reset_stats(&mut self, now: u128) {
        self.stats_since = now;
    }

    /// Counts the samples sent in `from..to` (nanoseconds since the Unix
    /// epoch), leaving out any from before the last `reset_stats`. The
    /// samples must be sorted (see `sort_samples`).
    pub fn range_stats(&self, from: u128, to: u128) -> RangeStats {
        let from = from.max(self.stats_since);
        let mut stats = RangeStats {
            min: u16::MAX,
            ..Default::default()
        };
        for sample in self.counted_samples().rev() {
            let time = sample.time();
            if time < from {
                break;
            }
            if time >= to {
                continue;
            }
            match sample.reply() {
                Some(rtt) => {
                    stats.replies += 1;
                    stats.min = stats.min.min(rtt);
                    stats.max = stats.max.max(rtt);
                    stats.total += rtt as u64;
                }
                None => stats.timeouts += 1,
            }
        }
        stats
    }

    /// The most recent reply from an address that counts, in milliseconds.
    pub fn last_reply(&self) -> Option<u16> {
        self.probes
            .iter()
            .zip(self.latest_replies.iter())
            .filter(|(probe, _)| self.counts(**probe))
            .filter_map(|(_, latest)| *latest)
            .max_by_key(|(sent, _)| *sent)
            .map(|(_, rtt)| rtt)
    }

    /// When the current outage began, once it has lasted long enough to be
    /// notified. One lost probe is not an outage, and neither is one address
    /// that does not answer while another does.
    pub fn offline_since(&self) -> Option<DateTime<Local>> {
        if self.disconnect_notified {
            self.timeout_start.map(|(_, start)| start)
        } else {
            None
        }
    }

    /// Notified outages that have ended, oldest first.
    pub fn outages(&self) -> &[Outage] {
        &self.outages
    }

    pub fn first_outage_sequence(&self) -> u64 {
        self.first_outage_sequence
    }

    pub fn started_at(&self) -> DateTime<Local> {
        self.started_at
    }

    /// Every stored sample, whether it counts or not.
    #[cfg(test)]
    pub fn samples(&self) -> &VecDeque<StoredSample> {
        &self.samples
    }

    /// The stored samples from addresses that count (see `counts`), in the
    /// order they are stored. These are what the chart and the statistics
    /// are made from; the samples log has them all.
    pub fn counted_samples(&self) -> impl DoubleEndedIterator<Item = &StoredSample> + '_ {
        let counted: Vec<bool> = self
            .addresses
            .iter()
            .map(|address| self.counts(*address))
            .collect();
        self.samples
            .iter()
            .filter(move |sample| counted[sample.address as usize])
    }

    /// Puts the samples in time order. They mostly arrive that way; only a
    /// probe that timed out is reported after later ones.
    pub fn sort_samples(&mut self) {
        if !self.samples_sorted {
            self.samples
                .make_contiguous()
                .sort_by_key(StoredSample::time);
            self.samples_sorted = true;
        }
    }

    /// The table index of `address`, adding it if it is new: an address that
    /// is removed and added again keeps its place. When the table is full,
    /// the places of addresses that are neither probed nor in any stored
    /// sample are given up; if every one is still in use there is `None`.
    fn address_index(&mut self, address: IpAddr) -> Option<u8> {
        if let Some(index) = self.addresses.iter().position(|known| *known == address) {
            return Some(index as u8);
        }
        if self.addresses.len() >= MAX_ADDRESSES {
            self.drop_unused_addresses();
            if self.addresses.len() >= MAX_ADDRESSES {
                return None;
            }
        }
        self.addresses.push(address);
        Some((self.addresses.len() - 1) as u8)
    }

    fn drop_unused_addresses(&mut self) {
        let mut used = [false; MAX_ADDRESSES];
        for sample in &self.samples {
            used[sample.address as usize] = true;
        }
        for (index, address) in self.addresses.iter().enumerate() {
            if self.probes.contains(address) {
                used[index] = true;
            }
        }
        let mut moved_to = [0u8; MAX_ADDRESSES];
        let mut kept = Vec::new();
        for (index, address) in self.addresses.iter().enumerate() {
            if used[index] {
                moved_to[index] = kept.len() as u8;
                kept.push(*address);
            }
        }
        for sample in self.samples.iter_mut() {
            sample.address = moved_to[sample.address as usize];
        }
        self.addresses = kept;
    }

    /// A sender for feeding samples to [`Engine::poll`] from another thread.
    #[cfg(test)]
    pub fn sender(&self) -> Sender<TimedSample> {
        self.samples_sender.clone()
    }

    /// Processes every sample waiting on the channel, oldest first, after
    /// anything the pinger threads had to report about themselves.
    pub fn poll(&mut self) -> Vec<SampleEvents> {
        let mut events = Vec::new();
        while let Ok((address, error)) = self.failures_receiver.try_recv() {
            events.push(self.pinger_failed(address, &error));
        }
        while let Ok((sample, sent)) = self.samples_receiver.try_recv() {
            let tick = self.tick(sent);
            events.push(self.process_sample_at(sample, tick));
        }
        events
    }

    /// A pinger thread could not start probing `address`. The user is told
    /// once, and the address shows as not replying: its probes, which go on
    /// being reported as timeouts, would say the same a moment later.
    fn pinger_failed(&mut self, address: IpAddr, error: &str) -> SampleEvents {
        if let Some(slot) = self.probes.iter().position(|probe| *probe == address) {
            self.last_results[slot] = Some(None);
        }
        SampleEvents {
            problem: Some(format!("Could not start probing {}: {}", address, error)),
            ..Default::default()
        }
    }

    fn record_observation(&mut self, sample: Sample) {
        let (address, time, reply) = sample;
        // Every address in the list was given its place in the table when it
        // was added (see `set_probes`), so this can only turn away a late
        // result for an address that has since been removed, and only when
        // 256 others have samples from the last day.
        let address = match self.address_index(address) {
            Some(address) => address,
            None => return,
        };
        let stored = StoredSample::new(time, reply, address);
        if matches!(self.samples.back(), Some(newest) if newest.time() > stored.time()) {
            self.samples_sorted = false;
        }
        if self.samples.len() == self.samples.capacity() {
            self.samples.reserve_exact(buffer_slack(self.samples.len()));
        }
        self.samples.push_back(stored);
        // The buffer is only sorted when it is drawn or exported, so the front
        // can be slightly out of order; anything that old goes on a later pass.
        let cutoff = time.saturating_sub(RETENTION_NANOS);
        while matches!(self.samples.front(), Some(oldest) if oldest.time() < cutoff) {
            self.samples.pop_front();
        }
        // After a long gap most of the buffer goes at once; give the room back.
        let slack = buffer_slack(self.samples.len());
        if self.samples.capacity() > self.samples.len() + 2 * slack {
            self.samples.shrink_to(self.samples.len() + slack);
        }
    }

    /// Whether `address` counts: toward outages, the latest reply, the
    /// range, the average, the loss and the chart. Internet addresses always
    /// do. Local ones (see `is_local`) do only while the list has nothing
    /// else; they are probed and logged all the same.
    ///
    /// This is the one place that decides, so that the status line, the
    /// chart and the outages cannot disagree. It goes by the list as it is
    /// now: samples already stored from a local address stop counting when
    /// the first internet address is added, and count again when the last
    /// one is removed.
    pub fn counts(&self, address: IpAddr) -> bool {
        !is_local(address) || self.probes.iter().all(|probe| is_local(*probe))
    }

    /// Whether none of the addresses that decide is answering: every one
    /// that has a result timed out on its most recent probe, and at least
    /// one has a result.
    fn none_answering(&self) -> bool {
        let mut results = self
            .probes
            .iter()
            .zip(self.last_results.iter())
            .filter(|(probe, _)| self.counts(**probe))
            .filter_map(|(_, result)| *result);
        match results.next() {
            Some(first) => first.is_none() && results.all(|reply| reply.is_none()),
            None => false,
        }
    }

    /// Records one sample and advances the outage state machine.
    ///
    /// The connection is out while no internet address in the list is
    /// answering. One address that fails while another replies only counts
    /// as loss. Local addresses (see `is_local`) are probed and counted like
    /// any other but neither start, end nor prevent an outage, unless the
    /// list has nothing else.
    ///
    /// An outage starts when the earliest probe that timed out since the
    /// latest reply was sent, and ends when the probe that brings the next
    /// reply, from any address, was sent. It exists once every address has
    /// failed in that run. A tray notification is raised once per outage, on
    /// the first timeout after that sent more than a second after the start.
    /// Every outage goes to the timeouts log when it ends, however short;
    /// only one that was notified is reported in the messages and listed.
    ///
    /// The sample's own time is the wall clock's, which is what the logs and
    /// the chart show. `tick` is when the same probe was sent by a clock
    /// that only runs forwards (nanoseconds since the engine started), and
    /// is what an outage's length and the one-second threshold are measured
    /// with: setting the system clock during an outage changes neither. An
    /// outage's end is written as its start plus its length.
    fn process_sample_at(&mut self, sample: Sample, tick: u128) -> SampleEvents {
        self.record_observation(sample);
        let (address, timestamp, reply) = sample;
        let mut events = SampleEvents::default();
        // A probe that was on its way when its address was removed says
        // nothing about the addresses there are now.
        let slot = match self.probes.iter().position(|probe| *probe == address) {
            Some(slot) => slot,
            None => return events,
        };
        self.last_results[slot] = Some(reply);
        if let Some(rtt) = reply
            && self.latest_replies[slot].is_none_or(|(at, _)| tick >= at)
        {
            self.latest_replies[slot] = Some((tick, rtt));
        }
        if !self.counts(address) {
            return events;
        }
        if reply.is_some() {
            self.last_reply_sent = Some(self.last_reply_sent.map_or(tick, |at| at.max(tick)));
            let start = self.timeout_start.take();
            let notified = std::mem::replace(&mut self.disconnect_notified, false);
            if let (Some((start_tick, start)), true) =
                (start, std::mem::replace(&mut self.none_answered, false))
            {
                let length = outage_length(start_tick, tick);
                // Never before the start, whatever the wall clock did.
                let end = start.checked_add_signed(length).unwrap_or(start);
                if notified {
                    events.log = Some(format!(
                        "was disconnected for {} seconds",
                        length.num_milliseconds() as f32 / 1_000.0
                    ));
                    if self.outages.len() >= MAX_OUTAGES {
                        self.outages.remove(0);
                        self.first_outage_sequence += 1;
                    }
                    self.outages.push(Outage { start, end });
                }
                self.unsaved_outages.push((start, end));
            }
        } else {
            // A timeout is reported seconds after its probe was sent, so it
            // can arrive after a reply to a later probe. It is then not part
            // of a run without replies.
            if self
                .last_reply_sent
                .is_none_or(|reply_sent| tick > reply_sent)
            {
                let earliest = self
                    .timeout_start
                    .is_none_or(|(start_tick, _)| tick < start_tick);
                if earliest {
                    self.timeout_start = Some((tick, utils::timestamp_to_datetime(timestamp)));
                }
            }
            if let Some((start_tick, _)) = self.timeout_start {
                if self.none_answering() {
                    self.none_answered = true;
                }
                if self.none_answered
                    && !self.disconnect_notified
                    && tick > start_tick + MIN_TIMEOUT_INTERVAL_NANOS
                {
                    events.notification = Some(DISCONNECTED);
                    self.disconnect_notified = true;
                }
            }
        }
        events
    }

    /// As `process_sample_at`, with the sample's own time for the tick: for
    /// tests, whose clocks never jump unless they say so.
    #[cfg(test)]
    pub fn process_sample(&mut self, sample: Sample) -> SampleEvents {
        self.process_sample_at(sample, sample.1)
    }

    /// `at` as nanoseconds since the engine started.
    fn tick(&self, at: Instant) -> u128 {
        at.saturating_duration_since(self.started).as_nanos()
    }

    /// How long the current outage has lasted at `now`, in whole seconds,
    /// once it has been notified (see `offline_since`). Measured with the
    /// clock that only runs forwards.
    pub fn offline_seconds(&self, now: Instant) -> Option<i64> {
        self.offline_seconds_at(self.tick(now))
    }

    fn offline_seconds_at(&self, tick: u128) -> Option<i64> {
        match self.timeout_start {
            Some((start_tick, _)) if self.disconnect_notified => {
                Some(outage_length(start_tick, tick).num_seconds())
            }
            _ => None,
        }
    }

    /// The addresses being probed, each with what its most recent probe came
    /// to: `None` before its first result, `Some(None)` for a timeout.
    pub fn probe_states(&self) -> Vec<(IpAddr, Option<Option<u16>>)> {
        self.probes
            .iter()
            .copied()
            .zip(self.last_results.iter().copied())
            .collect()
    }

    pub fn samples_log_name(&self) -> String {
        format!("{} samples.log", self.log_identifier)
    }

    pub fn timeouts_log_name(&self) -> String {
        format!("contrac {} timeouts.log", self.log_identifier)
    }

    /// Writes every sample, oldest first, one per line.
    pub fn write_samples<W: Write>(&mut self, writer: &mut W) -> std::io::Result<()> {
        self.sort_samples();
        for sample in &self.samples {
            let address = self.addresses[sample.address as usize];
            let date_time = utils::timestamp_to_datetime(sample.time());
            let result = if let Some(rtt) = sample.reply() {
                rtt.to_string()
            } else {
                String::from("timeout")
            };
            let message = format!("{}, {}, {}\r\n", log_time(&date_time), result, address);
            writer.write_all(message.as_bytes())?;
        }
        Ok(())
    }

    /// Writes the samples log into `directory` and returns its path.
    pub fn export_samples(&mut self, directory: &Path) -> Result<PathBuf> {
        let path = directory.join(self.samples_log_name());
        let mut file = File::create(&path).context("file create failed")?;
        self.write_samples(&mut file).context("write failed")?;
        file.sync_all().context("file sync failed")?;
        Ok(path)
    }

    /// Writes one line per completed outage that has not been saved yet:
    /// start, end, seconds offline. An outage still in progress is omitted.
    pub fn write_timeouts<W: Write>(&self, writer: &mut W) -> Result<()> {
        let mut lines = String::new();
        for (start, end) in &self.unsaved_outages {
            let offline_duration = (*end - *start).num_milliseconds() as f32 / 1_000.0;
            lines.push_str(&format!(
                "{}, {}, {}\r\n",
                log_time(start),
                log_time(end),
                offline_duration
            ));
        }
        // One write, so a failure cannot leave half the lines behind to be
        // written again on the next attempt.
        writer.write_all(lines.as_bytes()).context("write failed")
    }

    pub fn autosave_due(&self, now: DateTime<Local>) -> bool {
        (self.last_saved + Duration::minutes(AUTO_SAVE_MINS)) < now
    }

    /// Restarts the auto-save clock without saving: for a save that could
    /// not even be tried, so that it is tried again at the next interval
    /// and not on every tick.
    pub fn defer_autosave(&mut self, now: DateTime<Local>) {
        self.last_saved = now;
    }

    /// Appends the outages completed since the last successful save to the
    /// timeouts log in `directory`, creating the file if needed. The sample
    /// buffer is bounded, so the file is the only complete outage history.
    ///
    /// The auto-save clock restarts either way: after a failure the unsaved
    /// outages are kept and tried again at the next interval, not every tick.
    pub fn save_timeouts_log(&mut self, directory: &Path, now: DateTime<Local>) -> Result<()> {
        self.last_saved = now;
        let path = directory.join(self.timeouts_log_name());
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("unable to open '{}'", path.display()))?;
        self.write_timeouts(&mut file)?;
        self.unsaved_outages.clear();
        Ok(())
    }

    /// The addresses being probed.
    pub fn probes(&self) -> &[IpAddr] {
        &self.probes
    }

    /// Probes `probes` (one to `MAX_PROBES` different addresses) from now
    /// on. The pingers already running stop at their next step and a new set
    /// starts; the samples collected so far stay, and so does what is known
    /// about the addresses that are in both lists.
    ///
    /// Refused, with nothing changed, if a new address cannot be given a
    /// place in the table the stored samples refer to.
    pub fn set_probes(&mut self, probes: Probes) -> Result<(), AddressError> {
        if probes.is_empty() || probes.len() > MAX_PROBES {
            return Err(AddressError::ListFull);
        }
        if probes == self.probes {
            return Ok(());
        }
        // Both lists keep their places in the table while the new one is
        // given its own, so a refusal leaves everything as it was.
        let previous = self.probes.clone();
        for address in &probes {
            if !self.probes.contains(address) {
                self.probes.push(*address);
            }
        }
        let placed = probes
            .iter()
            .all(|address| self.address_index(*address).is_some());
        if !placed {
            self.probes = previous;
            return Err(AddressError::TooManyToday);
        }
        let results = probes
            .iter()
            .map(|address| {
                previous
                    .iter()
                    .position(|old| old == address)
                    .and_then(|slot| self.last_results[slot])
            })
            .collect();
        let replies = probes
            .iter()
            .map(|address| {
                previous
                    .iter()
                    .position(|old| old == address)
                    .and_then(|slot| self.latest_replies[slot])
            })
            .collect();
        let all_local = |list: &[IpAddr]| list.iter().all(|address| is_local(*address));
        if all_local(&previous) != all_local(&probes) {
            // Different addresses decide now. What the others had seen of an
            // outage does not carry over: it is neither reported nor ended.
            self.timeout_start = None;
            self.none_answered = false;
            self.disconnect_notified = false;
        }
        self.probes = probes;
        self.last_results = results;
        self.latest_replies = replies;
        if self.pingers_started {
            self.spawn_pingers();
        }
        Ok(())
    }

    /// Adds what was typed to the end of the list, if it is an address that
    /// can be added.
    pub fn add_probe(&mut self, text: &str) -> Result<IpAddr, AddressError> {
        let address = validate_address(text, &self.probes)?;
        let mut probes = self.probes.clone();
        probes.push(address);
        self.set_probes(probes).map(|()| address)
    }

    /// Takes the address at `slot` off the list. The last one stays.
    pub fn remove_probe(&mut self, slot: usize) -> bool {
        if self.probes.len() <= 1 || slot >= self.probes.len() {
            return false;
        }
        let mut probes = self.probes.clone();
        probes.remove(slot);
        self.set_probes(probes).is_ok()
    }

    /// Starts one pinger thread per probe address, retiring any earlier set.
    /// The threads are detached: each ends when a later set replaces it or
    /// the engine is dropped.
    pub fn spawn_pingers(&mut self) {
        self.pingers_started = true;
        let generation = self.pinger_generation.fetch_add(1, Ordering::SeqCst) + 1;
        for address in self.probes.iter().copied() {
            let sender = self.samples_sender.clone();
            let failures = self.failures_sender.clone();
            let current = self.pinger_generation.clone();
            thread::spawn(move || {
                // The pinger is made on the thread that uses it. If ICMP
                // cannot be opened the user is told once, and every probe is
                // a timeout, which is what a machine with no network shows.
                let pinger = match Pinger::new() {
                    Ok(pinger) => Some(pinger),
                    Err(error) => {
                        let _ = failures.send((address, error.to_string()));
                        None
                    }
                };
                let mut buffer = Buffer::new();
                let probe = |address: IpAddr| {
                    let pinger = pinger.as_ref()?;
                    pinger.send(address, &mut buffer).ok().map(reply_millis)
                };
                run_pinger(
                    address,
                    &sender,
                    &current,
                    generation,
                    MIN_PING_TIME_MILLIS,
                    probe,
                );
            });
        }
    }
}

/// A round trip time as it is stored: whole milliseconds, with anything
/// longer than a `u16` can hold kept as the longest it can hold rather than
/// wrapping round to a short one.
fn reply_millis(rtt: u32) -> u16 {
    u16::try_from(rtt).unwrap_or(u16::MAX)
}

/// One pinger's loop: probe, report, wait, for as long as `generation` is
/// still the current one and someone is listening. A reply that arrives
/// after the pinger was retired is dropped, so a replaced address stops
/// producing samples at once.
fn run_pinger(
    address: IpAddr,
    sender: &Sender<TimedSample>,
    current: &AtomicU64,
    generation: u64,
    delay_millis: u32,
    mut probe: impl FnMut(IpAddr) -> Option<u16>,
) {
    let retired = || current.load(Ordering::SeqCst) != generation;
    while !retired() {
        // Both clocks are read together: the wall clock for the logs and
        // the chart, the other for how long things take.
        let at = Instant::now();
        // A clock set before 1970 reads as 1970.
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let reply = probe(address);
        if retired() || sender.send(((address, timestamp, reply), at)).is_err() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(delay_millis as u64));
    }
}

const NO_DOCUMENTS: &str = "the Documents folder cannot be found";

/// The user's Documents folder, where both log files are kept unless
/// another folder is chosen. Windows can fail to say where it is (a profile
/// that is not loaded, a redirected folder that is gone).
pub fn documents_dir() -> Result<PathBuf> {
    UserDirs::new()
        .and_then(|directories| directories.document_dir().map(Path::to_path_buf))
        .ok_or_else(|| anyhow!(NO_DOCUMENTS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T0: u128 = 1_700_000_000_000_000_000;
    const MILLI: u128 = 1_000_000;

    fn engine() -> Engine {
        Engine::new("host", utils::timestamp_to_datetime(T0))
    }

    fn sample(offset_millis: u128, rtt: Option<u16>) -> Sample {
        ("1.1.1.2".parse().unwrap(), T0 + offset_millis * MILLI, rtt)
    }

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "contrac-engine-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn stamp(offset_millis: u128) -> u128 {
        T0 + offset_millis * MILLI
    }

    #[test]
    fn range_stats_cover_only_the_span_asked_for() {
        let mut engine = engine();
        assert_eq!(
            engine.process_sample(sample(0, Some(10))),
            SampleEvents::default()
        );
        engine.process_sample(sample(1_000, Some(30)));
        engine.process_sample(sample(2_000, None));
        engine.process_sample(sample(3_000, Some(50)));
        assert_eq!(engine.samples().len(), 4);

        let all = engine.range_stats(0, stamp(10_000));
        assert_eq!(
            all,
            RangeStats {
                replies: 3,
                timeouts: 1,
                min: 10,
                max: 50,
                total: 90
            }
        );
        assert_eq!(all.average(), Some(30.0));
        assert_eq!(all.loss_text(), "25.0% lost");

        // The start is included and the end is not.
        let middle = engine.range_stats(stamp(1_000), stamp(3_000));
        assert_eq!(
            (middle.replies, middle.timeouts, middle.min, middle.max),
            (1, 1, 30, 30)
        );

        let nothing = engine.range_stats(stamp(5_000), stamp(10_000));
        assert_eq!((nothing.replies, nothing.timeouts), (0, 0));
        assert_eq!(nothing.average(), None);
        assert_eq!(nothing.loss_text(), "0% lost");
    }

    #[test]
    fn reset_restarts_the_statistics_and_keeps_samples_and_outage_state() {
        let mut engine = engine();
        engine.process_sample(sample(0, Some(10)));
        engine.process_sample(sample(1_000, None));
        engine.process_sample(sample(2_500, None));
        assert!(engine.offline_since().is_some());

        engine.reset_stats(stamp(3_000));
        assert_eq!(engine.samples().len(), 3);
        assert!(engine.offline_since().is_some());
        assert_eq!(engine.last_reply(), Some(10));
        let after = engine.range_stats(0, stamp(60_000));
        assert_eq!((after.replies, after.timeouts), (0, 0));

        // Later samples count, whatever span is asked for; earlier ones do not.
        let recovered = engine.process_sample(sample(4_000, Some(50)));
        assert_eq!(
            recovered.log.as_deref(),
            Some("was disconnected for 3 seconds")
        );
        let after = engine.range_stats(0, stamp(60_000));
        assert_eq!(
            (after.replies, after.timeouts, after.min, after.max),
            (1, 0, 50, 50)
        );
        assert_eq!(engine.outages().len(), 1);
    }

    #[test]
    fn loss_reads_as_zero_only_when_nothing_was_lost() {
        let stats = |replies, timeouts| RangeStats {
            replies,
            timeouts,
            ..Default::default()
        };
        assert_eq!(stats(0, 0).loss_text(), "0% lost");
        assert_eq!(stats(100, 0).loss_text(), "0% lost");
        assert_eq!(stats(977, 23).loss_text(), "2.3% lost");
        assert_eq!(stats(1, 1).loss_text(), "50.0% lost");
        assert_eq!(stats(0, 7).loss_text(), "100% lost");
        assert_eq!(stats(345_600, 1).loss_text(), "<0.1% lost");
        assert_eq!(stats(1, 99_999).loss_text(), "99.9% lost");
    }

    #[test]
    fn the_status_line_names_the_state_in_words() {
        let none = RangeStats::default();
        let stats = RangeStats {
            replies: 4,
            timeouts: 1,
            min: 11,
            max: 50,
            total: 53,
        };
        assert_eq!(status_text(None, None, &none), "Connecting");
        // Probes are being lost but no reply has ever arrived.
        assert_eq!(
            status_text(
                None,
                None,
                &RangeStats {
                    timeouts: 2,
                    ..none
                }
            ),
            "Connecting"
        );
        assert_eq!(
            status_text(Some(12), None, &stats),
            "12 ms (range 11 to 50) average 13.2"
        );
        // Nothing in the range yet, as just after a reset.
        assert_eq!(
            status_text(Some(12), None, &none),
            "12 ms (range 12 to 12) average 12.0"
        );
        assert_eq!(status_text(Some(12), Some(14), &stats), "Offline 14 s");
        assert_eq!(status_text(None, Some(0), &none), "Offline 0 s");
        assert_eq!(status_text(Some(12), Some(112), &stats), "Offline 1 m 52 s");
    }

    #[test]
    fn durations_use_the_two_largest_units() {
        assert_eq!(duration_text(0), "0 s");
        assert_eq!(duration_text(14), "14 s");
        assert_eq!(duration_text(59), "59 s");
        assert_eq!(duration_text(60), "1 m 0 s");
        assert_eq!(duration_text(112), "1 m 52 s");
        assert_eq!(duration_text(3_600), "1 h 0 m");
        assert_eq!(duration_text(7_500), "2 h 5 m");
        assert_eq!(duration_text(-3), "0 s");
    }

    #[test]
    fn outage_rows_say_when_relative_to_today() {
        use crate::chart_model::PlainTimes;
        use chrono::TimeZone;
        let now = Local.with_ymd_and_hms(2026, 12, 9, 16, 0, 0).unwrap();
        let outage = |day: u32, hour: u32, minute: u32, second: u32, millis: i64| {
            let start = Local
                .with_ymd_and_hms(2026, 12, day, hour, minute, second)
                .unwrap();
            Outage {
                start,
                end: start + Duration::milliseconds(millis),
            }
        };
        let today = outage(9, 15, 47, 31, 14_200);
        assert_eq!(today.start_text(now, &PlainTimes), "today 15:47:31");
        assert_eq!(today.duration_text(), "offline 14 s");
        let yesterday = outage(8, 22, 15, 9, 112_000);
        assert_eq!(yesterday.start_text(now, &PlainTimes), "yesterday 22:15");
        assert_eq!(yesterday.duration_text(), "offline 1 m 52 s");
        let older = outage(1, 8, 3, 0, 1_600);
        assert_eq!(older.start_text(now, &PlainTimes), "2026-12-01 08:03");
        assert_eq!(older.duration_text(), "offline 2 s");
        // Rounds to the nearest second but never to nothing.
        assert_eq!(outage(9, 1, 0, 0, 1_100).seconds(), 1);
        assert_eq!(outage(9, 1, 0, 0, 400).seconds(), 1);
        // Just after midnight, last night is "yesterday".
        let midnight = Local.with_ymd_and_hms(2026, 12, 9, 0, 0, 5).unwrap();
        assert_eq!(
            outage(8, 23, 59, 50, 3_000).start_text(midnight, &PlainTimes),
            "yesterday 23:59"
        );
    }

    #[test]
    fn long_outage_notifies_once_and_is_logged_and_listed_when_it_ends() {
        let mut engine = engine();
        let first = engine.process_sample(sample(0, None));
        assert_eq!(first.notification, None);
        assert_eq!(engine.offline_since(), None);
        // Exactly one second after the outage began is not yet "more than" a second.
        assert_eq!(
            engine.process_sample(sample(1_000, None)).notification,
            None
        );
        assert_eq!(
            engine.process_sample(sample(1_500, None)).notification,
            Some("Disconnected")
        );
        assert_eq!(
            engine.offline_since(),
            Some(utils::timestamp_to_datetime(T0))
        );
        assert_eq!(
            engine.process_sample(sample(2_000, None)).notification,
            None
        );
        assert!(engine.outages().is_empty());

        let recovered = engine.process_sample(sample(2_500, Some(20)));
        assert_eq!(
            recovered.log.as_deref(),
            Some("was disconnected for 2.5 seconds")
        );
        assert_eq!(recovered.notification, None);
        assert_eq!(engine.offline_since(), None);
        assert_eq!(
            engine.outages(),
            [Outage {
                start: utils::timestamp_to_datetime(T0),
                end: utils::timestamp_to_datetime(stamp(2_500)),
            }]
        );
        assert_eq!(engine.last_reply(), Some(20));

        // The next outage starts from a clean state.
        assert_eq!(engine.process_sample(sample(3_000, Some(20))).log, None);
        assert_eq!(
            engine.process_sample(sample(4_000, None)).notification,
            None
        );
        assert_eq!(
            engine.process_sample(sample(5_500, None)).notification,
            Some("Disconnected")
        );
        assert_eq!(engine.outages().len(), 1);
    }

    #[test]
    fn short_outage_is_silent_and_not_listed() {
        let mut engine = engine();
        assert_eq!(engine.process_sample(sample(0, None)).notification, None);
        assert_eq!(engine.process_sample(sample(500, None)).notification, None);
        assert_eq!(engine.last_reply(), None);
        let recovered = engine.process_sample(sample(900, Some(15)));
        assert_eq!(recovered.log, None);
        assert!(engine.outages().is_empty());
        assert_eq!(engine.last_reply(), Some(15));
        // A lost probe keeps the last reply on show.
        engine.process_sample(sample(1_200, None));
        assert_eq!(engine.last_reply(), Some(15));
    }

    #[test]
    fn only_the_newest_outages_are_kept_for_display() {
        let mut engine = engine();
        for index in 0..(MAX_OUTAGES as u128 + 3) {
            let base = index * 10_000;
            engine.process_sample(sample(base, None));
            engine.process_sample(sample(base + 2_000, None));
            engine.process_sample(sample(base + 3_000, Some(10)));
        }
        assert_eq!(engine.outages().len(), MAX_OUTAGES);
        assert_eq!(engine.first_outage_sequence(), 3);
        assert_eq!(
            engine.outages()[0].start,
            utils::timestamp_to_datetime(stamp(30_000))
        );
    }

    #[test]
    fn poll_drains_the_channel_in_arrival_order() {
        let mut engine = engine();
        let sender = engine.sender();
        sender.send((sample(0, Some(10)), Instant::now())).unwrap();
        sender.send((sample(1_000, None), Instant::now())).unwrap();
        let events = engine.poll();
        assert_eq!(events.len(), 2);
        assert!(engine.poll().is_empty());
        assert_eq!(engine.samples().len(), 2);
        let stats = engine.range_stats(0, stamp(5_000));
        assert_eq!((stats.replies, stats.timeouts), (1, 1));
    }

    #[test]
    fn samples_are_written_oldest_first_with_timeouts_named() {
        let mut engine = engine();
        engine.process_sample(sample(2_000, Some(30)));
        engine.process_sample(sample(0, Some(10)));
        engine.process_sample(sample(1_000, None));
        let mut out = Vec::new();
        engine.write_samples(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let expected = format!(
            "{}, 10, 1.1.1.2\r\n{}, timeout, 1.1.1.2\r\n{}, 30, 1.1.1.2\r\n",
            log_time(&utils::timestamp_to_datetime(T0)),
            log_time(&utils::timestamp_to_datetime(T0 + 1_000 * MILLI)),
            log_time(&utils::timestamp_to_datetime(T0 + 2_000 * MILLI)),
        );
        assert_eq!(text, expected);
    }

    #[test]
    fn timeouts_log_lists_completed_outages_only() {
        let mut engine = engine();
        for (offset, rtt) in [
            (0, Some(10)),
            (1_000, None),
            (2_000, None),
            (3_500, Some(10)),
            (4_000, Some(10)),
            (5_000, None),
            (5_250, Some(10)),
            (6_000, None),
        ] {
            engine.process_sample(sample(offset, rtt));
        }
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        let expected = format!(
            "{}, {}, 2.5\r\n{}, {}, 0.25\r\n",
            log_time(&utils::timestamp_to_datetime(T0 + 1_000 * MILLI)),
            log_time(&utils::timestamp_to_datetime(T0 + 3_500 * MILLI)),
            log_time(&utils::timestamp_to_datetime(T0 + 5_000 * MILLI)),
            log_time(&utils::timestamp_to_datetime(T0 + 5_250 * MILLI)),
        );
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }

    #[test]
    fn log_names_carry_host_and_start_time() {
        let started = utils::timestamp_to_datetime(T0);
        let engine = Engine::new("host", started);
        assert_eq!(engine.started_at(), started);
        let identifier = format!("host {}", started.format("%Y-%m-%d %H-%M-%S-%3f %z"));
        assert_eq!(
            engine.samples_log_name(),
            format!("{} samples.log", identifier)
        );
        assert_eq!(
            engine.timeouts_log_name(),
            format!("contrac {} timeouts.log", identifier)
        );
    }

    #[test]
    fn auto_save_is_due_after_five_minutes_and_waits_again_after_any_attempt() {
        let started = utils::timestamp_to_datetime(T0);
        let mut engine = Engine::new("host", started);
        assert!(!engine.autosave_due(started + Duration::minutes(5)));
        let later = started + Duration::minutes(5) + Duration::milliseconds(1);
        assert!(engine.autosave_due(later));

        engine.process_sample(sample(0, None));
        engine.process_sample(sample(2_000, Some(10)));

        // A failed save is not retried every tick, and loses nothing.
        let missing = temp_dir().join("missing");
        assert!(engine.save_timeouts_log(&missing, later).is_err());
        assert!(!engine.autosave_due(later));
        assert!(engine.autosave_due(later + Duration::minutes(5) + Duration::milliseconds(1)));

        let dir = temp_dir();
        engine.save_timeouts_log(&dir, later).unwrap();
        let saved = std::fs::read_to_string(dir.join(engine.timeouts_log_name())).unwrap();
        assert!(saved.ends_with(", 2\r\n"));
        assert_eq!(saved.lines().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn timeouts_log_is_appended_to_and_never_repeats_an_outage() {
        let mut engine = engine();
        let now = utils::timestamp_to_datetime(T0);
        let dir = temp_dir();
        let path = dir.join(engine.timeouts_log_name());

        // The file exists after the first save even with nothing to report.
        engine.save_timeouts_log(&dir, now).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");

        engine.process_sample(sample(0, None));
        engine.process_sample(sample(1_500, Some(10)));
        engine.save_timeouts_log(&dir, now).unwrap();
        engine.save_timeouts_log(&dir, now).unwrap();
        engine.process_sample(sample(2_000, None));
        engine.process_sample(sample(2_250, Some(10)));
        // An outage still in progress is left for a later save.
        engine.process_sample(sample(3_000, None));
        engine.save_timeouts_log(&dir, now).unwrap();

        let expected = format!(
            "{}, {}, 1.5\r\n{}, {}, 0.25\r\n",
            log_time(&utils::timestamp_to_datetime(T0)),
            log_time(&utils::timestamp_to_datetime(T0 + 1_500 * MILLI)),
            log_time(&utils::timestamp_to_datetime(T0 + 2_000 * MILLI)),
            log_time(&utils::timestamp_to_datetime(T0 + 2_250 * MILLI)),
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn samples_older_than_the_retention_window_are_dropped() {
        const HOUR: u128 = 60 * 60 * 1_000;
        let mut engine = engine();
        engine.process_sample(sample(0, Some(10)));
        engine.process_sample(sample(1_000, None));
        engine.process_sample(sample(HOUR, Some(20)));
        // Exactly at the limit is kept.
        engine.process_sample(sample(RETENTION_HOURS * HOUR, Some(30)));
        assert_eq!(engine.samples().len(), 4);
        engine.process_sample(sample(RETENTION_HOURS * HOUR + 1_000, Some(40)));
        assert_eq!(engine.samples().len(), 4);
        engine.process_sample(sample((RETENTION_HOURS + 1) * HOUR + 1, Some(50)));
        let kept: Vec<Option<u16>> = engine.samples().iter().map(|s| s.reply()).collect();
        assert_eq!(kept, [Some(30), Some(40), Some(50)]);
        // Statistics can only describe what is still in the buffer.
        let stats = engine.range_stats(0, u128::MAX);
        assert_eq!(
            (stats.replies, stats.timeouts, stats.min, stats.max),
            (3, 0, 30, 50)
        );
        // The outage that left the buffer is still waiting to be saved.
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 1);
    }

    #[test]
    fn export_writes_the_samples_log_into_the_directory() {
        let mut engine = engine();
        engine.process_sample(sample(0, Some(10)));
        let dir = temp_dir();
        let path = engine.export_samples(&dir).unwrap();
        assert_eq!(path, dir.join(engine.samples_log_name()));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .ends_with(", 10, 1.1.1.2\r\n")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_defaults_are_four_different_internet_addresses_a_new_engine_probes() {
        let defaults = default_probes();
        assert_eq!(defaults.len(), 4);
        for (index, address) in defaults.iter().enumerate() {
            assert!(!is_local(*address), "{}", address);
            assert!(
                !defaults[..index].contains(address),
                "{} is there twice",
                address
            );
        }
        // They are a list that could have been saved, and what a new engine
        // probes; with no local address among them every one counts.
        let saved: Vec<String> = defaults.iter().map(|address| address.to_string()).collect();
        assert_eq!(parse_probes(&saved), Some(defaults.clone()));
        let engine = engine();
        assert_eq!(engine.probes(), defaults);
        assert!(defaults.iter().all(|address| engine.counts(*address)));
        // Each is probed about once a second.
        assert_eq!(MIN_PING_TIME_MILLIS, 1010);
    }

    #[test]
    fn a_pinger_that_cannot_start_says_so_once_and_its_address_shows_no_reply() {
        let mut engine = engine();
        let probes = default_probes();
        engine
            .failures_sender
            .send((probes[1], "access denied".to_string()))
            .unwrap();
        engine
            .sender()
            .send(((probes[0], T0, Some(9)), Instant::now()))
            .unwrap();
        let events = engine.poll();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            SampleEvents {
                problem: Some("Could not start probing 8.8.8.8: access denied".to_string()),
                ..Default::default()
            }
        );
        assert_eq!(events[1], SampleEvents::default());
        assert_eq!(engine.probe_states()[1], (probes[1], Some(None)));
        // Nothing more is said on later polls, and one address that cannot
        // be probed is not an outage.
        assert!(engine.poll().is_empty());
        assert_eq!(engine.offline_since(), None);
        // An address that has since been removed is still reported.
        let gone: IpAddr = "192.0.2.9".parse().unwrap();
        engine
            .failures_sender
            .send((gone, "no".to_string()))
            .unwrap();
        assert!(
            engine.poll()[0]
                .problem
                .as_deref()
                .unwrap()
                .contains("192.0.2.9")
        );
        assert_eq!(engine.probe_states().len(), 4);
    }

    #[test]
    fn without_a_documents_folder_only_a_chosen_folder_is_saved_to() {
        let chosen = Path::new("chosen");
        let (result, message) = save_with_fallback(Some(chosen), None, |dir| Ok(dir.to_path_buf()));
        assert_eq!((result.unwrap(), message), (chosen.to_path_buf(), None));
        let (result, message) = save_with_fallback(Some(chosen), None, |_| -> Result<u8> {
            Err(anyhow::anyhow!("full"))
        });
        assert_eq!(
            (result.unwrap_err().to_string(), message),
            ("full".to_string(), None)
        );
        let mut tried = 0;
        let (result, message) = save_with_fallback(None, None, |_| {
            tried += 1;
            Ok(())
        });
        assert_eq!(
            result.unwrap_err().to_string(),
            "the Documents folder cannot be found"
        );
        assert_eq!((message, tried), (None, 0));
    }

    #[test]
    fn a_typed_address_must_be_an_ip_address_no_other_probe_uses() {
        let current = default_probes();
        let v4: IpAddr = "192.0.2.7".parse().unwrap();
        let v6: IpAddr = "2606:4700:4700::1111".parse().unwrap();
        assert_eq!(validate_address("192.0.2.7", &current), Ok(v4));
        assert_eq!(validate_address("  192.0.2.7 ", &current), Ok(v4));
        assert_eq!(validate_address("2606:4700:4700::1111", &current), Ok(v6));
        assert_eq!(
            validate_address("::1", &current),
            Ok("::1".parse().unwrap())
        );
        assert_eq!(
            validate_address("8.8.8.8", &current),
            Err(AddressError::Duplicate)
        );
        assert_eq!(
            validate_address(" 9.9.9.9", &current),
            Err(AddressError::Duplicate)
        );
        assert_eq!(validate_address("", &current), Err(AddressError::Empty));
        assert_eq!(validate_address("   ", &current), Err(AddressError::Empty));
        for garbage in &[
            "dns.google",
            "1.2.3",
            "8.8.8",
            "1.2.3.4.5",
            "256.1.1.1",
            "8.8.8.8/24",
            "1.1.1.1:53",
            "g::1",
        ] {
            assert_eq!(
                validate_address(garbage, &current),
                Err(AddressError::NotAnAddress)
            );
        }
        // A full list takes no more, but still says what is wrong with the text.
        let full: Probes = (1..=MAX_PROBES as u8)
            .map(|last| IpAddr::from([192, 0, 2, last]))
            .collect();
        assert_eq!(
            validate_address("192.0.2.200", &full),
            Err(AddressError::ListFull)
        );
        assert_eq!(
            validate_address("192.0.2.1", &full),
            Err(AddressError::Duplicate)
        );
        assert_eq!(
            validate_address("nonsense", &full),
            Err(AddressError::NotAnAddress)
        );

        assert_eq!(AddressError::Empty.hint(), None);
        assert_eq!(
            AddressError::NotAnAddress.hint(),
            Some("Not an address. Use a form like 8.8.8.8 or 2001:4860:4860::8888.")
        );
        assert_eq!(AddressError::Duplicate.hint(), Some("Already in the list."));
        assert!(
            AddressError::ListFull.hint().is_some() && AddressError::TooManyToday.hint().is_some()
        );
    }

    #[test]
    fn a_saved_probe_list_must_be_one_to_eight_distinct_addresses() {
        assert_eq!(
            parse_probes(&["1.1.1.2", "8.8.8.8", "208.67.222.222", "9.9.9.9"]),
            Some(default_probes())
        );
        let mixed = ["192.0.2.1", "2001:db8::1", " 192.0.2.2", "192.0.2.3"];
        assert_eq!(
            parse_probes(&mixed).unwrap()[1],
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            parse_probes(&["192.168.1.1"]),
            Some(vec!["192.168.1.1".parse().unwrap()])
        );
        let eight: Vec<String> = (1..=8).map(|last| format!("192.0.2.{}", last)).collect();
        assert_eq!(parse_probes(&eight).unwrap().len(), 8);
        let nine: Vec<String> = (1..=9).map(|last| format!("192.0.2.{}", last)).collect();
        assert_eq!(parse_probes(&nine), None);
        assert_eq!(
            parse_probes(&["1.1.1.1", "8.8.8.8", "9.9.9.9", "1.1.1.1"]),
            None
        );
        assert_eq!(parse_probes(&["1.1.1.1", "8.8.8.8", "9.9.9.9", ""]), None);
        assert_eq!(
            parse_probes(&["1.1.1.1", "8.8.8.8", "9.9.9.9", "example"]),
            None
        );
        assert_eq!(parse_probes::<&str>(&[]), None);
    }

    #[test]
    fn a_pinger_stops_when_a_newer_set_replaces_it() {
        let (sender, receiver) = channel::<TimedSample>();
        let current = Arc::new(AtomicU64::new(1));
        let address: IpAddr = "192.0.2.1".parse().unwrap();
        let handle = {
            let current = current.clone();
            thread::spawn(move || run_pinger(address, &sender, &current, 1, 1, |_| Some(7)))
        };
        // It reports for as long as its generation is the current one.
        for _ in 0..3 {
            let ((from, _time, reply), _sent) = receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            assert_eq!((from, reply), (address, Some(7)));
        }
        current.fetch_add(1, Ordering::SeqCst);
        handle.join().unwrap();
        // The thread has ended and dropped its sender: the channel drains and closes.
        while receiver.try_recv().is_ok() {}
        assert!(receiver.recv().is_err());
    }

    #[test]
    fn a_reply_that_arrives_after_the_pinger_was_retired_is_dropped() {
        let (sender, receiver) = channel::<TimedSample>();
        let current = AtomicU64::new(1);
        let address: IpAddr = "192.0.2.1".parse().unwrap();
        // The address is replaced while the probe is in flight.
        run_pinger(address, &sender, &current, 1, 0, |_| {
            current.store(2, Ordering::SeqCst);
            Some(7)
        });
        assert!(receiver.try_recv().is_err());
        // A stale pinger never probes at all.
        run_pinger(address, &sender, &current, 1, 0, |_| panic!("probed"));
    }

    #[test]
    fn a_pinger_stops_when_nobody_is_listening() {
        let (sender, receiver) = channel::<TimedSample>();
        drop(receiver);
        let mut probes = 0;
        run_pinger(
            "192.0.2.1".parse().unwrap(),
            &sender,
            &AtomicU64::new(1),
            1,
            0,
            |_| {
                probes += 1;
                None
            },
        );
        assert_eq!(probes, 1);
    }

    #[test]
    fn log_times_are_rfc_3339_with_the_offset_and_milliseconds() {
        use chrono::TimeZone;
        let west = chrono::FixedOffset::west_opt(5 * 3_600).unwrap();
        let time = west.with_ymd_and_hms(2026, 12, 9, 16, 32, 0).unwrap()
            + Duration::nanoseconds(352_621_900);
        assert_eq!(log_time(&time), "2026-12-09T16:32:00.352-05:00");
        // A whole second still has its three digits, and UTC its offset.
        let utc = chrono::Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        assert_eq!(log_time(&utc), "2026-01-02T03:04:05.000+00:00");
        let east = chrono::FixedOffset::east_opt(5 * 3_600 + 1_800).unwrap();
        assert_eq!(
            log_time(&utc.with_timezone(&east)),
            "2026-01-02T08:34:05.000+05:30"
        );

        // Both logs use it, and the rest of each line is as it always was.
        let mut engine = engine();
        engine.process_sample(sample(0, None));
        engine.process_sample(sample(1_500, Some(13)));
        let (start, end) = (
            utils::timestamp_to_datetime(T0),
            utils::timestamp_to_datetime(T0 + 1_500 * MILLI),
        );
        let mut samples = Vec::new();
        engine.write_samples(&mut samples).unwrap();
        assert_eq!(
            String::from_utf8(samples).unwrap(),
            format!(
                "{}, timeout, 1.1.1.2\r\n{}, 13, 1.1.1.2\r\n",
                start.format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
                end.format("%Y-%m-%dT%H:%M:%S%.3f%:z")
            )
        );
        let mut timeouts = Vec::new();
        engine.write_timeouts(&mut timeouts).unwrap();
        let text = String::from_utf8(timeouts).unwrap();
        assert!(
            text.ends_with(", 1.5\r\n")
                && text.contains('T')
                && !text.contains(' '.to_string().repeat(2).as_str()),
            "{}",
            text
        );
        assert_eq!(
            text.split(", ").next().unwrap().len(),
            "2026-12-09T16:32:00.352-05:00".len()
        );
    }

    #[test]
    fn a_stored_sample_is_twelve_bytes_and_keeps_what_the_log_prints() {
        assert!(std::mem::size_of::<StoredSample>() <= 12);
        // Every nanosecond of the send time survives.
        let time = T0 + 123_456_789;
        let stored = StoredSample::new(time, Some(42), 3);
        assert_eq!(
            (stored.time(), stored.reply(), stored.address),
            (time, Some(42), 3)
        );
        assert_eq!(StoredSample::new(time, None, 0).reply(), None);
        // The one value that would read as a timeout is nudged, not lost.
        assert_eq!(
            StoredSample::new(time, Some(u16::MAX), 0).reply(),
            Some(u16::MAX - 1)
        );
    }

    #[test]
    fn a_day_of_samples_fits_in_five_megabytes() {
        const BUDGET_BYTES: usize = 5 * 1024 * 1024;
        let addresses = default_probes();
        let mut engine = engine();
        // Four probes every 1.01 s for 25 hours, so the oldest hour is pruned.
        let rounds = 25 * 60 * 60 * 1_000 / MIN_PING_TIME_MILLIS as u128;
        let mut most = 0;
        for round in 0..rounds {
            for (index, address) in addresses.iter().enumerate() {
                let time = T0 + (round * MIN_PING_TIME_MILLIS as u128 + index as u128) * MILLI;
                engine.record_observation((*address, time, Some(12)));
            }
            most = most.max(engine.samples.capacity());
        }
        let day = (24 * 60 * 60 * 1_000 / MIN_PING_TIME_MILLIS as usize + 1) * addresses.len();
        assert!(engine.samples.len() >= day - 4 && engine.samples.len() <= day + 4);
        assert!(
            most * std::mem::size_of::<StoredSample>() <= BUDGET_BYTES,
            "{} samples of room",
            most
        );
        assert_eq!(engine.addresses, addresses);
    }

    #[test]
    fn the_buffer_gives_room_back_after_most_of_it_is_pruned() {
        let mut engine = engine();
        for index in 0..100_000u128 {
            engine.record_observation(sample(index * 250, Some(12)));
        }
        assert!(engine.samples.capacity() >= 100_000);
        // The machine slept for two days: everything before is now too old.
        engine.record_observation(sample(48 * 60 * 60 * 1_000, Some(12)));
        assert_eq!(engine.samples.len(), 1);
        assert!(engine.samples.capacity() <= 3 * BUFFER_SLACK_FLOOR);
    }

    #[test]
    fn samples_that_arrive_late_are_sorted_and_keep_their_addresses() {
        let mut engine = engine();
        let other: IpAddr = "2001:db8::1".parse().unwrap();
        engine.process_sample(sample(2_000, Some(20)));
        engine.process_sample((other, T0, None));
        engine.process_sample(sample(1_000, Some(10)));
        let mut out = Vec::new();
        engine.write_samples(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].ends_with(", timeout, 2001:db8::1"), "{}", lines[0]);
        assert!(lines[1].ends_with(", 10, 1.1.1.2") && lines[2].ends_with(", 20, 1.1.1.2"));
    }

    #[test]
    fn a_full_address_table_refuses_a_new_address_and_loses_no_sample() {
        let mut engine = engine();
        let address = |index: u32| IpAddr::from([10, 0, (index >> 8) as u8, index as u8]);
        // One address at a time, each probed once, all inside one day. The
        // defaults' places go to the first ones that need them.
        let mut accepted = 0u32;
        let mut refused = None;
        for index in 0..300u32 {
            match engine.set_probes(vec![address(index)]) {
                Ok(()) => {
                    engine.process_sample((address(index), T0 + index as u128 * MILLI, Some(1)));
                    accepted += 1;
                }
                Err(error) => {
                    refused = Some(error);
                    break;
                }
            }
        }
        assert_eq!(accepted as usize, MAX_ADDRESSES);
        assert_eq!(refused, Some(AddressError::TooManyToday));
        // Nothing changed: the last accepted address is still the list, and
        // every sample is still there under its own address.
        assert_eq!(engine.probes(), [address(accepted - 1)]);
        assert_eq!(engine.samples().len(), MAX_ADDRESSES);
        assert_eq!(
            engine.add_probe("192.0.2.1"),
            Err(AddressError::TooManyToday)
        );
        // One that already has a place can still come back.
        assert_eq!(engine.add_probe("10.0.0.7"), Ok(address(7)));
        let mut out = Vec::new();
        engine.write_samples(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.lines().nth(7).unwrap().ends_with(", 1, 10.0.0.7"),
            "{}",
            text
        );
        assert!(
            text.lines().last().unwrap().ends_with(", 1, 10.0.0.255"),
            "{}",
            text
        );

        // A day later the old samples are gone, and with them the shortage.
        let later = T0 + 25 * 60 * 60 * 1_000 * MILLI;
        engine.process_sample((address(7), later, Some(2)));
        assert_eq!(engine.samples().len(), 1);
        assert_eq!(
            engine.add_probe("192.0.2.1"),
            Ok("192.0.2.1".parse().unwrap())
        );
        assert_eq!(engine.addresses.len(), 3);
        let mut out = Vec::new();
        engine.write_samples(&mut out).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .ends_with(", 2, 10.0.0.7\r\n")
        );
    }

    #[test]
    fn an_address_removed_and_added_back_keeps_its_place_in_the_table() {
        let mut engine = engine();
        let google: IpAddr = "8.8.8.8".parse().unwrap();
        engine.process_sample((google, T0, Some(13)));
        assert_eq!(
            engine
                .addresses
                .iter()
                .position(|address| *address == google),
            Some(1)
        );
        assert!(engine.remove_probe(1));
        assert!(!engine.probes().contains(&google));
        assert_eq!(engine.add_probe(" 8.8.8.8 "), Ok(google));
        assert_eq!(engine.probes().last(), Some(&google));
        engine.process_sample((google, T0 + 1_000 * MILLI, Some(14)));
        assert_eq!(engine.addresses.len(), 4);
        assert!(engine.samples().iter().all(|sample| sample.address == 1));
    }

    #[test]
    fn the_list_of_probes_grows_to_eight_and_shrinks_to_one() {
        let mut engine = engine();
        engine.process_sample(sample(0, Some(10)));
        // The pingers have not been started, so none of this sends a ping.
        for last in 1..=4 {
            assert!(engine.add_probe(&format!("192.0.2.{}", last)).is_ok());
        }
        assert_eq!(engine.probes().len(), MAX_PROBES);
        assert_eq!(engine.add_probe("192.0.2.9"), Err(AddressError::ListFull));
        assert_eq!(engine.add_probe("192.0.2.1"), Err(AddressError::Duplicate));
        assert_eq!(engine.add_probe("8.8.8"), Err(AddressError::NotAnAddress));
        assert_eq!(engine.probes().len(), MAX_PROBES);
        while engine.probes().len() > 1 {
            assert!(engine.remove_probe(0));
        }
        assert_eq!(engine.probes(), ["192.0.2.4".parse::<IpAddr>().unwrap()]);
        assert!(!engine.remove_probe(0));
        assert!(!engine.remove_probe(5));
        assert_eq!(engine.set_probes(Vec::new()), Err(AddressError::ListFull));
        assert_eq!(engine.probes().len(), 1);
        assert_eq!(engine.pinger_generation.load(Ordering::SeqCst), 0);
        assert_eq!(engine.samples().len(), 1);
    }

    #[test]
    fn each_address_remembers_what_its_latest_probe_came_to() {
        let mut engine = engine();
        let probes = default_probes();
        assert!(
            engine
                .probe_states()
                .iter()
                .all(|(_, result)| result.is_none())
        );
        engine.process_sample((probes[0], T0, Some(12)));
        engine.process_sample((probes[1], T0 + MILLI, None));
        engine.process_sample((probes[0], T0 + 1_000 * MILLI, Some(14)));
        assert_eq!(
            engine.probe_states(),
            [
                (probes[0], Some(Some(14))),
                (probes[1], Some(None)),
                (probes[2], None),
                (probes[3], None)
            ]
        );
        // What is known moves with its address; a new address starts unknown,
        // and so does one that was taken off and put back.
        assert!(engine.remove_probe(0));
        let added = engine.add_probe("192.0.2.1").unwrap();
        engine.add_probe("1.1.1.2").unwrap();
        assert_eq!(
            engine.probe_states(),
            [
                (probes[1], Some(None)),
                (probes[2], None),
                (probes[3], None),
                (added, None),
                (probes[0], None)
            ]
        );
        // A result for an address that is no longer listed is kept as a
        // sample but is nobody's latest result.
        engine.remove_probe(4);
        engine.process_sample((probes[0], T0 + 2_000 * MILLI, Some(99)));
        assert_eq!(engine.samples().len(), 4);
        assert_eq!(engine.probe_states().len(), 4);
        // The latest reply is one from an address in the list, and none of
        // those has replied.
        assert_eq!(engine.last_reply(), None);
        engine.process_sample((probes[2], T0 + 3_000 * MILLI, Some(21)));
        engine.process_sample((probes[3], T0 + 2_500 * MILLI, Some(33)));
        assert_eq!(engine.last_reply(), Some(21));
    }

    /// How much later than the round's timeouts its replies are stamped, in
    /// nanoseconds, so that a timeout never counts as after a reply of its
    /// own round.
    const REPLY_LAG: u128 = 1_000;

    /// Feeds one round of probes sent at `at` milliseconds: a reply from
    /// every address in `up`, then (as it happens: a timeout takes seconds
    /// to be known) a timeout from every other address.
    fn round(engine: &mut Engine, at: u128, up: &[IpAddr]) -> Vec<SampleEvents> {
        let probes: Vec<IpAddr> = engine.probes().to_vec();
        let mut events = Vec::new();
        for (index, address) in probes
            .iter()
            .enumerate()
            .filter(|(_, address)| up.contains(address))
        {
            let sent = stamp(at) + REPLY_LAG + index as u128;
            events.push(engine.process_sample((*address, sent, Some(12))));
        }
        for (index, address) in probes
            .iter()
            .enumerate()
            .filter(|(_, address)| !up.contains(address))
        {
            events.push(engine.process_sample((*address, stamp(at) + index as u128, None)));
        }
        events
    }

    fn quiet(events: &[SampleEvents]) -> bool {
        events
            .iter()
            .all(|event| event.log.is_none() && event.notification.is_none())
    }

    #[test]
    fn one_address_of_four_failing_for_a_minute_is_loss_and_not_an_outage() {
        let mut engine = engine();
        let probes = default_probes();
        for second in 0..60 {
            let events = round(&mut engine, second * 1_010, &probes[1..]);
            assert!(quiet(&events), "{:?}", events);
            assert_eq!(engine.offline_since(), None);
        }
        assert!(engine.outages().is_empty());
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert!(out.is_empty());
        assert_eq!(engine.probe_states()[0], (probes[0], Some(None)));
        engine.sort_samples();
        assert_eq!(engine.range_stats(0, u128::MAX).loss_text(), "25.0% lost");
        assert_eq!(engine.last_reply(), Some(12));
    }

    #[test]
    fn all_four_addresses_failing_is_exactly_one_outage() {
        let mut engine = engine();
        let probes = default_probes();
        // One address has been failing all along; that is not the start.
        for second in 0..5 {
            assert!(quiet(&round(&mut engine, second * 1_010, &probes[1..])));
        }
        // Then nothing answers. The first such round is not yet an outage
        // that anyone is told about; the second, a second later, is.
        assert!(quiet(&round(&mut engine, 10_000, &[])));
        assert_eq!(engine.offline_since(), None);
        let events = round(&mut engine, 11_010, &[]);
        let notified: Vec<_> = events
            .iter()
            .filter_map(|event| event.notification)
            .collect();
        assert_eq!(notified, ["Disconnected"]);
        // It began with the earliest probe that failed after the last reply.
        let start = utils::timestamp_to_datetime(stamp(10_000));
        assert_eq!(engine.offline_since(), Some(start));
        for second in 2..20 {
            assert!(quiet(&round(&mut engine, 10_000 + second * 1_010, &[])));
        }
        // One address answers: that ends it, once.
        let events = round(&mut engine, 40_000, &probes[2..3]);
        let logs: Vec<_> = events
            .iter()
            .filter_map(|event| event.log.as_deref())
            .collect();
        assert_eq!(logs, ["was disconnected for 30 seconds"]);
        let end = utils::timestamp_to_datetime(stamp(40_000) + REPLY_LAG + 2);
        assert_eq!(engine.outages(), [Outage { start, end }]);
        assert_eq!(engine.offline_since(), None);
        // The other three still failing is loss again, nothing more.
        for second in 1..10 {
            assert!(quiet(&round(
                &mut engine,
                40_000 + second * 1_010,
                &probes[2..3]
            )));
        }
        assert_eq!(engine.outages().len(), 1);
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{}, {}, 30\r\n", log_time(&start), log_time(&end))
        );
    }

    #[test]
    fn a_timeout_reported_after_a_later_reply_does_not_start_an_outage() {
        let mut engine = engine();
        let probes = default_probes();
        // Sent at 0 s and lost; the news arrives after replies to probes
        // sent at 1 s.
        assert!(quiet(&round(&mut engine, 1_000, &probes[1..])));
        engine.process_sample((probes[0], stamp(0), None));
        // Now everything fails, starting with probes sent at 2 s.
        assert!(quiet(&round(&mut engine, 2_000, &[])));
        let events = round(&mut engine, 3_010, &[]);
        assert!(events.iter().any(|event| event.notification.is_some()));
        assert_eq!(
            engine.offline_since(),
            Some(utils::timestamp_to_datetime(stamp(2_000)))
        );
    }

    #[test]
    fn a_brief_outage_of_every_address_is_logged_but_not_announced() {
        // As before the rule changed: an outage too short to notify still
        // gets its line in the timeouts log, and nothing else.
        let mut engine = engine();
        let probes = default_probes();
        assert!(quiet(&round(&mut engine, 0, &probes)));
        assert!(quiet(&round(&mut engine, 1_010, &[])));
        assert!(quiet(&round(&mut engine, 1_500, &probes)));
        assert!(engine.outages().is_empty());
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().ends_with(", 0.49\r\n"));
    }

    #[test]
    fn local_addresses_are_told_from_internet_ones() {
        let local = [
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            "169.254.1.1",
            "127.0.0.1",
            "127.255.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "::1",
            "fe80::1",
            "febf::1",
            "fc00::1",
            "fd12:3456::1",
        ];
        let internet = [
            "1.1.1.2",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "192.0.2.1",
            "::",
            "::2",
            "fec0::1",
            "fe00::1",
            "fe7f::1",
            "fbff::1",
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
        ];
        for address in local.iter() {
            assert!(is_local(address.parse().unwrap()), "{}", address);
        }
        for address in internet.iter() {
            assert!(!is_local(address.parse().unwrap()), "{}", address);
        }
    }

    #[test]
    fn a_router_that_answers_does_not_hide_an_internet_outage() {
        let mut engine = engine();
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        engine.add_probe("192.168.1.1").unwrap();
        let probes = default_probes();
        assert!(quiet(&round(
            &mut engine,
            0,
            &[probes[0], probes[1], probes[2], probes[3], router]
        )));
        // The internet addresses all stop answering; the router does not.
        assert!(quiet(&round(&mut engine, 1_010, &[router])));
        assert_eq!(engine.offline_since(), None);
        let events = round(&mut engine, 2_020, &[router]);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.notification.is_some())
                .count(),
            1
        );
        let start = utils::timestamp_to_datetime(stamp(1_010));
        assert_eq!(engine.offline_since(), Some(start));
        // The router's replies show on its own row, and end nothing.
        assert!(quiet(&round(&mut engine, 3_030, &[router])));
        assert_eq!(engine.offline_since(), Some(start));
        assert_eq!(engine.probe_states()[4], (router, Some(Some(12))));
        // An internet address answers: over.
        let events = round(&mut engine, 4_040, &[probes[1], router]);
        assert_eq!(events.iter().filter(|event| event.log.is_some()).count(), 1);
        assert_eq!(engine.outages().len(), 1);
        assert_eq!(engine.outages()[0].start, start);
    }

    #[test]
    fn a_router_that_fails_is_not_an_outage_while_the_internet_answers() {
        let mut engine = engine();
        engine.add_probe("192.168.1.1").unwrap();
        let probes = default_probes();
        for second in 0..30 {
            assert!(quiet(&round(&mut engine, second * 1_010, &probes)));
        }
        assert_eq!(engine.offline_since(), None);
        assert!(engine.outages().is_empty());
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert!(out.is_empty());
        engine.sort_samples();
        // Nor is it loss: the router does not count beside internet addresses.
        assert_eq!(engine.range_stats(0, u128::MAX).loss_text(), "0% lost");
        assert_eq!(engine.probe_states()[4].1, Some(None));
    }

    /// The chart's one-second bars for the first `seconds` after `T0`.
    fn bars(engine: &mut Engine, seconds: usize) -> Vec<crate::chart_model::Bar> {
        engine.sort_samples();
        let end = utils::timestamp_to_datetime(stamp(seconds as u128 * 1_000));
        crate::chart_model::bucket_samples(engine.counted_samples(), end, 1, seconds)
    }

    #[test]
    fn a_local_address_beside_an_internet_one_counts_for_nothing_but_its_own_row() {
        let mut engine = engine();
        let internet: IpAddr = "8.8.8.8".parse().unwrap();
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        engine.set_probes(vec![internet, router]).unwrap();
        assert!(engine.counts(internet) && !engine.counts(router));
        // The internet address answers in 40 and 60 ms and then not at all;
        // the router answers in 1 ms, later each time, and fails once.
        engine.process_sample((internet, stamp(0), Some(40)));
        engine.process_sample((router, stamp(100), Some(1)));
        engine.process_sample((internet, stamp(1_000), Some(60)));
        engine.process_sample((router, stamp(1_100), None));
        engine.process_sample((internet, stamp(2_000), None));
        engine.process_sample((router, stamp(2_100), Some(1)));

        engine.sort_samples();
        let stats = engine.range_stats(0, u128::MAX);
        assert_eq!((stats.replies, stats.timeouts), (2, 1));
        assert_eq!(
            (stats.min, stats.max, stats.average()),
            (40, 60, Some(50.0))
        );
        assert_eq!(stats.loss_text(), "33.3% lost");
        assert_eq!(engine.last_reply(), Some(60));
        let bars = bars(&mut engine, 3);
        let counts: Vec<u32> = bars.iter().map(|bar| bar.count).collect();
        assert_eq!(counts, [1, 1, 0]);
        assert_eq!((bars[0].max, bars[1].max, bars[2].timeout), (40, 60, true));
        // The router's own row still says how it is doing.
        assert_eq!(engine.probe_states()[1], (router, Some(Some(1))));

        // All six samples are in the samples log, the router's among them.
        let mut out = Vec::new();
        engine.write_samples(&mut out).unwrap();
        let log = String::from_utf8(out).unwrap();
        assert_eq!(log.lines().count(), 6);
        assert_eq!(
            log.lines()
                .filter(|line| line.ends_with(", 192.168.1.1"))
                .count(),
            3
        );
        assert!(log.contains(", 1, 192.168.1.1"));
        assert!(log.contains(", timeout, 192.168.1.1"));
    }

    #[test]
    fn local_addresses_count_while_the_list_has_nothing_else() {
        let mut engine = engine();
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        let printer: IpAddr = "fe80::20".parse().unwrap();
        engine.set_probes(vec![router, printer]).unwrap();
        assert!(engine.counts(router) && engine.counts(printer));
        engine.process_sample((router, stamp(0), Some(1)));
        engine.process_sample((printer, stamp(100), Some(5)));
        engine.process_sample((router, stamp(1_000), None));
        engine.process_sample((printer, stamp(1_100), Some(3)));
        engine.sort_samples();
        let stats = engine.range_stats(0, u128::MAX);
        assert_eq!(
            (stats.replies, stats.timeouts, stats.min, stats.max),
            (3, 1, 1, 5)
        );
        assert_eq!(stats.loss_text(), "25.0% lost");
        assert_eq!(engine.last_reply(), Some(3));
        let counts: Vec<u32> = bars(&mut engine, 2).iter().map(|bar| bar.count).collect();
        assert_eq!(counts, [2, 1]);

        // The first internet address changes what counts, for the samples
        // already stored as well: the numbers start again with its own.
        let internet = engine.add_probe("9.9.9.9").unwrap();
        assert!(!engine.counts(router) && !engine.counts(printer) && engine.counts(internet));
        assert_eq!(
            engine.range_stats(0, u128::MAX),
            RangeStats {
                min: u16::MAX,
                ..Default::default()
            }
        );
        assert_eq!(engine.last_reply(), None);
        assert!(
            bars(&mut engine, 2)
                .iter()
                .all(|bar| bar.count == 0 && !bar.timeout)
        );
        engine.process_sample((internet, stamp(1_500), Some(30)));
        engine.process_sample((router, stamp(1_600), Some(1)));
        engine.sort_samples();
        let stats = engine.range_stats(0, u128::MAX);
        assert_eq!(
            (stats.replies, stats.timeouts, stats.min, stats.max),
            (1, 0, 30, 30)
        );
        assert_eq!(engine.last_reply(), Some(30));
        // Taking it away again brings the local addresses' samples back; its
        // own still count, as any internet address's do.
        assert!(engine.remove_probe(2));
        let stats = engine.range_stats(0, u128::MAX);
        assert_eq!(
            (stats.replies, stats.timeouts, stats.min, stats.max),
            (5, 1, 1, 30)
        );
        assert_eq!(engine.last_reply(), Some(1));
        assert_eq!(engine.samples().len(), 6);
    }

    #[test]
    fn an_outage_seen_by_other_addresses_does_not_carry_over() {
        // A list of local addresses is out; then an internet address is
        // added, and from then on only that one decides.
        let mut engine = engine();
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        engine.set_probes(vec![router]).unwrap();
        round(&mut engine, 0, &[]);
        round(&mut engine, 1_010, &[]);
        assert!(engine.offline_since().is_some());
        let internet = engine.add_probe("9.9.9.9").unwrap();
        assert_eq!(engine.offline_since(), None);
        assert!(quiet(&round(&mut engine, 2_020, &[internet])));
        assert!(engine.outages().is_empty());
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn a_list_of_only_local_addresses_is_out_when_they_all_fail() {
        let mut engine = engine();
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        let printer: IpAddr = "192.168.1.20".parse().unwrap();
        engine.set_probes(vec![router, printer]).unwrap();
        assert!(quiet(&round(&mut engine, 0, &[router, printer])));
        // One of the two failing is loss.
        assert!(quiet(&round(&mut engine, 1_010, &[router])));
        assert!(quiet(&round(&mut engine, 2_020, &[router])));
        assert_eq!(engine.offline_since(), None);
        // Both failing is an outage.
        assert!(quiet(&round(&mut engine, 3_030, &[])));
        let events = round(&mut engine, 4_040, &[]);
        assert!(events.iter().any(|event| event.notification.is_some()));
        assert_eq!(
            engine.offline_since(),
            Some(utils::timestamp_to_datetime(stamp(3_030)))
        );
        let events = round(&mut engine, 5_050, &[printer]);
        assert_eq!(events.iter().filter(|event| event.log.is_some()).count(), 1);
    }

    #[test]
    fn a_list_of_one_address_follows_the_old_rule() {
        let mut engine = engine();
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        engine.set_probes(vec![router]).unwrap();
        let at = |offset: u128, reply| (router, stamp(offset), reply);
        assert_eq!(engine.process_sample(at(0, Some(1))).log, None);
        assert_eq!(engine.process_sample(at(1_010, None)).notification, None);
        assert_eq!(engine.offline_since(), None);
        assert_eq!(
            engine.process_sample(at(2_020, None)).notification,
            Some("Disconnected")
        );
        assert_eq!(
            engine.offline_since(),
            Some(utils::timestamp_to_datetime(stamp(1_010)))
        );
        let recovered = engine.process_sample(at(5_010, Some(1)));
        assert_eq!(
            recovered.log.as_deref(),
            Some("was disconnected for 4 seconds")
        );
        assert_eq!(engine.outages().len(), 1);
    }

    #[test]
    fn changing_the_list_neither_ends_nor_invents_an_outage() {
        let mut engine = engine();
        let probes = default_probes();
        // Everything fails; the outage is announced.
        round(&mut engine, 0, &[]);
        round(&mut engine, 1_010, &[]);
        let start = utils::timestamp_to_datetime(stamp(0));
        assert_eq!(engine.offline_since(), Some(start));
        // An address is removed and another added while it lasts.
        assert!(engine.remove_probe(0));
        engine.add_probe("192.0.2.1").unwrap();
        assert_eq!(engine.offline_since(), Some(start));
        assert!(quiet(&round(&mut engine, 2_020, &[])));
        // A late result for the removed address ends nothing.
        assert!(quiet(&[engine.process_sample((
            probes[0],
            stamp(2_500),
            Some(9)
        ))]));
        assert_eq!(engine.offline_since(), Some(start));
        // A reply from an address that is in the list does, once.
        let events = round(&mut engine, 3_030, &probes[3..]);
        assert_eq!(events.iter().filter(|event| event.log.is_some()).count(), 1);
        assert_eq!(engine.outages().len(), 1);
        assert_eq!(engine.outages()[0].start, start);

        // While three addresses answer and one does not, removing the three
        // does not make an outage out of the one's past failures: there is
        // one only from its next probe, and only once that has lasted.
        assert!(quiet(&round(&mut engine, 4_040, &probes[1..])));
        while engine.probes().len() > 1 {
            let slot = engine
                .probes()
                .iter()
                .position(|probe| probes[1..].contains(probe))
                .unwrap();
            assert!(engine.remove_probe(slot));
        }
        assert_eq!(engine.probes(), ["192.0.2.1".parse::<IpAddr>().unwrap()]);
        assert_eq!(engine.offline_since(), None);
        assert!(quiet(&round(&mut engine, 5_050, &[])));
        assert_eq!(engine.offline_since(), None);
        let events = round(&mut engine, 6_060, &[]);
        assert_eq!(events[0].notification, Some("Disconnected"));
        assert_eq!(
            engine.offline_since(),
            Some(utils::timestamp_to_datetime(stamp(5_050)))
        );
        assert_eq!(engine.outages().len(), 1);
    }

    #[test]
    fn loss_counts_only_probes_that_finished_and_outage_rows_add_none() {
        // Startup: three probes answered, none timed out, and an outage from
        // earlier is listed. Nothing was lost.
        let mut engine = engine();
        engine.outages.push(Outage {
            start: utils::timestamp_to_datetime(T0 - 30_000 * MILLI),
            end: utils::timestamp_to_datetime(T0 - 16_000 * MILLI),
        });
        for index in 0..3 {
            engine.process_sample(sample(index * 300, Some(12)));
        }
        let stats = engine.range_stats(0, u128::MAX);
        assert_eq!((stats.replies, stats.timeouts), (3, 0));
        assert_eq!(stats.loss_text(), "0% lost");
        // One of four probes failing for a few seconds is real loss: its
        // three timeouts among 26 replies are 10.3%.
        for index in 0..23 {
            engine.process_sample(sample(1_000 + index * 300, Some(12)));
        }
        for index in 0..3 {
            engine.process_sample(sample(index * 3_000, None));
        }
        engine.sort_samples();
        assert_eq!(engine.range_stats(0, u128::MAX).loss_text(), "10.3% lost");
    }

    #[test]
    fn a_reply_too_slow_to_store_is_kept_as_the_slowest_not_a_fast_one() {
        assert_eq!(reply_millis(0), 0);
        assert_eq!(reply_millis(65_535), u16::MAX);
        // 65 546 ms used to wrap round to 10 ms.
        assert_eq!(reply_millis(65_546), u16::MAX);
        assert_eq!(reply_millis(u32::MAX), u16::MAX);
    }

    #[test]
    fn a_wall_clock_set_back_during_an_outage_does_not_change_its_length() {
        const SECOND: u128 = 1_000 * MILLI;
        const HOUR: u128 = 3_600 * SECOND;
        let mut engine = engine();
        engine.set_probes(vec![default_probes()[0]]).unwrap();
        let address = default_probes()[0];
        // (wall clock, forward-only clock): they agree until the wall clock
        // is set back an hour, ten seconds into the outage.
        let start = T0 + 100 * SECOND;
        engine.process_sample_at((address, T0 + 99 * SECOND, Some(10)), 99 * SECOND);
        engine.process_sample_at((address, start, None), 100 * SECOND);
        let notified = engine.process_sample_at((address, start + 2 * SECOND, None), 102 * SECOND);
        assert_eq!(notified.notification, Some("Disconnected"));
        for second in 110..130 {
            let events = engine.process_sample_at(
                (address, T0 + second * SECOND - HOUR, None),
                second * SECOND,
            );
            assert!(quiet(&[events]));
        }
        // Still the same outage, from the same start, and thirty seconds old.
        let began = utils::timestamp_to_datetime(start);
        assert_eq!(engine.offline_since(), Some(began));
        assert_eq!(engine.offline_seconds_at(130 * SECOND), Some(30));
        assert_eq!(engine.offline_seconds_at(50 * SECOND), Some(0));
        let ended =
            engine.process_sample_at((address, T0 + 140 * SECOND - HOUR, Some(10)), 140 * SECOND);
        assert_eq!(
            ended.log.as_deref(),
            Some("was disconnected for 40 seconds")
        );
        // It ends forty seconds after it began, not an hour before.
        let end = began + Duration::seconds(40);
        assert_eq!(engine.outages(), [Outage { start: began, end }]);
        assert_eq!(engine.outages()[0].seconds(), 40);
        assert_eq!(engine.offline_seconds_at(141 * SECOND), None);
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{}, {}, 40\r\n", log_time(&began), log_time(&end))
        );

        // Set forward instead, by a day, just after an outage begins: no
        // notification for an outage that is half a second old, and half a
        // second is what is logged.
        const DAY: u128 = 24 * HOUR;
        let quiet_start =
            engine.process_sample_at((address, T0 + 200 * SECOND, None), 200 * SECOND);
        let jumped = engine.process_sample_at(
            (address, T0 + 200 * SECOND + DAY, None),
            200 * SECOND + 500 * MILLI,
        );
        assert!(quiet(&[quiet_start, jumped]));
        assert_eq!(engine.offline_since(), None);
        engine.process_sample_at(
            (address, T0 + 201 * SECOND + DAY, Some(10)),
            200 * SECOND + 600 * MILLI,
        );
        let mut out = Vec::new();
        engine.write_timeouts(&mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().ends_with(", 0.6\r\n"));
        assert_eq!(engine.outages().len(), 1);
    }

    #[test]
    fn a_save_falls_back_to_the_default_folder_and_says_so() {
        let default = Path::new("default");
        let chosen = Path::new("chosen");
        let mut tried: Vec<PathBuf> = Vec::new();
        // No folder chosen, or the default chosen: one attempt, no message.
        let (result, message) = save_with_fallback(None, Some(default), |dir| {
            tried.push(dir.to_path_buf());
            Ok(1)
        });
        assert_eq!((result.unwrap(), message, tried.len()), (1, None, 1));
        let (result, message) =
            save_with_fallback(Some(default), Some(default), |_| -> Result<u8> {
                Err(anyhow::anyhow!("no"))
            });
        assert!(result.is_err() && message.is_none());
        // The chosen folder works.
        let (result, message) =
            save_with_fallback(Some(chosen), Some(default), |dir| Ok(dir.to_path_buf()));
        assert_eq!((result.unwrap(), message), (chosen.to_path_buf(), None));
        // The chosen folder fails: the default is used and one line explains.
        let (result, message) = save_with_fallback(Some(chosen), Some(default), |dir| {
            if dir == chosen {
                Err(anyhow::anyhow!("access denied"))
            } else {
                Ok(dir.to_path_buf())
            }
        });
        assert_eq!(result.unwrap(), default.to_path_buf());
        assert_eq!(
            message.as_deref(),
            Some("Could not write to chosen (access denied); used default instead")
        );
    }
}
