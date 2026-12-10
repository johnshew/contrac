/// The replies and timeouts of one stretch of time, summed up.
///
/// A reply is a `u16` of milliseconds, as it is stored. The total and the
/// count are `u32`, so that even a ten-minute bucket of the slowest replies
/// from every address cannot overflow them.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Stats {
    pub total: u32,
    pub min: u16,
    pub max: u16,
    pub count: u32,
    pub timeout: bool,
}

impl Default for Stats {
    fn default() -> Self {
        Stats {
            total: 0,
            min: u16::MAX,
            max: 0,
            count: 0,
            timeout: false,
        }
    }
}

impl Stats {
    /// The mean reply in whole milliseconds, or `None` when there was none.
    pub fn average(&self) -> Option<u16> {
        // A mean of `u16` values is never more than a `u16` can hold.
        self.total
            .checked_div(self.count)
            .map(|mean| mean.min(u32::from(u16::MAX)) as u16)
    }

    /// Adds one sample: a reply in milliseconds, or `None` for a timeout.
    pub fn update(&mut self, value: Option<u16>) {
        match value {
            Some(value) => {
                self.min = self.min.min(value);
                self.max = self.max.max(value);
                self.count = self.count.saturating_add(1);
                self.total = self.total.saturating_add(u32::from(value));
            }
            None => self.timeout = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_seen_has_no_average() {
        let mut stats = Stats::default();
        assert_eq!(stats.average(), None);
        stats.update(None);
        assert_eq!(stats.average(), None);
        assert!(stats.timeout);
    }

    #[test]
    fn replies_are_counted_summed_and_ranged() {
        let mut stats = Stats::default();
        for value in [30, 10, 50] {
            stats.update(Some(value));
        }
        assert_eq!(
            (stats.count, stats.total, stats.min, stats.max),
            (3, 90, 10, 50)
        );
        assert_eq!(stats.average(), Some(30));
        assert!(!stats.timeout);
    }

    #[test]
    fn many_of_the_slowest_replies_do_not_overflow() {
        let mut stats = Stats::default();
        // Ten minutes of four addresses probed every second.
        for _ in 0..2_400 {
            stats.update(Some(u16::MAX));
        }
        assert_eq!(stats.total, 2_400 * u32::from(u16::MAX));
        assert_eq!(stats.average(), Some(u16::MAX));
    }
}
