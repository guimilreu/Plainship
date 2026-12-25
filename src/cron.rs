//! When something repeats, in the five fields that cron made common. All of it
//! is in UTC.

use crate::{
    backups::civil,
    error::{Error, Result},
};

const MINUTE: i64 = 60;
const DAY: i64 = 86_400;
/// The 29th of February can be eight years away, when a century is between.
const FURTHEST: i64 = 8 * 366;
const MAX_LENGTH: usize = 200;

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// Each field is a set of numbers, with one bit for each.
#[derive(Debug, Clone, PartialEq)]
pub struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    /// `L`, the last day of the month, whichever that is.
    last_day: bool,
    months: u64,
    /// From Sunday, which is 0.
    weekdays: u64,
    /// With a choice in both, cron takes the days that match either one.
    either_day: bool,
}

struct Field {
    name: &'static str,
    min: u32,
    max: u32,
    /// What can be written instead of a number. The first one is `min`.
    names: &'static [&'static str],
}

impl Cron {
    pub fn parse(text: &str) -> Result<Self> {
        let fields: Vec<&str> = text.split_ascii_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields[..] else {
            return Err(Error::Invalid(
                "Write five fields: minute, hour, day, month, and weekday. For example, “0 9 * * \
                 1” is every Monday at 9:00."
                    .into(),
            ));
        };
        if text.len() > MAX_LENGTH {
            return Err(Error::Invalid("That schedule is too long.".into()));
        }
        let field = |text, name, min, max, names| {
            let field = Field {
                name,
                min,
                max,
                names,
            };
            field.parse(text)
        };
        let numbered: Vec<&str> = days
            .split(',')
            .filter(|part| !part.eq_ignore_ascii_case("l"))
            .collect();
        let last_day = numbered.len() < days.split(',').count();
        let numbered = numbered.join(",");
        let weekdays_set = field(weekdays, "weekday", 0, 7, &WEEKDAYS)?;
        let cron = Self {
            minutes: field(minutes, "minute", 0, 59, &[])?,
            hours: field(hours, "hour", 0, 23, &[])?,
            days: if numbered.is_empty() {
                0
            } else {
                field(&numbered, "day", 1, 31, &[])?
            },
            last_day,
            months: field(months, "month", 1, 12, &MONTHS)?,
            // Sunday is 7 too.
            weekdays: (weekdays_set | weekdays_set >> 7) & 0x7f,
            either_day: !days.starts_with('*') && !weekdays.starts_with('*'),
        };
        if cron.next(0).is_none() {
            return Err(Error::Invalid("No day is ever like that.".into()));
        }
        Ok(cron)
    }

    /// The first moment after another one, both in seconds.
    pub fn next(&self, after: i64) -> Option<i64> {
        let start = (after.div_euclid(MINUTE) + 1) * MINUTE;
        let today = start.div_euclid(DAY);
        (today..=today + FURTHEST)
            .filter(|day| self.has_day(*day))
            .find_map(|day| {
                let first = (start - day * DAY).max(0) / MINUTE;
                (first..DAY / MINUTE)
                    .find(|minute| has(self.hours, minute / 60) && has(self.minutes, minute % 60))
                    .map(|minute| day * DAY + minute * MINUTE)
            })
    }

    fn has_day(&self, days: i64) -> bool {
        let (_, month, day) = civil(days);
        let is_last = civil(days + 1).2 == 1;
        let by_number = has(self.days, day) || (self.last_day && is_last);
        // 1970 began on a Thursday.
        let by_weekday = has(self.weekdays, (days + 4).rem_euclid(7));
        has(self.months, month)
            && if self.either_day {
                by_number || by_weekday
            } else {
                by_number && by_weekday
            }
    }
}

fn has(set: u64, number: i64) -> bool {
    set >> number & 1 == 1
}

