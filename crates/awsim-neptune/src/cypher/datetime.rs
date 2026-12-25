use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, SecondsFormat, Utc};

const MILLIS_PER_MINUTE: i64 = 60_000;

/// Reads `[Date]T[Time][Timezone]` in the forms that Neptune documents and
/// returns milliseconds since the Unix epoch.
pub fn parse(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let (time, offset_minutes) = split_offset(rest)?;
    if offset_minutes != 0
        && !matches!(
            (date.len(), date.contains('-')),
            (10 | 8, true) | (7, false)
        )
    {
        return None;
    }
    let date = parse_date(date)?;
    let local = date.and_time(parse_time(time)?).and_utc();
    Some(local.timestamp_millis() - offset_minutes * MILLIS_PER_MINUTE)
}

/// Writes the value as Neptune returns it, always with milliseconds.
pub fn format(millis: i64) -> String {
    utc(millis).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Year, month and day in UTC.
pub fn date_parts(millis: i64) -> (i64, i64, i64) {
    let date = utc(millis);
    (date.year().into(), date.month().into(), date.day().into())
}

fn utc(millis: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(millis).unwrap_or_default()
}

fn split_offset(text: &str) -> Option<(&str, i64)> {
    if let Some(time) = text.strip_suffix('Z') {
        return Some((time, 0));
    }
    let Some(at) = text.find(['+', '-']) else {
        return Some((text, 0));
    };
    let (time, zone) = text.split_at(at);
    if !zone.is_ascii() {
        return None;
    }
    let digits = zone[1..].replacen(':', "", usize::from(zone.len() == 6));
    let minutes = match digits.len() {
        2 => number(&digits)? * 60,
        4 => number(&digits[..2])? * 60 + number(&digits[2..])?,
        _ => return None,
    };
    if minutes > 14 * 60 {
        return None;
    }
    Some((
        time,
        if zone.starts_with('-') {
            -minutes
        } else {
            minutes
        },
    ))
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    if !text.is_ascii() {
        return None;
    }
    let digits = text.replace('-', "");
    let year = i32::try_from(number(digits.get(..4)?)?).ok()?;
    let part = |from: usize, to: usize| -> Option<u32> {
        u32::try_from(number(digits.get(from..to)?)?).ok()
    };
    let date = match (text.len(), text.matches('-').count()) {
        (10, 2) if text.as_bytes()[4] == b'-' && text.as_bytes()[7] == b'-' => {
            NaiveDate::from_ymd_opt(year, part(4, 6)?, part(6, 8)?)
        }
        (8, 0) => NaiveDate::from_ymd_opt(year, part(4, 6)?, part(6, 8)?),
        (7, 1) if text.as_bytes()[4] == b'-' => NaiveDate::from_ymd_opt(year, part(4, 6)?, 1),
        (6, 0) => NaiveDate::from_ymd_opt(year, part(4, 6)?, 1),
        (8, 1) if text.as_bytes()[4] == b'-' => NaiveDate::from_yo_opt(year, part(4, 7)?),
        (7, 0) => NaiveDate::from_yo_opt(year, part(4, 7)?),
        (4, 0) => NaiveDate::from_ymd_opt(year, 1, 1),
        _ => None,
    }?;
    (1400..=9999).contains(&date.year()).then_some(date)
}

fn parse_time(text: &str) -> Option<NaiveTime> {
    let (clock, millis) = match text.split_once('.') {
        Some((clock, fraction)) if fraction.len() == 3 => {
            (clock, u32::try_from(number(fraction)?).ok()?)
        }
        Some(_) => return None,
        None => (text, 0),
    };
    let digits = match clock.len() {
        5 | 8 => {
            let parts: Vec<&str> = clock.split(':').collect();
            if parts.iter().any(|part| part.len() != 2) {
                return None;
            }
            parts.concat()
        }
        _ => clock.to_string(),
    };
    if !matches!(digits.len(), 2 | 4 | 6) || (millis > 0 && digits.len() != 6) {
        return None;
    }
    let part = |from: usize| -> Option<u32> {
        digits
            .get(from..from + 2)
            .map_or(Some(0), |two| u32::try_from(number(two)?).ok())
    };
    NaiveTime::from_hms_milli_opt(part(0)?, part(2)?, part(4)?, millis)
}

fn number(digits: &str) -> Option<i64> {
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_documented_form() {
        for (text, expected) in [
            ("2024-04-01T23:59:59Z", "2024-04-01T23:59:59.000Z"),
            ("2024-04-01T23:59:59.123", "2024-04-01T23:59:59.123Z"),
            ("20240401T235959", "2024-04-01T23:59:59.000Z"),
            ("2024-04T23", "2024-04-01T23:00:00.000Z"),
            ("202404T2359", "2024-04-01T23:59:00.000Z"),
            ("2024-002T00:01", "2024-01-02T00:01:00.000Z"),
            ("2024002T00", "2024-01-02T00:00:00.000Z"),
            ("2022T0001", "2022-01-01T00:01:00.000Z"),
            ("2021-06-03T00:00:00+08:00", "2021-06-02T16:00:00.000Z"),
            ("2021-06-03T00:00:00-0130", "2021-06-03T01:30:00.000Z"),
            ("2021-06-03T00:00:00+02", "2021-06-02T22:00:00.000Z"),
        ] {
            assert_eq!(parse(text).map(format).as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn refuses_other_text() {
        for text in [
            "",
            "T",
            "yesterday",
            "2024-04-01",
            "2024-13-01T00:00",
            "2024-04-01T25:00",
            "2024-04-01T00:00+15:00",
            "1399-01-01T00:00",
            "2024-04-01T1:2:3",
            "2024-04-01T00:00:00+é1",
            "2024-04-01T00:00:00+1é2",
            "2024-04-01T00:00:00+1éa",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
