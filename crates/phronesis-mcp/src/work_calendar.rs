//! Opt-in work calendar, `.phronesis/work-calendar.json`.
//!
//! It sets a project's work hours, time zone and days off, and whether
//! commits are allowed only during those hours or only outside them. It can
//! also name windows in which nothing is released. The `chronology` pack
//! reads the result through `commits_closed_now` and `release_freeze_now`.
//!
//! Without the file the machine-clock facts are unchanged and neither fact
//! is asserted. Only listed dates are days off: a new year never inherits
//! last year's holidays.
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use chrono::{
    DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, Timelike, Utc, Weekday,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::clock_facts::{ClockFact, facts_for};

const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Error)]
pub enum CalendarError {
    #[error("work-calendar.json: {0}")]
    Io(#[from] std::io::Error),
    #[error("work-calendar.json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("work-calendar.json exceeds 64 KiB")]
    TooLarge,
    #[error("work-calendar.json: unsupported version {0}; expected 1")]
    Version(u8),
    #[error("work-calendar.json: unknown timezone {0}; use an IANA name or \"local\"")]
    Timezone(String),
    #[error("work-calendar.json: invalid time {0}; expected HH:MM from 00:00 to 24:00")]
    Time(String),
    #[error("work-calendar.json: a window must end after it starts ({0} to {1})")]
    Hours(String, String),
    #[error("work-calendar.json: invalid ISO date {0}; expected YYYY-MM-DD")]
    Date(String),
    #[error("work-calendar.json: holiday {0} is outside holiday_years")]
    Year(String),
}

/// What the `chronology` rules do with a command they match.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    #[default]
    Block,
    Warn,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Warn => "warn",
        }
    }
}

/// When commits and pushes are allowed. A day off has no work hours, so it is
/// open all day under `OutsideWorkHours` and closed all day under
/// `DuringWorkHours`.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AllowCommits {
    DuringWorkHours,
    #[default]
    OutsideWorkHours,
    Anytime,
}

/// A time window on each of the listed weekdays.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    days: Vec<Weekday>,
    start: String,
    end: String,
}

impl Window {
    /// Monday to Friday, 09:00 to 17:00.
    fn office_hours() -> Self {
        Self {
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ],
            start: "09:00".to_owned(),
            end: "17:00".to_owned(),
        }
    }

    /// True when `at` falls in the window; the end is exclusive.
    fn contains(&self, at: NaiveDateTime) -> Result<bool, CalendarError> {
        let (start, end) = (minute_of_day(&self.start)?, minute_of_day(&self.end)?);
        if start >= end {
            return Err(CalendarError::Hours(self.start.clone(), self.end.clone()));
        }
        let minute = at.hour() * 60 + at.minute();
        Ok(self.days.contains(&at.weekday()) && (start..end).contains(&minute))
    }

    /// The window in words, such as `Mon, Tue 09:00-17:00 Europe/Lisbon`.
    fn describe(&self, timezone: &str) -> String {
        let days: Vec<String> = self.days.iter().map(Weekday::to_string).collect();
        format!("{} {}-{} {timezone}", days.join(", "), self.start, self.end)
    }
}

fn minute_of_day(text: &str) -> Result<u32, CalendarError> {
    let invalid = || CalendarError::Time(text.to_owned());
    let (hour, minute) = text.split_once(':').ok_or_else(invalid)?;
    let digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return Err(invalid());
    }
    let hour: u32 = hour.parse().map_err(|_| invalid())?;
    let minute: u32 = minute.parse().map_err(|_| invalid())?;
    let total = hour * 60 + minute;
    if minute > 59 || total > 24 * 60 {
        return Err(invalid());
    }
    Ok(total)
}

enum Zone {
    /// The machine's own time zone.
    Local,
    Named(chrono_tz::Tz),
}

