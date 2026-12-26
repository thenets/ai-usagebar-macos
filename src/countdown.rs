//! Human-readable countdown between two instants.
//!
//! Mirrors claudebar's `countdown()` shell function (claudebar:252-268):
//!   - missing / unparseable reset → `"—"`
//!   - reset already in the past → `"now"`
//!   - ≥1 day remaining → `"{d}d {h}h"`
//!   - otherwise → `"{h}h {mm}m"` (zero-padded minutes)

use jiff::Timestamp;

/// Format `reset - now` as a short human string.
///
/// Same buckets as claudebar; `None` for `reset` returns `"—"`, matching the
/// shell behavior where `[[ -z "$ts" ]]` short-circuits.
pub fn format(reset: Option<Timestamp>, now: Timestamp) -> String {
    let Some(reset) = reset else {
        return "—".to_string();
    };

    let diff = reset.duration_since(now);
    let secs = diff.as_secs();
    if secs <= 0 {
        return "now".to_string();
    }

    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;

    if days > 0 {
        format!("{days}d {hours}h")
    } else {
        format!("{hours}h {mins:02}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::{SignedDuration, civil::datetime, tz::TimeZone};

    fn at(year: i16, month: i8, day: i8, h: i8, m: i8) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(datetime(year, month, day, h, m, 0, 0))
            .unwrap()
    }

    #[test]
    fn missing_reset_renders_em_dash() {
        let now = at(2026, 5, 23, 12, 0);
        assert_eq!(format(None, now), "—");
    }

    #[test]
    fn past_reset_renders_now() {
        let now = at(2026, 5, 23, 12, 0);
        let reset = at(2026, 5, 23, 11, 0);
        assert_eq!(format(Some(reset), now), "now");
    }

    #[test]
    fn exact_zero_renders_now() {
        // Bash uses `<= 0`, so a zero diff is "now".
        let t = at(2026, 5, 23, 12, 0);
        assert_eq!(format(Some(t), t), "now");
    }

    #[test]
    fn less_than_one_whole_second_renders_now() {
        let now = at(2026, 5, 23, 12, 0);
        let fraction = SignedDuration::from_millis(999);
        assert_eq!(format(Some(now + fraction), now), "now");
        assert_eq!(format(Some(now - fraction), now), "now");
    }

    #[test]
    fn countdown_uses_elapsed_time_across_dst() {
        let now = "2026-03-08T01:30:00-05:00".parse().unwrap();
        let reset = "2026-03-08T03:30:00-04:00".parse().unwrap();
        assert_eq!(format(Some(reset), now), "1h 00m");

        let now = "2026-11-01T01:30:00-04:00".parse().unwrap();
        let reset = "2026-11-01T01:30:00-05:00".parse().unwrap();
        assert_eq!(format(Some(reset), now), "1h 00m");
    }

    #[test]
    fn hours_minutes_zero_padded() {
        let now = at(2026, 5, 23, 12, 0);
        let reset = at(2026, 5, 23, 13, 5); // 1h 5m
        assert_eq!(format(Some(reset), now), "1h 05m");
    }

    #[test]
    fn hours_minutes_no_days_under_one_day() {
        let now = at(2026, 5, 23, 12, 0);
        let reset = at(2026, 5, 24, 11, 59); // 23h 59m
        assert_eq!(format(Some(reset), now), "23h 59m");
    }

    #[test]
    fn one_day_one_hour() {
        let now = at(2026, 5, 23, 12, 0);
        let reset = at(2026, 5, 24, 13, 30); // 1d 1h (minutes dropped)
        assert_eq!(format(Some(reset), now), "1d 1h");
    }

    #[test]
    fn multiple_days_drops_minutes() {
        let now = at(2026, 5, 23, 12, 0);
        let reset = at(2026, 5, 27, 13, 45); // 4d 1h
        assert_eq!(format(Some(reset), now), "4d 1h");
    }

    #[test]
    fn one_second_remaining_renders_zero_hours() {
        // Mirrors claudebar: anything > 0 but < 1 min → "0h 00m"
        let now = at(2026, 5, 23, 12, 0);
        let reset = now + SignedDuration::from_secs(1);
        assert_eq!(format(Some(reset), now), "0h 00m");
    }
}
