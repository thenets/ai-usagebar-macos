//! `{placeholder}` substitution for `--format` and `--tooltip-format`.
//!
//! Same surface as claudebar (claudebar:625-667): placeholders are surrounded
//! by `{}`, unknown placeholders are left untouched (matching bash parameter
//! expansion's default behavior — claudebar uses `${text//\{x\}/$val}` which
//! is a no-op for unknown keys).
//!
//! Built on a `Map<&str, String>` so each vendor can register its own
//! placeholder set and the rendering code doesn't need to know what they are.

use std::collections::HashMap;
use std::time::Duration;

use jiff::{
    Timestamp,
    tz::{Offset, TimeZone},
};

/// Format a UTC timestamp with the numeric offset and 0, 3, 6, or 9
/// fractional digits, as used by the engine's JSON output.
pub fn rfc3339(timestamp: Timestamp) -> String {
    let nanos = timestamp.subsec_nanosecond();
    let precision = if nanos == 0 {
        0
    } else if nanos % 1_000_000 == 0 {
        3
    } else if nanos % 1_000 == 0 {
        6
    } else {
        9
    };
    format!(
        "{:.*}",
        precision,
        timestamp.display_with_offset(Offset::UTC)
    )
}

pub fn local_time_hm(when: Timestamp) -> String {
    time_in_zone(when, TimeZone::system(), "%H:%M")
}

pub fn local_time_hms(when: Timestamp) -> String {
    time_in_zone(when, TimeZone::system(), "%H:%M:%S")
}

fn time_in_zone(when: Timestamp, zone: TimeZone, pattern: &str) -> String {
    when.to_zoned(zone).strftime(pattern).to_string()
}

pub fn updated_at_hm(now: Timestamp, cache_age: Option<Duration>) -> String {
    updated_at(now, cache_age).map_or_else(|| "—".to_string(), local_time_hm)
}

pub fn updated_at_hms(now: Timestamp, cache_age: Option<Duration>) -> String {
    updated_at(now, cache_age).map_or_else(|| "—".to_string(), local_time_hms)
}

fn updated_at(now: Timestamp, cache_age: Option<Duration>) -> Option<Timestamp> {
    now.checked_sub(cache_age?).ok()
}

/// Substitute every `{key}` in `template` with `values[key]`. Unknown keys
/// are left as-is.
///
/// This is a single-pass scan; an O(N) implementation that does no
/// re-substitution. (Avoids the bash pitfall where replacement text
/// containing `{foo}` would get further substituted.)
pub fn substitute(template: &str, values: &HashMap<&str, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while !rest.is_empty() {
        match rest.find('{') {
            None => {
                out.push_str(rest);
                break;
            }
            Some(open) => {
                // Copy everything up to the '{'.
                out.push_str(&rest[..open]);
                let after_open = &rest[open + 1..];
                if let Some(close) = after_open.find('}') {
                    let key = &after_open[..close];
                    if let Some(val) = values.get(key) {
                        out.push_str(val);
                        rest = &after_open[close + 1..];
                        continue;
                    }
                }
                // Unmatched or unknown — keep the '{' literal and continue.
                out.push('{');
                rest = after_open;
            }
        }
    }
    out
}

