//! Durations, numbers, dates and sizes as the screens print them.
//!
//! A port of `src/lib/format.ts`. The two rules that matter: a duration reads as at most two
//! parts ("2 h 14 min", "48 min", "35 s") and Japanese joins the number to its unit with no
//! space, and sizes are decimal units as Finder shows them.

use chrono::{Datelike, Local, TimeZone, Timelike};

use crate::i18n::Strings;

/// One part of a duration: its number and the unit word that follows.
pub struct DurationPart {
    pub value: String,
    pub unit: &'static str,
}

/// Splits a duration into at most two parts.
pub fn duration_parts(ms: u64, t: &Strings) -> Vec<DurationPart> {
    let total_sec = ms / 1000;
    let h = total_sec / 3600;
    let m = (total_sec % 3600) / 60;
    let s = total_sec % 60;
    let part = |value: u64, unit: &'static str| DurationPart {
        value: value.to_string(),
        unit,
    };
    if h > 0 {
        let mut parts = vec![part(h, t.units.hours)];
        if m > 0 {
            parts.push(part(m, t.units.minutes));
        }
        return parts;
    }
    if m > 0 {
        let mut parts = vec![part(m, t.units.minutes)];
        if s > 0 && m < 10 {
            parts.push(part(s, t.units.seconds));
        }
        return parts;
    }
    if s > 0 {
        return vec![part(s, t.units.seconds)];
    }
    // Nothing yet: "0 min" reads as a count that will grow, "0 s" reads as broken.
    vec![part(0, t.units.minutes)]
}

/// "2 h 14 min", or "2時間14分" in Japanese.
pub fn format_duration(ms: u64, t: &Strings) -> String {
    let sep = if t.locale.tight() { "" } else { " " };
    duration_parts(ms, t)
        .into_iter()
        .map(|p| format!("{}{sep}{}", p.value, p.unit))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A whole number, grouped by threes as both languages print one.
pub fn format_number(n: u64, _ja: bool) -> String {
    let digits = n.to_string();
    let bytes = digits.as_bytes();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

/// A decimal size as macOS shows one: "1.2 GB", "340 MB", "12 KB", "900 B".
pub fn format_bytes(bytes: u64, ja: bool) -> String {
    if bytes >= 1_000_000_000 {
        return format!("{} GB", format_fraction(bytes as f64 / 1e9, 2, ja));
    }
    if bytes >= 1_000_000 {
        return format!("{} MB", format_fraction(bytes as f64 / 1e6, 0, ja));
    }
    if bytes >= 1_000 {
        return format!("{} KB", format_fraction(bytes as f64 / 1e3, 0, ja));
    }
    format!("{} B", format_number(bytes, ja))
}

/// A percentage with no fraction digits: "62%".
pub fn format_percent(fraction: f64, _ja: bool) -> String {
    let percent = (fraction.clamp(0.0, 1.0) * 100.0).round();
    format!("{}%", percent as u64)
}

/// A number with at most `max_fraction_digits` after the point.
pub fn format_fraction(value: f64, max_fraction_digits: usize, ja: bool) -> String {
    let whole = value.trunc() as u64;
    if max_fraction_digits == 0 {
        return format_number(whole, ja);
    }
    let scale = 10u64.pow(max_fraction_digits as u32);
    let mut fraction = ((value.fract() * scale as f64).round()) as u64;
    let mut whole = whole;
    if fraction >= scale {
        whole += 1;
        fraction = 0;
    }
    if fraction == 0 {
        return format_number(whole, ja);
    }
    let mut digits = format!("{fraction:0width$}", width = max_fraction_digits);
    while digits.ends_with('0') {
        digits.pop();
    }
    format!("{}.{}", format_number(whole, ja), digits)
}

/// The local date of a timestamp.
fn local(ms: i64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

/// "HH:MM" for today, "3/4 HH:MM" otherwise, with the year only when it differs.
pub fn format_when(ms: i64, _ja: bool) -> String {
    let Some(date) = local(ms) else {
        return String::new();
    };
    let now = Local::now();
    let time = format!("{:02}:{:02}", date.hour(), date.minute());
    if date.date_naive() == now.date_naive() {
        return time;
    }
    let day = if date.year() == now.year() {
        format!("{}/{}", date.month(), date.day())
    } else {
        format!("{}/{}/{}", date.year(), date.month(), date.day())
    };
    format!("{day} {time}")
}

/// "3/4", the short day a chart labels a column with.
pub fn format_short_day(date: &chrono::DateTime<Local>, _ja: bool) -> String {
    format!("{}/{}", date.month(), date.day())
}

/// "Jan" / "1月", the month a heatmap labels its first column of.
pub fn format_month(date: &chrono::DateTime<Local>, ja: bool) -> String {
    const EN: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let index = (date.month() as usize).clamp(1, 12) - 1;
    if ja {
        format!("{}月", index + 1)
    } else {
        EN[index].to_owned()
    }
}

/// Drops a redundant trailing ", <license>" when it is drawn next to the license already.
pub fn format_attribution(attribution: &str, license: &str) -> Option<String> {
    if attribution.is_empty() {
        return None;
    }
    let suffix = format!(", {license}");
    let trimmed = attribution
        .strip_suffix(&suffix)
        .unwrap_or(attribution)
        .trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n;

    #[test]
    fn a_duration_keeps_at_most_two_parts() {
        let t = i18n::strings(i18n::Locale::En);
        assert_eq!(
            format_duration(2 * 3_600_000 + 14 * 60_000, t),
            "2 h 14 min"
        );
        assert_eq!(format_duration(48 * 60_000, t), "48 min");
        assert_eq!(format_duration(35_000, t), "35 s");
        assert_eq!(format_duration(0, t), "0 min", "zero reads as a count");
        // Under ten minutes the seconds join in, over it they do not: "9 min 5 s", "12 min".
        assert_eq!(format_duration(9 * 60_000 + 5_000, t), "9 min 5 s");
        assert_eq!(format_duration(12 * 60_000 + 5_000, t), "12 min");
    }

    #[test]
    fn japanese_joins_the_number_and_the_unit() {
        let t = i18n::strings(i18n::Locale::Ja);
        assert_eq!(
            format_duration(2 * 3_600_000 + 14 * 60_000, t),
            "2時間 14分"
        );
        assert_eq!(format_duration(35_000, t), "35秒");
    }

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(format_bytes(1_200_000_000, false), "1.2 GB");
        assert_eq!(format_bytes(340_000_000, false), "340 MB");
        assert_eq!(format_bytes(12_400, false), "12 KB");
        assert_eq!(format_bytes(900, false), "900 B");
        assert_eq!(format_bytes(1_250_000_000, false), "1.25 GB");
    }

    #[test]
    fn a_percent_has_no_fraction_digits() {
        assert_eq!(format_percent(0.621, false), "62%");
        assert_eq!(format_percent(1.0, false), "100%");
        assert_eq!(format_percent(0.0, false), "0%");
    }

    #[test]
    fn an_attribution_drops_the_license_it_sits_next_to() {
        assert_eq!(
            format_attribution("OpenAI, Apache-2.0", "Apache-2.0").as_deref(),
            Some("OpenAI")
        );
        assert_eq!(
            format_attribution("OpenAI, MIT", "Apache-2.0").as_deref(),
            Some("OpenAI, MIT")
        );
        assert_eq!(format_attribution("", "MIT"), None);
    }

    #[test]
    fn a_number_is_grouped_by_threes() {
        assert_eq!(format_number(7, false), "7");
        assert_eq!(format_number(1_234, false), "1,234");
        assert_eq!(format_number(1_234_567, true), "1,234,567");
    }
}
