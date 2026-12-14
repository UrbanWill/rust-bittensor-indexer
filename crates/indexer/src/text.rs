//! Text helpers for the tables the subcommands print.

use chrono::{DateTime, Utc};

const GAP: &str = "  ";

pub(crate) fn table<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> String {
    let header = header.map(str::to_owned);
    let widths = std::iter::once(&header)
        .chain(rows)
        .fold([0; N], |mut widths, row| {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().count());
            }
            widths
        });

    std::iter::once(&header)
        .chain(rows)
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            line.join(GAP).trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len.saturating_add(len / 3));
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && len.saturating_sub(i) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub(crate) fn compact(secs: u64) -> String {
    let (minutes, s) = (secs / 60, secs % 60);
    let (hours, m) = (minutes / 60, minutes % 60);
    let (days, h) = (hours / 24, hours % 24);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{minutes}m{s:02}s"),
        (0, _, _) => format!("{hours}h{m:02}m"),
        _ => format!("{days}d{h:02}h"),
    }
}

pub(crate) fn age(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let secs = u64::try_from(now.signed_duration_since(then).num_seconds()).unwrap_or(0);
    let (value, unit) = match secs {
        0..60 => (secs, 's'),
        60..3_600 => (secs / 60, 'm'),
        3_600..86_400 => (secs / 3_600, 'h'),
        _ => (secs / 86_400, 'd'),
    };
    format!("{value}{unit} ago")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn now() -> DateTime<Utc> {
        Utc.timestamp_opt(1_739_482_836, 0).unwrap()
    }

    #[test]
    fn groups_digits_in_threes() {
        for (n, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (41_345, "41,345"),
            (9_491_343, "9,491,343"),
            (100_000, "100,000"),
            (u32::MAX, "4,294,967,295"),
        ] {
            assert_eq!(thousands(n), text);
        }
    }

    #[test]
    fn shows_a_duration_in_its_two_largest_units() {
        for (secs, text) in [
            (0, "0s"),
            (45, "45s"),
            (60, "1m00s"),
            (1_888, "31m28s"),
            (3_599, "59m59s"),
            (3_600, "1h00m"),
            (7_500, "2h05m"),
            (86_399, "23h59m"),
            (86_400, "1d00h"),
            (273_600, "3d04h"),
        ] {
            assert_eq!(compact(secs), text, "{secs}s");
        }
    }

    #[test]
    fn shows_an_age_in_its_largest_unit() {
        let ago = |secs| age(now(), now() - Duration::seconds(secs));

        for (secs, text) in [
            (0, "0s ago"),
            (4, "4s ago"),
            (59, "59s ago"),
            (60, "1m ago"),
            (540, "9m ago"),
            (3_599, "59m ago"),
            (3_600, "1h ago"),
            (86_399, "23h ago"),
            (86_400, "1d ago"),
            (172_800, "2d ago"),
        ] {
            assert_eq!(ago(secs), text, "{secs}s");
        }
    }

    #[test]
    fn a_commit_ahead_of_the_clock_reads_as_just_now() {
        assert_eq!(age(now(), now() + Duration::seconds(3)), "0s ago");
    }
}