/// Convenience: build a placeholder map from `(&str, impl Into<String>)` pairs.
pub fn placeholders<I, V>(pairs: I) -> HashMap<&'static str, String>
where
    I: IntoIterator<Item = (&'static str, V)>,
    V: Into<String>,
{
    pairs.into_iter().map(|(k, v)| (k, v.into())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us_eastern() -> TimeZone {
        // US Eastern DST starts on the second Sunday in March and ends on
        // the first Sunday in November, both at 02:00 local time.
        TimeZone::posix("EST5EDT,M3.2.0/2,M11.1.0/2").unwrap()
    }

    fn pm(pairs: &[(&'static str, &str)]) -> HashMap<&'static str, String> {
        placeholders(pairs.iter().map(|(k, v)| (*k, v.to_string())))
    }

    #[test]
    fn rfc3339_preserves_numeric_utc_offset_and_fractional_precision() {
        for (input, expected) in [
            ("2026-05-23T12:00:00Z", "2026-05-23T12:00:00+00:00"),
            ("2026-05-23T12:00:00.1Z", "2026-05-23T12:00:00.100+00:00"),
            (
                "2026-05-23T12:00:00.10002Z",
                "2026-05-23T12:00:00.100020+00:00",
            ),
            (
                "1969-12-31T23:59:59.12345678Z",
                "1969-12-31T23:59:59.123456780+00:00",
            ),
        ] {
            assert_eq!(rfc3339(input.parse().unwrap()), expected);
        }
    }

    #[test]
    fn local_time_uses_the_offset_at_each_dst_transition() {
        let zone = us_eastern();
        for (instant, expected) in [
            ("2026-03-08T06:59:59Z", ("01:59", "01:59:59")),
            ("2026-03-08T07:00:00Z", ("03:00", "03:00:00")),
            ("2026-11-01T05:59:59Z", ("01:59", "01:59:59")),
            ("2026-11-01T06:00:00Z", ("01:00", "01:00:00")),
        ] {
            let instant = instant.parse().unwrap();
            assert_eq!(time_in_zone(instant, zone.clone(), "%H:%M"), expected.0);
            assert_eq!(time_in_zone(instant, zone.clone(), "%H:%M:%S"), expected.1);
        }
    }

    #[test]
    fn cache_age_crosses_dst_as_elapsed_time() {
        let now = "2026-03-08T07:30:00.250Z".parse().unwrap();
        let updated = updated_at(now, Some(Duration::from_millis(3_600_500))).unwrap();
        let zone = us_eastern();
        assert_eq!(rfc3339(updated), "2026-03-08T06:29:59.750+00:00");
        assert_eq!(time_in_zone(updated, zone, "%H:%M:%S"), "01:29:59");
    }

    #[test]
    fn unavailable_or_out_of_range_cache_age_renders_em_dash() {
        assert_eq!(updated_at_hm(Timestamp::UNIX_EPOCH, None), "—");
        assert_eq!(
            updated_at_hms(Timestamp::UNIX_EPOCH, Some(Duration::MAX)),
            "—"
        );
        assert_eq!(
            updated_at_hm(Timestamp::MIN, Some(Duration::from_nanos(1))),
            "—"
        );
    }

    #[test]
    fn single_substitution() {
        let v = pm(&[("session_pct", "42")]);
        assert_eq!(substitute("{session_pct}%", &v), "42%");
    }

    #[test]
    fn multiple_substitutions() {
        let v = pm(&[("a", "1"), ("b", "2")]);
        assert_eq!(substitute("{a}-{b}-{a}", &v), "1-2-1");
    }

    #[test]
    fn unknown_placeholder_passes_through() {
        let v = pm(&[("a", "1")]);
        assert_eq!(substitute("{a} {unknown}", &v), "1 {unknown}");
    }

    #[test]
    fn no_re_substitution_in_replacement_text() {
        // Replacement text containing {a} must NOT be re-expanded.
        let v = pm(&[("a", "{a}"), ("b", "X")]);
        assert_eq!(substitute("{b}{a}{b}", &v), "X{a}X");
    }

    #[test]
    fn empty_template() {
        let v = pm(&[("a", "1")]);
        assert_eq!(substitute("", &v), "");
    }

    #[test]
    fn template_without_braces() {
        let v = pm(&[("a", "1")]);
        assert_eq!(substitute("hello world", &v), "hello world");
    }

    #[test]
    fn unmatched_open_brace_is_literal() {
        let v = pm(&[("a", "1")]);
        assert_eq!(substitute("{a {x", &v), "{a {x");
    }

    #[test]
    fn placeholders_with_underscores_and_digits() {
        let v = pm(&[("session_pct_2", "x")]);
        assert_eq!(substitute("{session_pct_2}", &v), "x");
    }

    #[test]
    fn utf8_around_braces() {
        let v = pm(&[("x", "→")]);
        assert_eq!(substitute("α{x}β", &v), "α→β");
    }
}
