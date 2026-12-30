//! Days of the calendar.

/// The day, as in `2026-12-30`, that this many milliseconds after the start of 1970 fall on (UTC).
pub fn day_of_ms(ms: u64) -> String {
    let mut days = (ms / 86_400_000) as i64;
    let is_leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let mut year = 1970;
    while days >= 365 + is_leap(year) as i64 {
        days -= 365 + is_leap(year) as i64;
        year += 1;
    }
    let mut month = 0;
    let lengths = [31, 28 + is_leap(year) as i64, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    while days >= lengths[month] {
        days -= lengths[month];
        month += 1;
    }
    format!("{year}-{:02}-{:02}", month + 1, days + 1)
}

#[cfg(test)]
mod tests {
    use super::day_of_ms;

    #[test]
    fn days_follow_the_calendar() {
        let day = |days: u64| day_of_ms(days * 86_400_000 + 5);
        assert_eq!([day(0), day(59), day(789), day(20_817)], ["1970-01-01", "1970-03-01", "1972-02-29", "2026-12-30"]);
    }
}
