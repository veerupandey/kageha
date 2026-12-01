//! Calendar rules for scheduled jobs. All recurrence is based on the owner's civil time.
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveTime, TimeDelta, Timelike, Weekday};
use jiff::{
    tz::{AmbiguousOffset, TimeZone, TimeZoneDatabase},
    Timestamp,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cadence {
    Once,
    Daily,
    Weekdays,
    Weekly,
    Monthly,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Timing {
    pub cadence: Cadence,
    pub timezone: String,
    pub time: String,
    pub start_date: Option<NaiveDate>,
}

impl Timing {
    fn parse(&self) -> Result<(TimeZone, NaiveTime), &'static str> {
        let zone = timezone(&self.timezone)?;
        let time = NaiveTime::parse_from_str(&self.time, "%H:%M")
            .map_err(|_| "Use a local time in HH:MM format")?;
        if self.time.len() != 5 || time.format("%H:%M").to_string() != self.time {
            return Err("Use a local time in HH:MM format");
        }
        if self.start_date.is_none()
            && matches!(
                self.cadence,
                Cadence::Once | Cadence::Weekly | Cadence::Monthly
            )
        {
            return Err("Set a local start_date for a one-time, weekly, or monthly job");
        }
        Ok((zone, time))
    }

    pub fn next_after(&self, after: i64) -> Result<Option<i64>, &'static str> {
        let (zone, time) = self.parse()?;
        let local_today = local_datetime(&zone, after)
            .ok_or("The schedule date is outside the supported range")?
            .date_naive();
        let start = self.start_date.unwrap_or(local_today);
        let mut day = local_today.max(start);
        // Monthly jobs on the 31st can skip shorter months. A year is enough
        // to find a matching occurrence of any supported recurring rule.
        for _ in 0..=366 {
            let matches_day = match self.cadence {
                Cadence::Once => day == start,
                Cadence::Daily => true,
                Cadence::Weekdays => !matches!(day.weekday(), Weekday::Sat | Weekday::Sun),
                Cadence::Weekly => day.weekday() == start.weekday(),
                Cadence::Monthly => day.day() == start.day(),
            };
            if matches_day {
                if let Some(due) = occurrence(&zone, day, time).filter(|due| *due > after) {
                    return Ok(Some(due));
                }
            }
            if matches!(self.cadence, Cadence::Once) {
                break;
            }
            day = day
                .succ_opt()
                .ok_or("The schedule date is outside the supported range")?;
        }
        Ok(None)
    }

    pub fn local_time(&self, timestamp: i64) -> Option<String> {
        let zone = timezone(&self.timezone).ok()?;
        Some(local_datetime(&zone, timestamp)?.to_rfc3339())
    }
}

pub(crate) fn timezone(name: &str) -> Result<TimeZone, &'static str> {
    TimeZoneDatabase::bundled()
        .get(name)
        .or_else(|_| TimeZone::get(name))
        .ok()
        .filter(|zone| !zone.is_unknown())
        .ok_or("Use an IANA time zone, such as America/Vancouver")
}

fn local_datetime(zone: &TimeZone, timestamp: i64) -> Option<DateTime<FixedOffset>> {
    let date = DateTime::from_timestamp(timestamp, 0)?;
    let offset = zone.to_offset(Timestamp::from_second(timestamp).ok()?);
    Some(date.with_timezone(&FixedOffset::east_opt(offset.seconds())?))
}

fn occurrence(zone: &TimeZone, day: NaiveDate, time: NaiveTime) -> Option<i64> {
    let mut local = day.and_time(time);
    while local.date() == day {
        let civil = jiff::civil::DateTime::new(
            day.year().try_into().ok()?,
            day.month() as i8,
            day.day() as i8,
            local.hour() as i8,
            local.minute() as i8,
            0,
            0,
        ).ok()?;
        let instant = zone.to_ambiguous_timestamp(civil);
        match instant.offset() {
            // After a clock jump, use the first valid time on this day.
            AmbiguousOffset::Gap { .. } => local = local.checked_add_signed(TimeDelta::minutes(1))?,
            // When the clock falls back, execute the first local occurrence.
            _ => return Some(instant.earlier().ok()?.as_second()),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(value: &str) -> i64 {
        DateTime::parse_from_rfc3339(value).unwrap().timestamp()
    }

    #[test]
    fn daylight_saving_skips_to_the_first_valid_time_and_runs_the_repeated_hour_once() {
        let mut rule = Timing {
            cadence: Cadence::Daily,
            timezone: "America/Los_Angeles".into(),
            time: "02:30".into(),
            start_date: None,
        };
        assert_eq!(
            rule.next_after(stamp("2026-03-08T08:00:00Z")).unwrap(),
            Some(stamp("2026-03-08T10:00:00Z"))
        );
        rule.time = "01:30".into();
        let first = stamp("2026-11-01T08:30:00Z");
        assert_eq!(rule.next_after(first - 1).unwrap(), Some(first));
        assert_eq!(
            rule.next_after(first).unwrap(),
            Some(stamp("2026-11-02T09:30:00Z"))
        );
    }

    #[test]
    fn vancouver_keeps_pacific_time_in_winter_after_2026() {
        let rule = Timing {
            cadence: Cadence::Daily,
            timezone: "America/Vancouver".into(),
            time: "08:00".into(),
            start_date: None,
        };
        let due = stamp("2026-11-29T15:00:00Z");
        assert_eq!(rule.next_after(due - 1).unwrap(), Some(due));
        assert_eq!(rule.local_time(due).as_deref(), Some("2026-11-29T08:00:00-07:00"));
    }

    #[test]
    fn weekly_monthly_and_one_time_rules_use_the_selected_local_date() {
        let mut rule = Timing {
            cadence: Cadence::Monthly,
            timezone: "America/Vancouver".into(),
            time: "08:00".into(),
            start_date: NaiveDate::from_ymd_opt(2026, 1, 31),
        };
        assert_eq!(
            rule.next_after(stamp("2026-02-01T00:00:00Z")).unwrap(),
            Some(stamp("2026-03-31T15:00:00Z"))
        );
        rule.cadence = Cadence::Weekly;
        assert_eq!(
            rule.next_after(stamp("2026-02-01T00:00:00Z")).unwrap(),
            Some(stamp("2026-02-07T16:00:00Z"))
        );
        rule.cadence = Cadence::Once;
        assert_eq!(
            rule.next_after(stamp("2026-02-01T00:00:00Z")).unwrap(),
            None
        );
    }
}
