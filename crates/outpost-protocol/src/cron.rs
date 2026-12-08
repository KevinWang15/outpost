//! Standard five-field cron (`minute hour day-of-month month day-of-week`) evaluated in any IANA time zone.

use crate::chat::ScheduleWhen;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, ZonedDateTime};
use std::collections::BTreeSet;

const FIELD_SPECS: [(&str, u8, u8); 5] = [
    ("minute", 0, 59),
    ("hour", 0, 23),
    ("day of month", 1, 31),
    ("month", 1, 12),
    ("day of week", 0, 7),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    pub minutes: BTreeSet<u8>,
    pub hours: BTreeSet<u8>,
    pub days: BTreeSet<u8>,
    pub months: BTreeSet<u8>,
    /// 0 = Sunday .. 6 = Saturday.
    pub weekdays: BTreeSet<u8>,
    /// Whether day-of-month and day-of-week were explicitly restricted (standard cron OR rule).
    pub restricted: (bool, bool),
}

pub fn parse_cron(expression: &str) -> Result<Cron, String> {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    if parts.len() != 5 {
        return Err("A schedule needs five fields: minute hour day month weekday.".to_string());
    }
    let mut sets: [BTreeSet<u8>; 5] = Default::default();
    for (idx, part) in parts.iter().enumerate() {
        let (name, min, max) = FIELD_SPECS[idx];
        for item in part.split(',') {
            let (range_part, step_part) = match item.split_once('/') {
                Some((l, r)) => (l, Some(r)),
                None => (item, None),
            };
            let step: u8 = match step_part {
                Some(s) => {
                    let parsed = s
                        .parse::<u8>()
                        .map_err(|_| format!("Invalid {name}: {item}"))?;
                    if parsed == 0 {
                        return Err(format!("Invalid {name}: {item}"));
                    }
                    parsed
                }
                None => 1,
            };
            let (start, end) = if range_part == "*" {
                (min, max)
            } else if let Some((a, b)) = range_part.split_once('-') {
                let s = a.parse::<u8>().map_err(|_| format!("Invalid {name}: {item}"))?;
                let e = b.parse::<u8>().map_err(|_| format!("Invalid {name}: {item}"))?;
                (s, e)
            } else {
                let s = range_part
                    .parse::<u8>()
                    .map_err(|_| format!("Invalid {name}: {item}"))?;
                let e = if step_part.is_some() { max } else { s };
                (s, e)
            };
            if start < min || end > max || start > end {
                return Err(format!("Invalid {name}: {item}"));
            }
            let mut v = start;
            while v <= end {
                sets[idx].insert(if idx == 4 && v == 7 { 0 } else { v });
                match v.checked_add(step) {
                    Some(next) => v = next,
                    None => break,
                }
            }
        }
    }
    let [minutes, hours, days, months, weekdays] = sets;
    Ok(Cron {
        minutes,
        hours,
        days,
        months,
        weekdays,
        restricted: (parts[2] != "*", parts[4] != "*"),
    })
}

pub fn valid_time_zone(tz: &str) -> bool {
    TimeZone::get(tz).is_ok()
}

pub fn cron_matches(cron: &Cron, ts: Timestamp, tz: &TimeZone) -> bool {
    let z = ZonedDateTime::new(ts, tz.clone());
    let minute = z.minute() as u8;
    let hour = z.hour() as u8;
    let day = z.day() as u8;
    let month = z.month() as u8;
    let weekday = z.weekday().to_sunday_zero_offset() as u8;

    if !cron.minutes.contains(&minute)
        || !cron.hours.contains(&hour)
        || !cron.months.contains(&month)
    {
        return false;
    }
    let day_ok = cron.days.contains(&day);
    let weekday_ok = cron.weekdays.contains(&weekday);
    if cron.restricted.0 && cron.restricted.1 {
        day_ok || weekday_ok
    } else {
        day_ok && weekday_ok
    }
}

/// Format wall-clock slot key `"YYYY-M-D H:M"` used to prevent duplicate firing within a minute.
pub fn schedule_slot_key(ts: Timestamp, tz: &TimeZone) -> String {
    let z = ZonedDateTime::new(ts, tz.clone());
    format!("{}-{}-{} {}:{}", z.year(), z.month(), z.day(), z.hour(), z.minute())
}

