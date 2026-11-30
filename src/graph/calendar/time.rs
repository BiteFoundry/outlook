use anyhow::{bail, Context, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};

use super::wire::GraphCalendarEvent;

/// Normalises a Graph `dateTimeTimeZone.dateTime` value for a timed event into RFC3339 UTC.
///
/// Graph returns offset-less values (`2026-11-23T05:00:00.0000000`) when the request carries
/// `Prefer: outlook.timezone="UTC"`. Every consumer parses RFC3339, so the offset is made explicit here.
/// All-day values are floating dates and are never shifted; values in a non-UTC zone are left as they are.
pub(crate) fn normalize_graph_event_time(raw: &str, time_zone: &str, is_all_day: bool) -> String {
    if is_all_day || DateTime::parse_from_rfc3339(raw).is_ok() {
        return raw.to_string();
    }
    let zone = time_zone.trim();
    let is_utc =
        zone.is_empty() || zone.eq_ignore_ascii_case("UTC") || zone.eq_ignore_ascii_case("Etc/UTC");
    if !is_utc {
        return raw.to_string();
    }
    match NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f") {
        Ok(naive) => naive.and_utc().to_rfc3339_opts(SecondsFormat::AutoSi, true),
        Err(_) => raw.to_string(),
    }
}

pub(crate) enum CalendarEditTime {
    Date(NaiveDate),
    WallClock(NaiveDateTime),
    Instant(DateTime<Utc>),
}

impl CalendarEditTime {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        if let Ok(value) = DateTime::parse_from_rfc3339(raw) {
            return Ok(Self::Instant(value.with_timezone(&Utc)));
        }
        if let Ok(value) = raw.parse::<NaiveDate>() {
            return Ok(Self::Date(value));
        }
        for format in [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%d %H:%M:%S",
            "%Y-%m-%d_%H:%M:%S",
            "%Y-%m-%d %H:%M",
            "%Y-%m-%d_%H:%M",
        ] {
            if let Ok(value) = NaiveDateTime::parse_from_str(raw, format) {
                return Ok(Self::WallClock(value));
            }
        }
        bail!("Invalid event time '{raw}'. Use RFC3339, local YYYY-MM-DDTHH:MM, or YYYY-MM-DD for all-day events.")
    }

    pub(super) fn graph_value(
        &self,
        event: &GraphCalendarEvent,
        start: bool,
    ) -> Result<serde_json::Value> {
        let (origin, current) = if start {
            (&event.original_start_zone, &event.start)
        } else {
            (&event.original_end_zone, &event.end)
        };
        let event_zone = origin
            .as_deref()
            .or_else(|| current.as_ref()?.time_zone.as_deref())
            .filter(|zone| !zone.is_empty() && *zone != "tzone://Microsoft/Custom");
        let all_day = event.is_all_day.unwrap_or(false);
        let date_time;
        let zone = match self {
            Self::Date(date) if all_day => {
                date_time = format!("{date}T00:00:00");
                event_zone.context("Outlook did not return a supported all-day event time zone.")?
            }
            Self::WallClock(time) if !all_day => {
                date_time = time.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
                event_zone.context("Outlook did not return a supported event time zone. Use RFC3339 for a single event.")?
            }
            Self::Instant(time) if !all_day => {
                if matches!(
                    event.event_type.as_deref(),
                    Some("seriesMaster" | "occurrence" | "exception")
                ) && !matches!(event_zone, Some("UTC" | "Etc/UTC"))
                {
                    bail!("Use local wall-clock times to keep this recurring event in its original time zone.");
                }
                date_time = time.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
                "UTC"
            }
            _ if all_day => bail!("Use YYYY-MM-DD when updating an all-day event."),
            _ => bail!("Use a date and time when updating a timed event."),
        };
        Ok(serde_json::json!({ "dateTime": date_time, "timeZone": zone }))
    }
}

/// IANA name of the machine's time zone, or `UTC` when it cannot be determined (stripped containers).
fn system_time_zone() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .map(|zone| zone.trim().to_string())
        .filter(|zone| !zone.is_empty())
        .unwrap_or_else(|| "UTC".to_string())
}

pub(super) fn is_utc_zone(zone: &str) -> bool {
    zone.eq_ignore_ascii_case("UTC") || zone.eq_ignore_ascii_case("Etc/UTC")
}

/// Resolves `create-event` input into the `(start, end, timeZone)` triple sent to Graph.
///
/// - All-day: `YYYY-MM-DD` for both ends (end exclusive), sent as floating midnights in `time_zone`
///   (or the system zone). Graph rejects all-day events whose boundaries are not midnight.
/// - Timed without `time_zone`: unchanged from 0.3.0 (machine-local or RFC3339 input, sent as a UTC instant).
/// - Timed with `time_zone`: wall-clock input is read in that zone and sent unconverted; RFC3339 input is an
///   exact instant and is sent in UTC. A `Z`-suffixed value is never paired with a non-UTC zone.
pub(crate) fn resolve_new_event_times(
    start: &str,
    end: &str,
    is_all_day: bool,
    time_zone: Option<&str>,
) -> Result<(String, String, Option<String>)> {
    let zone = time_zone.map(str::trim).filter(|zone| !zone.is_empty());

    if is_all_day {
        let parse_date = |raw: &str| {
            raw.trim()
                .parse::<NaiveDate>()
                .ok()
                .context("Use YYYY-MM-DD for --all-day events (end date is exclusive).")
        };
        let start_date = parse_date(start)?;
        let end_date = parse_date(end)?;
        if end_date <= start_date {
            let next_day = start_date.succ_opt().unwrap_or(start_date);
            bail!("All-day end date is exclusive; use {next_day} for a one-day event.");
        }
        let zone = zone.map(str::to_string).unwrap_or_else(system_time_zone);
        return Ok((
            format!("{start_date}T00:00:00"),
            format!("{end_date}T00:00:00"),
            Some(zone),
        ));
    }

    let Some(zone) = zone else {
        return Ok((
            crate::cli::normalize_datetime_iso(start)?,
            crate::cli::normalize_datetime_iso(end)?,
            None,
        ));
    };

    let wall_clock = |time: &CalendarEditTime| match time {
        CalendarEditTime::WallClock(value) => Some(*value),
        CalendarEditTime::Date(date) => date.and_hms_opt(0, 0, 0),
        CalendarEditTime::Instant(_) => None,
    };
    let start_time = CalendarEditTime::parse(start)?;
    let end_time = CalendarEditTime::parse(end)?;
    match (wall_clock(&start_time), wall_clock(&end_time)) {
        (Some(start_wall), Some(end_wall)) => {
            let format = |value: NaiveDateTime| value.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
            Ok((format(start_wall), format(end_wall), Some(zone.to_string())))
        }
        (None, None) => Ok((
            crate::cli::normalize_datetime_iso(start)?,
            crate::cli::normalize_datetime_iso(end)?,
            Some("UTC".to_string()),
        )),
        _ => bail!(
            "With --time-zone, give --start and --end in the same form: both wall-clock (YYYY-MM-DD HH:MM, read in {zone}) or both RFC3339."
        ),
    }
}
