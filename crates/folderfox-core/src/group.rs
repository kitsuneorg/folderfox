//! Explorer-style calendar date buckets for grouping files.
//!
//! Uses local calendar boundaries (start of today, start of week on Monday,
//! start of month, start of year) rather than raw elapsed 24h multiples,
//! matching Windows Explorer's "Group by Date" feel.

use chrono::{Datelike as _, Local, NaiveDate, TimeZone as _};
use std::time::SystemTime;

/// Explorer-like date group buckets, ordered newest-first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DateBucket {
    Today = 0,
    Yesterday = 1,
    EarlierThisWeek = 2,
    LastWeek = 3,
    EarlierThisMonth = 4,
    LastMonth = 5,
    EarlierThisYear = 6,
    LongAgo = 7,
    NoDate = 8,
}

impl DateBucket {
    /// Russian source key (matches FolderFox's `i18n::tr` key convention).
    pub fn key(self) -> &'static str {
        match self {
            DateBucket::Today => "Сегодня",
            DateBucket::Yesterday => "Вчера",
            DateBucket::EarlierThisWeek => "Ранее на этой неделе",
            DateBucket::LastWeek => "На прошлой неделе",
            DateBucket::EarlierThisMonth => "Ранее в этом месяце",
            DateBucket::LastMonth => "В прошлом месяце",
            DateBucket::EarlierThisYear => "Ранее в этом году",
            DateBucket::LongAgo => "Давно",
            DateBucket::NoDate => "Без даты",
        }
    }

    pub fn order(self) -> u32 {
        self as u32
    }
}

/// Classifies `item_date` relative to `today` using Monday-first weeks.
pub fn bucket_for_date(item_date: NaiveDate, today: NaiveDate) -> DateBucket {
    if item_date >= today {
        return DateBucket::Today;
    }
    let days = (today - item_date).num_days();
    if days == 1 {
        return DateBucket::Yesterday;
    }

    let days_since_monday = today.weekday().num_days_from_monday() as i64;
    let this_week_start = today - chrono::Duration::days(days_since_monday);
    if item_date >= this_week_start {
        return DateBucket::EarlierThisWeek;
    }

    let last_week_start = this_week_start - chrono::Duration::days(7);
    if item_date >= last_week_start {
        return DateBucket::LastWeek;
    }

    let this_month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
    if item_date >= this_month_start {
        return DateBucket::EarlierThisMonth;
    }

    let (prev_y, prev_m) = if today.month() == 1 {
        (today.year() - 1, 12)
    } else {
        (today.year(), today.month() - 1)
    };
    let last_month_start = NaiveDate::from_ymd_opt(prev_y, prev_m, 1).unwrap_or(this_month_start);
    if item_date >= last_month_start {
        return DateBucket::LastMonth;
    }

    if item_date.year() == today.year() {
        DateBucket::EarlierThisYear
    } else {
        DateBucket::LongAgo
    }
}

/// Classifies a `SystemTime` relative to the local clock's current date.
pub fn bucket_for_time(time: Option<SystemTime>) -> DateBucket {
    let Some(t) = time else {
        return DateBucket::NoDate;
    };
    let Ok(dur) = t.duration_since(SystemTime::UNIX_EPOCH) else {
        return DateBucket::LongAgo;
    };
    let Some(dt) = Local.timestamp_opt(dur.as_secs() as i64, 0).single() else {
        return DateBucket::NoDate;
    };
    bucket_for_date(dt.date_naive(), Local::now().date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn explorer_date_buckets() {
        // 2026-11-26 is a Thursday (Mon=23, last week Mon=16).
        let today = d(2026, 11, 26);
        assert_eq!(bucket_for_date(d(2026, 11, 26), today), DateBucket::Today);
        assert_eq!(bucket_for_date(d(2026, 11, 27), today), DateBucket::Today);
        assert_eq!(bucket_for_date(d(2026, 11, 25), today), DateBucket::Yesterday);
        assert_eq!(bucket_for_date(d(2026, 11, 23), today), DateBucket::EarlierThisWeek);
        assert_eq!(bucket_for_date(d(2026, 11, 22), today), DateBucket::LastWeek);
        assert_eq!(bucket_for_date(d(2026, 11, 16), today), DateBucket::LastWeek);
        assert_eq!(bucket_for_date(d(2026, 11, 2), today), DateBucket::EarlierThisMonth);
        assert_eq!(bucket_for_date(d(2026, 10, 15), today), DateBucket::LastMonth);
        assert_eq!(bucket_for_date(d(2026, 3, 1), today), DateBucket::EarlierThisYear);
        assert_eq!(bucket_for_date(d(2025, 12, 31), today), DateBucket::LongAgo);
    }

    #[test]
    fn january_rolls_last_month_to_december() {
        let today = d(2026, 1, 20);
        assert_eq!(bucket_for_date(d(2025, 12, 10), today), DateBucket::LastMonth);
        assert_eq!(bucket_for_date(d(2025, 11, 30), today), DateBucket::LongAgo);
    }
}
