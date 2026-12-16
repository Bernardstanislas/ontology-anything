//! Dates and times, read one way everywhere: the schema-driven coercion, the validator,
//! the auto-ontology-mcp serializer and the table profiler all call this module.
//!
//! * A date comes out as ISO `YYYY-MM-DD`, checked against the calendar (`2024-02-30`
//!   and `2023-02-29` are not dates). A bare year `YYYY` and a year-month `YYYY-MM` stay
//!   partial, as auto-ontology-mcp's partial time points do.
//! * A date-time comes out as `YYYY-MM-DDTHH:MM:SS` (seconds filled with `:00`; fractional
//!   seconds and a `Z` or `+09:00` offset kept). A value that is only a date stays a date.
//! * Read forms: ISO and `YYYY/M/D`, `YYYY.M.D`, `YYYY. M. D.`, `2024년 3월 5일`,
//!   `2024年3月5日`, English month names (`March 5, 2024`, `5 Mar 2024`), `D/M/YYYY` and
//!   `M/D/YYYY`. Full-width and Arabic-Indic digits are folded first (NFKC).
//! * `D/M/YYYY` against `M/D/YYYY` is settled per column by [`infer_day_month_order`]:
//!   a value whose first field is over 12 proves day-first, one whose second field is
//!   over 12 proves month-first. A value that fits both readings in a column without that
//!   proof is ambiguous and is not read, never guessed.

use chrono::{NaiveDate, NaiveTime};
use serde_json::Value;
use tracing::debug;
use unicode_normalization::UnicodeNormalization;

/// Which of the first two fields of a `nn/nn/YYYY` date is the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DayMonthOrder {
    /// Day first (`13/02/2024`).
    Dmy,
    /// Month first (`02/13/2024`).
    Mdy,
    /// No value proves either order, or values prove both.
    #[default]
    Unknown,
}

impl DayMonthOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            DayMonthOrder::Dmy => "day_month_year",
            DayMonthOrder::Mdy => "month_day_year",
            DayMonthOrder::Unknown => "unknown",
        }
    }
}

/// Why a value was not read as a date or date-time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rejection {
    /// Not a date at all (`yesterday`), or not on the calendar (`2024-02-30`, `24:00`).
    InvalidDate,
    /// `04/02/2024` in a column whose order nothing proves.
    AmbiguousDayMonth,
}

impl Rejection {
    pub fn as_str(self) -> &'static str {
        match self {
            Rejection::InvalidDate => "invalid_date",
            Rejection::AmbiguousDayMonth => "ambiguous_day_month",
        }
    }
}

type Read = Result<String, Rejection>;

/// The value as this module reads it: NFKC (full-width digits and separators become
/// ASCII) and Arabic-Indic digits as ASCII digits.
pub fn normalize_input(raw: &str) -> String {
    raw.nfkc()
        .map(|c| match c {
            '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
            '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
            other => other,
        })
        .collect()
}

/// Last day of `month` in `year` (28 to 31).
pub fn month_last_day(year: i32, month: u32) -> u32 {
    (28..=31)
        .rev()
        .find(|d| NaiveDate::from_ymd_opt(year, month, *d).is_some())
        .unwrap_or(31)
}

fn digits(s: &str, len: std::ops::RangeInclusive<usize>) -> Option<u32> {
    (len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn year(s: &str) -> Option<i32> {
    digits(s, 4..=4)
        .filter(|y| (1000..=9999).contains(y))
        .map(|y| y as i32)
}

fn ymd(y: i32, m: u32, d: u32) -> Read {
    NaiveDate::from_ymd_opt(y, m, d)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .ok_or(Rejection::InvalidDate)
}

fn ym(y: i32, m: u32) -> Read {
    if (1..=12).contains(&m) {
        Ok(format!("{y:04}-{m:02}"))
    } else {
        Err(Rejection::InvalidDate)
    }
}

/// Splits `t` into numeric fields when it is only digits and date separators.
fn numeric_fields(t: &str) -> Option<Vec<&str>> {
    if t.is_empty()
        || t.starts_with(['-', '/', '.'])
        || t.ends_with(['-', '/'])
        || !t
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'/' | b'.' | b' '))
    {
        return None;
    }
    Some(
        t.split(['-', '/', '.', ' '])
            .filter(|f| !f.is_empty())
            .collect(),
    )
}