/// Next matching minute strictly after `from`, searching up to 366 days ahead.
pub fn next_run(cron: &Cron, tz_name: &str, from: Timestamp) -> Result<Option<Timestamp>, String> {
    let tz = TimeZone::get(tz_name).map_err(|_| format!("Invalid time zone: {tz_name}"))?;
    let base_secs = (from.as_second().div_euclid(60) + 1) * 60;
    let mut cursor = Timestamp::from_second(base_secs).map_err(|e| e.to_string())?;
    for _ in 0..(366 * 24 * 60) {
        if cron_matches(cron, cursor, &tz) {
            return Ok(Some(cursor));
        }
        cursor = cursor.checked_add(1.minute()).map_err(|e| e.to_string())?;
    }
    Ok(None)
}

/// Fewest minutes between two runs within the next `days` after `from` (`None` if < 2 runs).
pub fn shortest_gap_minutes(
    cron: &Cron,
    tz_name: &str,
    from: Timestamp,
    days: usize,
) -> Result<Option<u64>, String> {
    let tz = TimeZone::get(tz_name).map_err(|_| format!("Invalid time zone: {tz_name}"))?;
    let base_secs = (from.as_second().div_euclid(60) + 1) * 60;
    let mut cursor = Timestamp::from_second(base_secs).map_err(|e| e.to_string())?;
    let mut previous: Option<i64> = None;
    let mut min_gap: Option<u64> = None;
    for _ in 0..(days * 24 * 60) {
        if min_gap == Some(1) {
            break;
        }
        if cron_matches(cron, cursor, &tz) {
            let secs = cursor.as_second();
            if let Some(prev) = previous {
                let gap = ((secs - prev) / 60) as u64;
                min_gap = Some(min_gap.map_or(gap, |g| g.min(gap)));
            }
            previous = Some(secs);
        }
        cursor = cursor.checked_add(1.minute()).map_err(|e| e.to_string())?;
    }
    Ok(min_gap)
}

pub fn next_schedule_run(when: &ScheduleWhen, from: Timestamp) -> Result<Option<Timestamp>, String> {
    match when {
        ScheduleWhen::Once { at } => {
            let ts: Timestamp = at.parse().map_err(|_| format!("Invalid ISO timestamp: {at}"))?;
            Ok(Some(ts))
        }
        ScheduleWhen::Repeat { cron, time_zone } => {
            let parsed = parse_cron(cron)?;
            next_run(&parsed, time_zone, from)
        }
    }
}

pub fn describe_cron(expression: &str) -> String {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    if parts.len() != 5 {
        return expression.to_string();
    }
    let [minute, hour, day, month, weekday] = [parts[0], parts[1], parts[2], parts[3], parts[4]];
    let m_num = minute.parse::<u8>().ok();
    let h_num = hour.parse::<u8>().ok();
    if let (Some(m), Some(h)) = (m_num, h_num)
        && day == "*"
        && month == "*"
    {
        let time = format!("{h:02}:{m:02}");
        if weekday == "*" {
            return format!("Every day at {time}");
        }
        if weekday == "1-5" {
            return format!("Weekdays at {time}");
        }
        if weekday.len() == 1
            && let Ok(d) = weekday.parse::<usize>()
            && d <= 7
        {
            const NAMES: [&str; 7] = [
                "Sunday",
                "Monday",
                "Tuesday",
                "Wednesday",
                "Thursday",
                "Friday",
                "Saturday",
            ];
            return format!("Every {} at {time}", NAMES[d % 7]);
        }
    }
    if let Some(m) = m_num
        && hour == "*"
        && day == "*"
        && month == "*"
        && weekday == "*"
    {
        return format!("Every hour at :{m:02}");
    }
    if let Some(m) = m_num
        && let Some(step) = hour.strip_prefix("*/")
        && step.bytes().all(|b| b.is_ascii_digit())
        && !step.is_empty()
        && day == "*"
        && month == "*"
        && weekday == "*"
    {
        return format!("Every {step} hours at :{m:02}");
    }
    expression.to_string()
}
