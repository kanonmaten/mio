//! Numbers and times the way the panel writes them in Swedish.

/// `190000` → `190 000`, with a narrow no-break space as Swedish thousands separator.
pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push('\u{202F}');
        }
        grouped.push(digit);
    }
    grouped
}

/// How long ago, from two times in seconds since the epoch: "nyss", "för 5 min sedan", …
pub fn ago(then_seconds: u64, now_seconds: u64) -> String {
    let elapsed = now_seconds.saturating_sub(then_seconds);
    match elapsed {
        0..60 => "nyss".to_owned(),
        60..3_600 => format!("för {} min sedan", elapsed / 60),
        3_600..172_800 => format!("för {} h sedan", elapsed / 3_600),
        _ => format!("för {} dagar sedan", elapsed / 86_400),
    }
}

/// Seconds since the epoch now.
pub fn now_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// Seconds since the epoch from an ISO 8601 UTC time such as `2026-11-17T14:03:12Z`.
pub fn iso_seconds(text: &str) -> Option<u64> {
    let text = text.strip_suffix('Z').or_else(|| text.strip_suffix("+00:00"))?;
    let (date, time) = text.split_once('T')?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let time = time.split('.').next()?;
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next().flatten().unwrap_or(0));
    // Days from the civil date (Howard Hinnant's algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()
}

/// An ISO 8601 UTC time such as `2026-11-17T14:03:12Z` from seconds since the epoch: the first
/// column of a service's log line, which [`iso_seconds`] reads back.
pub fn iso_time(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // The civil date from a day number (Howard Hinnant's algorithm, the inverse of `iso_seconds`).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_position = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_position + 2) / 5 + 1;
    let month = if month_position < 10 { month_position + 3 } else { month_position - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3_600, rest % 3_600 / 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_group_thousands() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(190_000), "190\u{202F}000");
        assert_eq!(count(1_000_000), "1\u{202F}000\u{202F}000");
    }

    #[test]
    fn relative_times() {
        assert_eq!(ago(100, 130), "nyss");
        assert_eq!(ago(0, 300), "för 5 min sedan");
        assert_eq!(ago(0, 7_200), "för 2 h sedan");
        assert_eq!(ago(0, 3 * 86_400), "för 3 dagar sedan");
        assert_eq!(ago(500, 100), "nyss");
    }

    #[test]
    fn iso_times() {
        assert_eq!(iso_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_seconds("2026-11-17T14:03:12Z"), Some(1_794_924_192));
        assert_eq!(iso_seconds("2024-02-29T12:00:00.123456Z"), Some(1_709_208_000));
        assert_eq!(iso_seconds("igår"), None);
        // The pair is what a log line is written with and read back from.
        for text in ["1970-01-01T00:00:00Z", "2026-11-17T14:03:12Z", "2024-02-29T12:00:00Z", "2026-12-31T23:59:59Z"] {
            let seconds = iso_seconds(text).unwrap();
            assert_eq!(iso_time(seconds), text);
        }
    }
}
