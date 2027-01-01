//! `phr-mcp chronology`: ask the work calendar outside a hook.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use phronesis_mcp::work_calendar::check_release;

#[derive(clap::Subcommand, Debug)]
pub(super) enum ChronologyCmd {
    /// Ask whether a release may go out now, for CI jobs that no hook sees.
    /// Exits 0 when allowed, 3 when a release freeze holds it, and 2 when it
    /// cannot decide because the calendar is missing or invalid.
    CheckRelease {
        /// Calendar file to read.
        #[arg(long, default_value = ".phronesis/work-calendar.json")]
        calendar: PathBuf,
        /// Check this RFC 3339 time instead of now, e.g. `2030-06-14T15:00:00+02:00`.
        #[arg(long, value_name = "TIME")]
        at: Option<DateTime<Utc>>,
        /// Emit JSON instead of one line.
        #[arg(long)]
        json: bool,
    },
}

/// Exit code for a release that the schedule holds.
const HELD: i32 = 3;

pub(super) fn handle_chronology(cmd: ChronologyCmd) -> anyhow::Result<()> {
    let ChronologyCmd::CheckRelease { calendar, at, json } = cmd;
    match check_release(&calendar, at.unwrap_or_else(Utc::now)) {
        Ok(check) => {
            if json {
                println!("{}", serde_json::to_string(&check)?);
            } else {
                println!("{}", check.reason);
            }
            if !check.allowed {
                // Not 1: a caller that lets a held release end green must not
                // mistake an ordinary failure for one.
                std::process::exit(HELD);
            }
            Ok(())
        }
        Err(error) => {
            eprintln!("cannot check {}: {error}", calendar.display());
            std::process::exit(2);
        }
    }
}
