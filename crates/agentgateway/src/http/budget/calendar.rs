use anyhow::Context;
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, NaiveTime, TimeDelta, Utc};
use chrono_tz::Tz;

use crate::{apply, schema_de};

#[apply(schema_de!)]
#[derive(Copy, PartialEq, Eq)]
pub enum CalendarPeriod {
	Day,
	Week,
	Month,
}

pub(super) fn calendar_window(
	now: DateTime<Utc>,
	period: CalendarPeriod,
	time_zone: Tz,
) -> anyhow::Result<(DateTime<Utc>, DateTime<Utc>)> {
	let today = now.with_timezone(&time_zone).date_naive();
	let (first_day, next_first_day) = match period {
		CalendarPeriod::Day => (Some(today), today.checked_add_days(Days::new(1))),
		CalendarPeriod::Week => {
			let monday = today.checked_sub_days(Days::new(today.weekday().num_days_from_monday().into()));
			(
				monday,
				monday.and_then(|day| day.checked_add_days(Days::new(7))),
			)
		},
		CalendarPeriod::Month => {
			let first = today.with_day(1);
			(
				first,
				first.and_then(|day| day.checked_add_months(Months::new(1))),
			)
		},
	};
	let first_day = first_day.context("budget calendar window is out of range")?;
	let next_first_day = next_first_day.context("budget calendar window is out of range")?;
	Ok((
		start_of_day(first_day, time_zone)?,
		start_of_day(next_first_day, time_zone)?,
	))
}

fn start_of_day(date: NaiveDate, time_zone: Tz) -> anyhow::Result<DateTime<Utc>> {
	let midnight = date.and_time(NaiveTime::MIN);
	(0..=48 * 4)
		.find_map(|quarter_hours| {
			(midnight + TimeDelta::minutes(15 * quarter_hours))
				.and_local_timezone(time_zone)
				.earliest()
		})
		.map(|start| start.with_timezone(&Utc))
		.context("failed to find the start of a budget calendar day")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn utc(value: &str) -> DateTime<Utc> {
		value.parse().unwrap()
	}

	#[test]
	fn windows_follow_the_calendar_in_the_time_zone() {
		use CalendarPeriod::*;
		use chrono_tz::{America, Asia, UTC};

		let cases = [
			(
				"month",
				Month,
				UTC,
				"2026-12-10T12:00:00Z",
				"2026-12-01T00:00:00Z",
				"2027-01-01T00:00:00Z",
			),
			(
				"leap February",
				Month,
				UTC,
				"2028-02-29T23:59:59Z",
				"2028-02-01T00:00:00Z",
				"2028-03-01T00:00:00Z",
			),
			(
				"boundary belongs to the new month",
				Month,
				UTC,
				"2027-01-01T00:00:00Z",
				"2027-01-01T00:00:00Z",
				"2027-02-01T00:00:00Z",
			),
			(
				"already January in Karachi",
				Month,
				Asia::Karachi,
				"2026-12-31T20:00:00Z",
				"2026-12-31T19:00:00Z",
				"2027-01-31T19:00:00Z",
			),
			(
				"week starts on Monday",
				Week,
				UTC,
				"2026-12-13T23:00:00Z",
				"2026-12-07T00:00:00Z",
				"2026-12-14T00:00:00Z",
			),
			(
				"23 hour day",
				Day,
				America::New_York,
				"2026-03-08T12:00:00Z",
				"2026-03-08T05:00:00Z",
				"2026-03-09T04:00:00Z",
			),
			(
				"skipped midnight",
				Day,
				America::Santiago,
				"2026-09-06T12:00:00Z",
				"2026-09-06T04:00:00Z",
				"2026-09-07T03:00:00Z",
			),
			(
				"repeated midnight",
				Day,
				America::Havana,
				"2026-11-01T12:00:00Z",
				"2026-11-01T04:00:00Z",
				"2026-11-02T05:00:00Z",
			),
		];
		for (name, period, time_zone, now, start, end) in cases {
			assert_eq!(
				calendar_window(utc(now), period, time_zone).unwrap(),
				(utc(start), utc(end)),
				"{name}"
			);
		}
	}
}
