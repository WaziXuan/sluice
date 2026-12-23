//! Gives a finished file the date its server has for it.

use std::fs::File;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// 1980, the oldest date every file system can keep.
const OLDEST: Duration = Duration::from_secs(315_532_800);
const DAY: Duration = Duration::from_secs(86_400);

/// Best effort: a file that is in use, or a date that makes no sense, stays as it is.
pub(crate) fn apply(path: &Path, date: &str) {
    if let Some(time) = read(date)
        && let Ok(file) = File::options().write(true).open(path)
    {
        let _ = file.set_modified(time);
    }
}

fn read(date: &str) -> Option<SystemTime> {
    let time = httpdate::parse_http_date(date)
        .ok()
        .or_else(|| ftp(date.trim()))?;
    let sane = time >= SystemTime::UNIX_EPOCH + OLDEST && time <= SystemTime::now() + DAY;
    sane.then_some(time)
}

/// `YYYYMMDDHHMMSS` in UTC, maybe with a fraction (RFC 3659).
fn ftp(date: &str) -> Option<SystemTime> {
    let digits = date.split('.').next()?;
    if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part = |from: usize, to: usize| digits[from..to].parse::<u64>().ok();
    let (year, month, day) = (part(0, 4)?, part(4, 6)?, part(6, 8)?);
    let (hour, minute, second) = (part(8, 10)?, part(10, 12)?, part(12, 14)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        28 + u64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let before = usize::try_from(month.checked_sub(1)?).ok()?;
    let in_range = year >= 1970 && (1..=*months.get(before)?).contains(&day);
    if !in_range || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let leaps = |until: u64| until / 4 - until / 100 + until / 400;
    let days = (year - 1970) * 365 + leaps(year - 1) - leaps(1969)
        + months[..before].iter().sum::<u64>()
        + day
        - 1;
    let secs = ((days * 24 + hour) * 60 + minute) * 60 + second;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_of_both_kinds_are_read_and_nonsense_is_not() {
        let want = SystemTime::UNIX_EPOCH + Duration::from_secs(1_445_412_480);
        for date in [
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "20151021072800",
            "20151021072800.123",
        ] {
            assert_eq!(read(date), Some(want), "{date}");
        }
        for (ours, theirs) in [
            ("20240229235959", "Thu, 29 Feb 2024 23:59:59 GMT"),
            ("20240301000000", "Fri, 01 Mar 2024 00:00:00 GMT"),
            ("20001231120000", "Sun, 31 Dec 2000 12:00:00 GMT"),
        ] {
            assert_eq!(read(ours), read(theirs), "{ours}");
            assert!(read(ours).is_some(), "{ours}");
        }
        for date in [
            "",
            "yesterday",
            "Thu, 01 Jan 1970 00:00:00 GMT",
            "Fri, 01 Jan 2999 00:00:00 GMT",
            "20151321072800",
            "20150229000000",
            "20151021240000",
            "2015102107280",
            "２０１５1021",
        ] {
            assert_eq!(read(date), None, "{date}");
        }
    }
}
