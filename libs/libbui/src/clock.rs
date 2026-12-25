//! The time of day as the desktop writes it.

use alloc::{format, string::String};

/// `second` of a day, as `4:20:05 PM`, or `16:20:05` with `hours_24`. Without `seconds` it stops
/// at the minute: `4:20 PM`. Noon and midnight are 12 PM and 12 AM.
///
/// An app takes the time zone and the 24-hour setting from `breengel::local_time`.
pub fn time_of_day(second: i64, seconds: bool, hours_24: bool) -> String {
    let (hour, minute) = (second / 3600, second / 60 % 60);
    let tail = if seconds { format!("{minute:02}:{:02}", second % 60) } else { format!("{minute:02}") };
    if hours_24 {
        return format!("{hour:02}:{tail}");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{}:{tail} {half}", (hour + 11) % 12 + 1)
}

#[cfg(test)]
mod tests {
    use super::time_of_day;

    #[test]
    fn noon_and_midnight_are_twelve_and_no_hour_has_a_leading_zero() {
        for (hour, minute, second, twelve, day) in [
            (0, 0, 0, "12:00:00 AM", "00:00:00"),
            (12, 59, 0, "12:59:00 PM", "12:59:00"),
            (13, 0, 0, "1:00:00 PM", "13:00:00"),
            (23, 59, 59, "11:59:59 PM", "23:59:59"),
        ] {
            let at = hour * 3600 + minute * 60 + second;
            assert_eq!((time_of_day(at, true, false).as_str(), time_of_day(at, true, true).as_str()), (twelve, day));
        }
        assert_eq!((time_of_day(300, false, false).as_str(), time_of_day(300, false, true).as_str()), ("12:05 AM", "00:05"));
    }
}