/// The first two fields of a `nn/nn/YYYY` date (also with `-` or `.`), with any time
/// after it ignored.
fn day_month_fields(raw: &str) -> Option<(u32, u32)> {
    let n = normalize_input(raw);
    let t = n.trim();
    let date = t.split([' ', 'T']).next().unwrap_or(t);
    match numeric_fields(date)?.as_slice() {
        [a, b, y] if year(y).is_some() => Some((digits(a, 1..=2)?, digits(b, 1..=2)?)),
        _ => None,
    }
}

/// The day-month order a column's values prove: day-first when some first field is over
/// 12, month-first when some second field is, `Unknown` when neither or both.
pub fn infer_day_month_order<'a>(values: impl IntoIterator<Item = &'a str>) -> DayMonthOrder {
    let (mut dmy, mut mdy) = (0usize, 0usize);
    for (a, b) in values.into_iter().filter_map(day_month_fields) {
        if a > 12 && b <= 12 {
            dmy += 1;
        } else if b > 12 && a <= 12 {
            mdy += 1;
        }
    }
    let order = match (dmy > 0, mdy > 0) {
        (true, false) => DayMonthOrder::Dmy,
        (false, true) => DayMonthOrder::Mdy,
        _ => DayMonthOrder::Unknown,
    };
    if dmy + mdy > 0 {
        debug!(
            order = order.as_str(),
            day_first_proofs = dmy,
            month_first_proofs = mdy,
            "day-month order inferred from the values"
        );
    }
    order
}

fn numeric_date(fields: &[&str], order: DayMonthOrder) -> Read {
    let bad = Err(Rejection::InvalidDate);
    match fields {
        [y] => year(y)
            .map(|y| format!("{y:04}"))
            .ok_or(Rejection::InvalidDate),
        [y, m] => match (year(y), digits(m, 1..=2)) {
            (Some(y), Some(m)) => ym(y, m),
            _ => bad,
        },
        [y, m, d] if y.len() == 4 => match (year(y), digits(m, 1..=2), digits(d, 1..=2)) {
            (Some(y), Some(m), Some(d)) => ymd(y, m, d),
            _ => bad,
        },
        [a, b, y] => {
            let (Some(a), Some(b), Some(y)) = (digits(a, 1..=2), digits(b, 1..=2), year(y)) else {
                return bad;
            };
            let (d, m) = match order {
                DayMonthOrder::Dmy => (a, b),
                DayMonthOrder::Mdy => (b, a),
                DayMonthOrder::Unknown if a > 12 || a == b => (a, b),
                DayMonthOrder::Unknown if b > 12 => (b, a),
                DayMonthOrder::Unknown => return Err(Rejection::AmbiguousDayMonth),
            };
            ymd(y, m, d)
        }
        _ => bad,
    }
}

fn month_number(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let w = word.to_ascii_lowercase();
    let w = w.trim_end_matches('.');
    if w.len() < 3 {
        return None;
    }
    MONTHS
        .iter()
        .position(|m| *m == w || (w.len() <= 4 && m.starts_with(w)))
        .map(|i| i as u32 + 1)
}