impl Field {
    fn parse(&self, text: &str) -> Result<u64> {
        let mut set = 0;
        for part in text.split(',') {
            let wrong = || Error::Invalid(format!("“{part}” does not work for the {}.", self.name));
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, Some(number(step).ok_or_else(wrong)?)),
                None => (part, None),
            };
            let (first, last) = if range == "*" {
                (self.min, self.max)
            } else if let Some((first, last)) = range.split_once('-') {
                let value = |text| self.value(text).ok_or_else(wrong);
                (value(first)?, value(last)?)
            } else {
                let first = self.value(range).ok_or_else(wrong)?;
                // `5/15` means from 5 on.
                (first, if step.is_some() { self.max } else { first })
            };
            let step = step.unwrap_or(1);
            if first > last || step == 0 {
                return Err(wrong());
            }
            for value in (first..=last).step_by(step as usize) {
                set |= 1_u64 << value;
            }
        }
        Ok(set)
    }

    fn value(&self, text: &str) -> Option<u32> {
        let named = self.names.iter().position(|n| n.eq_ignore_ascii_case(text));
        let value = match named {
            Some(position) => self.min + position as u32,
            None => number(text)?,
        };
        (self.min..=self.max).contains(&value).then_some(value)
    }
}

/// `parse` alone would also take `+5`.
fn number(text: &str) -> Option<u32> {
    let is_number = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|_| is_number)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Midnight of the 24th of December of 2026, a Thursday.
    const TODAY: i64 = 1_798_070_400;
    const HOUR: i64 = 3600;

    fn next(cron: &str, after: i64) -> i64 {
        Cron::parse(cron).unwrap().next(after).unwrap()
    }

    #[test]
    fn the_next_time_is_the_right_one() {
        for (cron, after, expected) in [
            ("* * * * *", TODAY, TODAY + 60),
            ("* * * * *", TODAY + 59, TODAY + 60),
            ("*/15 * * * *", TODAY + 15 * 60, TODAY + 30 * 60),
            ("5/20 * * * *", TODAY + 26 * 60, TODAY + 45 * 60),
            ("30 * * * *", TODAY + 31 * 60, TODAY + HOUR + 30 * 60),
            ("0 9 * * *", TODAY, TODAY + 9 * HOUR),
            // Never the same moment again.
            ("0 9 * * *", TODAY + 9 * HOUR, TODAY + DAY + 9 * HOUR),
            ("0 9,17 * * *", TODAY + 10 * HOUR, TODAY + 17 * HOUR),
            ("0 0 * * 1", TODAY, TODAY + 4 * DAY),
            ("0 0 * * MON-WED", TODAY, TODAY + 4 * DAY),
            ("0 0 * * 0", TODAY, TODAY + 3 * DAY),
            ("0 0 * * 7", TODAY, TODAY + 3 * DAY),
            ("0 0 * * 5-7", TODAY + DAY, TODAY + 2 * DAY),
            ("0 0 1 * *", TODAY, TODAY + 8 * DAY),
            ("0 0 1 jan *", TODAY, TODAY + 8 * DAY),
            ("0 0 L * *", TODAY, TODAY + 7 * DAY),
            ("0 0 l 2 *", TODAY, TODAY + 66 * DAY),
            // Either the 1st or a Saturday, but both with a star in one.
            ("0 0 1 * 6", TODAY, TODAY + 2 * DAY),
            ("0 0 */31 * 5", TODAY, TODAY + 8 * DAY),
            // 2028 is the next year with that day.
            ("0 0 29 2 *", TODAY, TODAY + 432 * DAY),
        ] {
            assert_eq!(next(cron, after), expected, "{cron} after {after}");
        }
        // 2100 has no such day.
        let from_2096 = 3_981_312_000 + 60 * DAY;
        assert!(next("0 0 29 2 *", from_2096) > from_2096 + 7 * 365 * DAY);
    }

    #[test]
    fn what_is_not_a_schedule_is_refused() {
        for text in [
            "",
            "* * * *",
            "* * * * * *",
            "@daily",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "+5 * * * *",
            "1, * * * *",
            "1--2 * * * *",
            "*/ * * * *",
            "* * * * someday",
            "0 0 30 2 *",
            "99999999999 * * * *",
            "L * * * *",
        ] {
            assert!(Cron::parse(text).is_err(), "{text}");
        }
        assert!(Cron::parse(&format!("{} * * * *", ["1"; 200].join(","))).is_err());
    }
}
