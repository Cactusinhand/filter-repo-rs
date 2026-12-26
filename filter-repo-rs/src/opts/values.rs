//! Argument value parsing without access to the environment or repository.
use crate::error::FilterRepoError;
use std::borrow::Cow;

fn parse_integer_allowing_underscores<T>(s: &str) -> Result<T, T::Err>
where
    T: std::str::FromStr,
{
    let normalized: Cow<'_, str> = if s.contains('_') {
        Cow::Owned(s.replace('_', ""))
    } else {
        Cow::Borrowed(s)
    };

    normalized.parse::<T>()
}

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

pub(crate) fn parse_size_bytes(s: &str) -> Result<usize, ()> {
    if s.is_empty() {
        return Err(());
    }

    let (number, multiplier) = match s.chars().last().map(|ch| ch.to_ascii_uppercase()) {
        Some('K') => (&s[..s.len() - 1], KIB),
        Some('M') => (&s[..s.len() - 1], MIB),
        Some('G') => (&s[..s.len() - 1], GIB),
        Some(ch) if ch.is_ascii_alphabetic() => return Err(()),
        _ => (s, 1u64),
    };

    if number.is_empty() {
        return Err(());
    }

    let value = parse_integer_allowing_underscores::<u64>(number).map_err(|_| ())?;
    let scaled = value.checked_mul(multiplier).ok_or(())?;

    usize::try_from(scaled).map_err(|_| ())
}

pub(super) fn parse_u64(s: &str, flag: &str) -> Result<u64, FilterRepoError> {
    parse_integer_allowing_underscores::<u64>(s).map_err(|_| {
        FilterRepoError::invalid_options(format!("{} expects an integer number", flag))
    })
}

pub(super) fn parse_usize(s: &str, flag: &str) -> Result<usize, FilterRepoError> {
    parse_integer_allowing_underscores::<usize>(s).map_err(|_| {
        FilterRepoError::invalid_options(format!("{} expects an integer number", flag))
    })
}

pub(super) fn parse_duration(s: &str) -> Result<i64, FilterRepoError> {
    let s = s.trim();
    let (sign, rest) = if let Some(stripped) = s.strip_prefix('+') {
        (1, stripped)
    } else if let Some(stripped) = s.strip_prefix('-') {
        (-1, stripped)
    } else {
        (1, s)
    };

    let parts: Vec<&str> = rest.split_whitespace().collect();
    let mut total_seconds: i64 = 0;

    for i in (0..parts.len()).step_by(2) {
        if i + 1 >= parts.len() {
            return Err(FilterRepoError::invalid_options(
                "--date-shift expects format like '+2 hours' or '-1 day 3 hours'",
            ));
        }

        let value = parse_integer_allowing_underscores::<i64>(parts[i]).map_err(|_| {
            FilterRepoError::invalid_options(format!("--date-shift: invalid number '{}'", parts[i]))
        })?;

        let unit = parts[i + 1].to_lowercase();
        let multiplier = match unit.as_str() {
            "second" | "seconds" | "s" => 1,
            "minute" | "minutes" | "min" | "mins" | "m" => 60,
            "hour" | "hours" | "h" => 3600,
            "day" | "days" | "d" => 86400,
            "week" | "weeks" | "w" => 604800,
            "month" | "months" | "mo" => 2592000,
            "year" | "years" | "y" => 31536000,
            _ => {
                return Err(FilterRepoError::invalid_options(format!(
                    "--date-shift: unknown unit '{}'",
                    parts[i + 1]
                )));
            }
        };

        total_seconds = total_seconds.saturating_add(value.saturating_mul(multiplier));
    }

    Ok(total_seconds.saturating_mul(sign))
}

pub(super) fn parse_timestamp(s: &str) -> Result<i64, FilterRepoError> {
    let s = s.trim();

    if let Ok(ts) = s.parse::<i64>() {
        return Ok(ts);
    }

    if let Ok(ts) = parse_integer_allowing_underscores::<i64>(s) {
        return Ok(ts);
    }

    if let Ok(dt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        return Ok(dt.unix_timestamp());
    }

    for fmt in [
        "[year]-[month]-[day] [hour]:[minute]:[second]",
        "[year]-[month]-[day]T[hour]:[minute]:[second]",
        "[year]-[month]-[day] [hour]:[minute]",
        "[year]-[month]-[day]",
        "[year]/[month]/[day] [hour]:[minute]:[second]",
        "[year]/[month]/[day]",
    ] {
        if let Ok(desc) = time::format_description::parse_borrowed::<1>(fmt) {
            if let Ok(pdt) = time::PrimitiveDateTime::parse(s, &desc) {
                return Ok(pdt.assume_utc().unix_timestamp());
            }
            // Also try as date-only (for formats like "[year]-[month]-[day]")
            if let Ok(date) = time::Date::parse(s, &desc) {
                return Ok(date.midnight().assume_utc().unix_timestamp());
            }
        }
    }

    Err(FilterRepoError::invalid_options(format!(
        "--date-set: invalid timestamp '{}'. Expected: Unix timestamp (e.g., '1700000000') or ISO 8601 (e.g., '2024-01-01T00:00:00Z')",
        s
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_timestamp_accepts_unix_seconds_and_iso_8601_variants() {
        // Unix integer seconds.
        assert_eq!(parse_timestamp("1704067200").unwrap(), 1704067200);
        // RFC3339 with explicit zone.
        assert_eq!(parse_timestamp("2024-01-01T00:00:00Z").unwrap(), 1704067200);
        assert_eq!(
            parse_timestamp("2024-01-01T00:00:00+08:00").unwrap(),
            1704038400
        );
        // Naive datetime forms (assumed UTC).
        assert_eq!(parse_timestamp("2024-01-01 00:00:00").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024-01-01T00:00:00").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024-01-01 00:00").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024/01/01 00:00:00").unwrap(), 1704067200);
        // Date-only forms (midnight UTC).
        assert_eq!(parse_timestamp("2024-01-01").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024/01/01").unwrap(), 1704067200);
    }

    #[test]
    fn parse_timestamp_requires_zero_padded_components() {
        // After the chrono -> time migration single-digit month/day/hour are no
        // longer accepted. Documented format requires `YYYY-MM-DD ...`. This test
        // pins the contract so any future relaxation is intentional.
        assert!(parse_timestamp("2024-1-1").is_err());
        assert!(parse_timestamp("2024-1-1 0:0:0").is_err());
    }

    #[test]
    fn parse_timestamp_rejects_garbage() {
        assert!(parse_timestamp("not-a-date").is_err());
        assert!(parse_timestamp("").is_err());
    }
}