/// `March 5, 2024`, `5 Mar 2024`, `5-Mar-2024`, `March 2024`.
fn named_month_date(t: &str) -> Option<Read> {
    let tokens: Vec<&str> = t
        .split([' ', ',', '-', '/'])
        .filter(|w| !w.is_empty())
        .collect();
    let mut month = None;
    let (mut y, mut d) = (None, None);
    for w in &tokens {
        if let Some(m) = month_number(w) {
            if month.replace(m).is_some() {
                return None;
            }
        } else if let Some(v) = year(w) {
            if y.replace(v).is_some() {
                return None;
            }
        } else {
            let day = w.trim_end_matches(['s', 't', 'n', 'd', 'r', 'h']);
            let v = digits(day, 1..=2)?;
            if day.len() != w.len() && !matches!(&w[day.len()..], "st" | "nd" | "rd" | "th") {
                return None;
            }
            if d.replace(v).is_some() {
                return None;
            }
        }
    }
    let (m, y) = (month?, y?);
    Some(match d {
        Some(d) => ymd(y, m, d),
        None => ym(y, m),
    })
}

/// A date with no time: `None` when `t` is not written as one.
fn read_day(t: &str, order: DayMonthOrder) -> Option<Read> {
    if t.contains(['년', '年']) {
        let compact: String = t
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .trim_end_matches('.')
            .to_string();
        let ends_ok = compact.ends_with(['년', '年', '월', '月', '일', '日']);
        let numeric: String = compact
            .chars()
            .map(|c| match c {
                '년' | '年' | '월' | '月' => '-',
                '일' | '日' => ' ',
                other => other,
            })
            .collect();
        return Some(match numeric_fields(numeric.trim().trim_end_matches('-')) {
            Some(f) if ends_ok && !f.is_empty() && f[0].len() == 4 => numeric_date(&f, order),
            _ => Err(Rejection::InvalidDate),
        });
    }
    if let Some(f) = numeric_fields(t) {
        return Some(numeric_date(&f, order));
    }
    if t.is_ascii() && t.bytes().any(|b| b.is_ascii_alphabetic()) {
        return named_month_date(t);
    }
    None
}

/// `HH:MM[:SS[.fff]][Z|±HH:MM|±HHMM]` as `HH:MM:SS[.fff][Z|±HH:MM]`.
fn read_time(t: &str) -> Option<String> {
    let (time, tz) = if let Some(s) = t.strip_suffix(['Z', 'z']) {
        (s, Some("Z".to_string()))
    } else if let Some(at) = t.rfind(['+', '-']) {
        let (sign, off) = (&t[at..at + 1], &t[at + 1..]);
        let (h, m) = match off.len() {
            5 if off.as_bytes()[2] == b':' => {
                (digits(&off[..2], 2..=2)?, digits(&off[3..], 2..=2)?)
            }
            4 => (digits(&off[..2], 2..=2)?, digits(&off[2..], 2..=2)?),
            _ => return None,
        };
        if h > 23 || m > 59 {
            return None;
        }
        (&t[..at], Some(format!("{sign}{h:02}:{m:02}")))
    } else {
        (t, None)
    };
    let (hms, frac) = match time.split_once('.') {
        Some((hms, f)) if (1..=9).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            (hms, Some(f))
        }
        Some(_) => return None,
        None => (time, None),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [h, m] if frac.is_none() => (digits(h, 2..=2)?, digits(m, 2..=2)?, 0),
        [h, m, s] => (digits(h, 2..=2)?, digits(m, 2..=2)?, digits(s, 2..=2)?),
        _ => return None,
    };
    NaiveTime::from_hms_opt(h, m, s)?;
    let mut out = format!("{h:02}:{m:02}:{s:02}");
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    if let Some(tz) = tz {
        out.push_str(&tz);
    }
    Some(out)
}

