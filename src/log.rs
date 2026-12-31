use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::verdict::{Judged, Verdict};

/// One run, as a line of the file `--log` names.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct LogRecord {
    /// When the run started.
    pub at: String,
    /// The Git directory, which linked worktrees share.
    pub repository: String,
    pub branch: Option<String>,
    /// Where it ran, relative to the root of the checkout.
    pub directory: String,
    pub head: String,
    pub tests: Vec<LoggedTest>,
    pub exit: i32,
    pub ms: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct LoggedTest {
    pub file: String,
    pub name: String,
    /// None for one that this version does not give.
    #[serde(deserialize_with = "known")]
    pub verdict: Option<Verdict>,
}

fn known<'de, D: Deserializer<'de>>(verdict: D) -> Result<Option<Verdict>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(verdict)?).ok())
}

/// The added tests. Leaves out why a test fails, since the message can hold any value the test uses.
pub fn logged_tests(judged: &[Judged]) -> Vec<LoggedTest> {
    judged
        .iter()
        .filter(|test| test.added)
        .map(|Judged { file, name, verdict, .. }| LoggedTest { file: file.clone(), name: name.clone(), verdict: Some(*verdict) })
        .collect()
}

pub fn append_log(file: &Path, record: &LogRecord) -> io::Result<()> {
    if let Some(directory) = file.parent() {
        fs::create_dir_all(directory)?;
    }
    let line = serde_json::to_string(record)? + "\n";
    OpenOptions::new().append(true).create(true).open(file)?.write_all(line.as_bytes())
}

/// The time in UTC, such as 2026-01-31T01:02:03.004Z.
pub fn iso(time: SystemTime) -> String {
    let ms = time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
    let (days, of_day) = (ms / 86_400_000, ms % 86_400_000);
    // Counts years from March 1 of the year 0, so that a leap day is the last one of its year.
    let shifted = days + 719_468;
    let (era, of_era) = (shifted / 146_097, shifted % 146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let (year, month) = if month < 10 { (year, month + 3) } else { (year + 1, month - 9) };
    let (hours, minutes, seconds) = (of_day / 3_600_000, of_day / 60_000 % 60, of_day / 1000 % 60);
    format!("{:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{:03}Z", era * 400 + year, ms % 1000)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn writes_a_time() {
        for (ms, written) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_399_999, "2000-02-28T23:59:59.999Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
            (951_868_800_000, "2000-03-01T00:00:00.000Z"),
            (1_798_675_200_123, "2026-12-31T00:00:00.123Z"),
            (4_102_444_800_000, "2100-01-01T00:00:00.000Z"),
        ] {
            assert_eq!(iso(UNIX_EPOCH + Duration::from_millis(ms)), written);
        }
    }
}