impl Zone {
    fn at(&self, now: DateTime<Utc>) -> NaiveDateTime {
        match self {
            Self::Local => now.with_timezone(&Local).naive_local(),
            Self::Named(zone) => now.with_timezone(zone).naive_local(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Calendar {
    version: u8,
    timezone: String,
    #[serde(default = "Window::office_hours")]
    work_hours: Window,
    #[serde(default)]
    allow_commits: AllowCommits,
    #[serde(default)]
    when_not_allowed: Action,
    #[serde(default)]
    release_freeze: Vec<Window>,
    #[serde(default)]
    during_release_freeze: Action,
    #[serde(default)]
    holiday_years: Vec<i32>,
    // The aliases keep calendars written before the pack existed loading.
    #[serde(default, alias = "company_holidays")]
    holidays: BTreeMap<String, String>,
    #[serde(default, alias = "personal_vacation")]
    days_off: BTreeMap<String, String>,
    #[serde(default, rename = "source_url")]
    _source_url: Option<String>,
}

impl Calendar {
    fn load(path: &Path) -> Result<Self, CalendarError> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(CalendarError::TooLarge);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// The release freeze that applies at `local`, if any. Days off do not
    /// lift a freeze. Every window
    /// is checked, so an invalid one is reported on any day.
    fn freeze_at(&self, local: NaiveDateTime) -> Result<Option<&Window>, CalendarError> {
        let mut frozen = None;
        for window in &self.release_freeze {
            if window.contains(local)? {
                frozen = frozen.or(Some(window));
            }
        }
        Ok(frozen)
    }

    /// Why commits are not allowed at a time that is `in_hours` or not, on a
    /// listed day off or not. `None` when they are allowed.
    fn commits_closed(&self, in_hours: bool, day_off: bool) -> Option<String> {
        let working = in_hours && !day_off;
        let allowed = match self.allow_commits {
            AllowCommits::Anytime => return None,
            AllowCommits::OutsideWorkHours if working => "outside",
            AllowCommits::DuringWorkHours if !working => "during",
            _ => return None,
        };
        let mut reason = format!("allowed only {allowed} work hours");
        if !self.work_hours.days.is_empty() {
            reason += &format!(", {}", self.work_hours.describe(&self.timezone));
        }
        if day_off {
            reason += "; today is a day off";
        }
        Some(reason)
    }

    /// The first minute after `local` with no freeze, looking a week ahead.
    fn freeze_end(&self, local: NaiveDateTime) -> Result<Option<NaiveDateTime>, CalendarError> {
        let mut time = local;
        while let Some(window) = self.freeze_at(time)? {
            let end = minute_of_day(&window.end)?;
            time = time.date().and_time(chrono::NaiveTime::MIN) + Duration::minutes(end.into());
            if time - local > Duration::days(7) {
                return Ok(None);
            }
        }
        Ok((time != local).then_some(time))
    }

    fn validate(&self) -> Result<Zone, CalendarError> {
        if self.version != 1 {
            return Err(CalendarError::Version(self.version));
        }
        let zone = if self.timezone == "local" {
            Zone::Local
        } else {
            Zone::Named(
                self.timezone
                    .parse()
                    .map_err(|_| CalendarError::Timezone(self.timezone.clone()))?,
            )
        };
        for (dates, in_listed_years) in [(&self.holidays, true), (&self.days_off, false)] {
            for text in dates.keys() {
                let date = NaiveDate::parse_from_str(text, "%Y-%m-%d")
                    .map_err(|_| CalendarError::Date(text.clone()))?;
                if date.format("%Y-%m-%d").to_string() != *text {
                    return Err(CalendarError::Date(text.clone()));
                }
                if in_listed_years && !self.holiday_years.contains(&date.year()) {
                    return Err(CalendarError::Year(text.clone()));
                }
            }
        }
        Ok(zone)
    }
}

/// Read one UTC instant, then interpret it in the configured calendar zone.
pub fn now(root: &Path) -> Result<Vec<ClockFact>, CalendarError> {
    facts_at(root, Utc::now())
}

/// Deterministic entry point for clock and hook regression tests.
pub fn facts_at(root: &Path, now: DateTime<Utc>) -> Result<Vec<ClockFact>, CalendarError> {
    let calendar = match Calendar::load(&root.join(".phronesis/work-calendar.json")) {
        Ok(calendar) => calendar,
        Err(CalendarError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            let local = now.with_timezone(&Local);
            return Ok(facts_for(local.weekday(), local.hour()));
        }
        Err(error) => return Err(error),
    };
    let local = calendar.validate()?.at(now);
    let in_hours = calendar.work_hours.contains(local)?;
    let date = local.format("%Y-%m-%d").to_string();
    let day_off = calendar
        .holidays
        .get(&date)
        .map(|label| ("holiday", label))
        .or_else(|| calendar.days_off.get(&date).map(|label| ("day_off", label)));
    let working = day_off.is_none() && in_hours;

    let mut facts = facts_for(local.weekday(), local.hour());
    for fact in &mut facts {
        if fact.predicate == "business_hours_local" {
            fact.args = vec![working.to_string()];
        }
    }
    if let Some(reason) = calendar.commits_closed(in_hours, day_off.is_some()) {
        facts.push(ClockFact {
            predicate: "commits_closed_now",
            args: vec![calendar.when_not_allowed.as_str().to_owned(), reason],
        });
    }
    if let Some(window) = calendar.freeze_at(local)? {
        facts.push(ClockFact {
            predicate: "release_freeze_now",
            args: vec![
                calendar.during_release_freeze.as_str().to_owned(),
                window.describe(&calendar.timezone),
            ],
        });
    }
    if let Some((kind, label)) = day_off {
        facts.push(ClockFact {
            predicate: "work_calendar_day_off",
            args: vec![date, kind.to_owned(), label.clone()],
        });
    }
    // A calendar that lists no holiday years has no holiday list to go stale.
    let stale =
        !calendar.holiday_years.is_empty() && !calendar.holiday_years.contains(&local.year());
    facts.push(ClockFact {
        predicate: "work_calendar_status",
        args: vec![
            if stale {
                "unconfigured_year"
            } else {
                "current"
            }
            .to_owned(),
        ],
    });
    Ok(facts)
}

/// Whether a release may go out, for callers with no hook, such as CI.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ReleaseCheck {
    /// False only in a freeze set to `block`.
    pub allowed: bool,
    /// What was decided and why, on one line.
    pub reason: String,
    /// The calendar's `timezone`; the times here are in it.
    pub timezone: String,
    /// The time that was checked.
    pub at: NaiveDateTime,
    /// The freeze window that applies, such as `12:00-24:00`.
    pub freeze: Option<String>,
    /// When the freeze ends. Windows that touch count as one freeze. `None`
    /// when no freeze applies, or when the windows leave no gap in a week.
    pub until: Option<NaiveDateTime>,
}

/// Check the calendar at `path` at the instant `now`. Unlike the hooks, a
/// missing calendar is an error: a gate that finds no schedule must not pass.
pub fn check_release(path: &Path, now: DateTime<Utc>) -> Result<ReleaseCheck, CalendarError> {
    let calendar = Calendar::load(path)?;
    let at = calendar.validate()?.at(now);
    let zone = &calendar.timezone;
    let day = |time: NaiveDateTime| time.format("%a %Y-%m-%d %H:%M");
    let window = calendar.freeze_at(at)?;
    let until = calendar.freeze_end(at)?;
    let allowed = window.is_none() || matches!(calendar.during_release_freeze, Action::Warn);
    let freeze = window.map(|window| format!("{}-{}", window.start, window.end));
    let reason = match &freeze {
        None => format!("release allowed: no freeze at {} {zone}", day(at)),
        Some(freeze) => {
            let verdict = if allowed {
                "release allowed with a warning"
            } else {
                "release held"
            };
            let end = until.map_or_else(
                || "with no end in the next week".to_owned(),
                |until| format!("until {}", day(until)),
            );
            format!(
                "{verdict}: {} is in the release freeze {freeze}, {end} ({zone})",
                day(at)
            )
        }
    };
    Ok(ReleaseCheck {
        allowed,
        reason,
        timezone: zone.clone(),
        at,
        freeze,
        until,
    })
}

/// An invalid calendar must remain repairable through a governed file edit.
/// All other rules still evaluate; only this clock source falls back while
/// repairing the exact calendar file, never an arbitrary source path.
pub(crate) fn is_repair_target(root: &Path, file_path: &str) -> bool {
    if file_path.is_empty() {
        return false;
    }
    let target = Path::new(file_path);
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        root.join(target)
    };
    let calendar_path = root.join(".phronesis/work-calendar.json");
    if std::fs::symlink_metadata(&calendar_path).map_or(true, |meta| !meta.is_file()) {
        return false;
    }
    let Ok(canonical_root) = root.canonicalize() else {
        return false;
    };
    if !calendar_path
        .canonicalize()
        .is_ok_and(|path| path.starts_with(&canonical_root))
    {
        return false;
    }
    match (
        target.canonicalize(),
        root.join(".phronesis/work-calendar.json").canonicalize(),
    ) {
        (Ok(target), Ok(calendar)) => target == calendar,
        _ => false,
    }
}