/// Reads a date or date-time: a date-only value comes out as a date (full or partial),
/// one with a time as `YYYY-MM-DDTHH:MM:SS...`.
pub fn read_datetime(raw: &str, order: DayMonthOrder) -> Read {
    let n = normalize_input(raw);
    let t = n.trim();
    let whole = read_day(t, order);
    if let Some(r @ (Ok(_) | Err(Rejection::AmbiguousDayMonth))) = &whole {
        return r.clone();
    }
    // `2024-03-05T14:30`: a `T` between digits; else the last space.
    let b = t.as_bytes();
    let split = (1..b.len().saturating_sub(1))
        .find(|&i| {
            matches!(b[i], b'T' | b't') && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit()
        })
        .or_else(|| t.rfind(' '));
    let Some(at) = split else {
        return whole.unwrap_or(Err(Rejection::InvalidDate));
    };
    let date = match read_day(t[..at].trim(), order) {
        Some(Ok(d)) if d.len() == 10 => d,
        Some(Err(Rejection::AmbiguousDayMonth)) => return Err(Rejection::AmbiguousDayMonth),
        _ => return Err(Rejection::InvalidDate),
    };
    read_time(t[at + 1..].trim())
        .map(|time| format!("{date}T{time}"))
        .ok_or(Rejection::InvalidDate)
}

/// Reads a date: `YYYY-MM-DD`, or partial `YYYY` / `YYYY-MM`. A date-time gives its date.
pub fn read_date(raw: &str, order: DayMonthOrder) -> Read {
    read_datetime(raw, order).map(|mut v| {
        v.truncate(10);
        v
    })
}

/// [`read_date`] without the reason.
pub fn parse_date(raw: &str, order: DayMonthOrder) -> Option<String> {
    read_date(raw, order).ok()
}

/// [`read_datetime`] without the reason.
pub fn parse_datetime(raw: &str, order: DayMonthOrder) -> Option<String> {
    read_datetime(raw, order).ok()
}

/// Reads a JSON value as a date (`datetime` false) or date-time: a string as above, an
/// integer only as a four-digit year.
pub fn read_value(v: &Value, datetime: bool, order: DayMonthOrder) -> Read {
    match v {
        Value::Number(n) => n
            .as_i64()
            .filter(|y| (1000..=9999).contains(y))
            .map(|y| format!("{y:04}"))
            .ok_or(Rejection::InvalidDate),
        Value::String(s) if datetime => read_datetime(s, order),
        Value::String(s) => read_date(s, order),
        _ => Err(Rejection::InvalidDate),
    }
}

/// True when `v` reads as a date (or, with `datetime`, a date-time) on its own.
pub fn is_temporal(v: &Value, datetime: bool) -> bool {
    v.is_string() && read_value(v, datetime, DayMonthOrder::Unknown).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use DayMonthOrder::*;

    #[test]
    fn temporal_leap_years_and_calendar() {
        assert_eq!(
            parse_date("2024-02-29", Unknown).as_deref(),
            Some("2024-02-29")
        );
        assert_eq!(parse_date("2023-02-29", Unknown), None);
        assert_eq!(parse_date("2024-02-30", Unknown), None);
        assert_eq!(parse_date("2023-13-01", Unknown), None);
        assert_eq!(parse_date("1900-02-29", Unknown), None);
        assert_eq!(
            parse_date("2000-02-29", Unknown).as_deref(),
            Some("2000-02-29")
        );
        assert_eq!(month_last_day(2024, 2), 29);
        assert_eq!(month_last_day(2023, 2), 28);
        assert_eq!(month_last_day(2024, 12), 31);
    }

    #[test]
    fn temporal_reads_every_supported_form() {
        for (raw, want) in [
            ("2024", "2024"),
            ("2024-3", "2024-03"),
            ("2024/03", "2024-03"),
            ("2024-03-05", "2024-03-05"),
            ("2024/3/5", "2024-03-05"),
            ("2024.3.5", "2024-03-05"),
            ("2024. 3. 5.", "2024-03-05"),
            ("2024년 3월 5일", "2024-03-05"),
            ("2024년 3월", "2024-03"),
            ("2024年3月5日", "2024-03-05"),
            ("２０２４-０３-０５", "2024-03-05"),
            ("٢٠٢٤-٠٣-٠٥", "2024-03-05"),
            ("March 3, 2024", "2024-03-03"),
            ("Mar 3, 2024", "2024-03-03"),
            ("3 March 2024", "2024-03-03"),
            ("5-Mar-2024", "2024-03-05"),
            ("Sept 3rd, 2024", "2024-09-03"),
            ("March 2024", "2024-03"),
            ("13/02/2024", "2024-02-13"),
            ("02/13/2024", "2024-02-13"),
            ("05/05/2024", "2024-05-05"),
        ] {
            assert_eq!(parse_date(raw, Unknown).as_deref(), Some(want), "{raw}");
        }
        for raw in [
            "yesterday",
            "next Tuesday",
            "",
            "12345",
            "0999",
            "2024-",
            "Q1 2024",
            "3월 2024년",
        ] {
            assert_eq!(parse_date(raw, Unknown), None, "{raw}");
        }
    }

    #[test]
    fn temporal_day_month_order_table() {
        // (values, inferred order)
        let cases: [(&[&str], DayMonthOrder); 6] = [
            (&["13/02/2024", "04/02/2024"], Dmy),
            (&["02/13/2024", "04/02/2024"], Mdy),
            (&["13/02/2024", "02/13/2024"], Unknown),
            (&["03/04/2024", "05/06/2024"], Unknown),
            (&["2024-13-02", "2024-02-13"], Unknown),
            (&["13.02.2024 14:30", "01.02.2024"], Dmy),
        ];
        for (values, want) in cases {
            assert_eq!(
                infer_day_month_order(values.iter().copied()),
                want,
                "{values:?}"
            );
        }
        assert_eq!(read_date("04/02/2024", Dmy).as_deref(), Ok("2024-02-04"));
        assert_eq!(read_date("04/02/2024", Mdy).as_deref(), Ok("2024-04-02"));
        assert_eq!(
            read_date("04/02/2024", Unknown),
            Err(Rejection::AmbiguousDayMonth)
        );
        assert_eq!(read_date("13/02/2024", Mdy), Err(Rejection::InvalidDate));
        // A four-digit first field is always year-month-day.
        assert_eq!(read_date("2024/04/02", Dmy).as_deref(), Ok("2024-04-02"));
    }

    #[test]
    fn temporal_datetimes() {
        for (raw, want) in [
            ("2024-03-05 14:30", "2024-03-05T14:30:00"),
            ("2024-03-05T09:00:00+09:00", "2024-03-05T09:00:00+09:00"),
            ("2024-03-05T09:00:00.250Z", "2024-03-05T09:00:00.250Z"),
            ("2024-03-05T09:00+0900", "2024-03-05T09:00:00+09:00"),
            ("2024-03-05", "2024-03-05"),
            ("2024", "2024"),
            ("March 3, 2024 14:30", "2024-03-03T14:30:00"),
            ("13/02/2024 08:15", "2024-02-13T08:15:00"),
        ] {
            assert_eq!(parse_datetime(raw, Unknown).as_deref(), Some(want), "{raw}");
        }
        for raw in [
            "2024-03-05T24:00",
            "2024-03-05T23:60",
            "2024-03-05T10:00.5",
            "2024-02-30T10:00",
            "yesterday",
            "2024-03-05T10:00+25:00",
        ] {
            assert_eq!(parse_datetime(raw, Unknown), None, "{raw}");
        }
        assert_eq!(
            read_datetime("04/02/2024 10:00", Unknown),
            Err(Rejection::AmbiguousDayMonth)
        );
        assert_eq!(
            parse_date("2024-03-05T09:00:00+09:00", Unknown).as_deref(),
            Some("2024-03-05")
        );
    }

    #[test]
    fn temporal_json_values() {
        assert_eq!(
            read_value(&serde_json::json!(2024), false, Unknown).as_deref(),
            Ok("2024")
        );
        assert!(read_value(&serde_json::json!(20240305), false, Unknown).is_err());
        assert!(read_value(&serde_json::json!(2024.5), false, Unknown).is_err());
        assert!(!is_temporal(&serde_json::json!("2024-02-30"), false));
        assert!(!is_temporal(&serde_json::json!("yesterday"), true));
        assert!(is_temporal(
            &serde_json::json!("2024-03-05T10:00:00Z"),
            true
        ));
    }
}
