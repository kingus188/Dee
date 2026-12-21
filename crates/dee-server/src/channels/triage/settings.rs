use super::*;
use chrono::{Datelike, NaiveTime, Timelike};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Settings {
    pub enabled: bool,
    time_zone: String,
    work_days: Vec<u32>,
    work_start: String,
    work_end: String,
    work_interval_minutes: u64,
    off_hours_interval_minutes: u64,
    archive_interval_minutes: u64,
    pub(super) normal_digest_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            time_zone: "Asia/Shanghai".into(),
            work_days: vec![1, 2, 3, 4, 5],
            work_start: "09:00".into(),
            work_end: "18:00".into(),
            work_interval_minutes: 2,
            off_hours_interval_minutes: 15,
            archive_interval_minutes: 30,
            normal_digest_minutes: 30,
        }
    }
}

impl Settings {
    pub(super) fn parse(v: &Value) -> Read<Self> {
        let invalid = || error(400, "请提供完整且有效的 Teams 同步设置");
        let s: Self = serde_json::from_value(v.clone()).map_err(|_| invalid())?;
        if s.time_zone.len() > 100 || s.time_zone.parse::<Tz>().is_err() {
            return Err(error(400, "请输入有效的 IANA 时区"));
        }
        if s.work_days.len() > 7
            || s.work_days
                .iter()
                .enumerate()
                .any(|(i, d)| !(1..=7).contains(d) || s.work_days[..i].contains(d))
        {
            return Err(error(400, "工作日须为不重复的 1–7 整数"));
        }
        let clock = |t: &str| {
            NaiveTime::parse_from_str(t, "%H:%M").is_ok_and(|v| v.format("%H:%M").to_string() == t)
        };
        if !clock(&s.work_start) || !clock(&s.work_end) || s.work_start == s.work_end {
            return Err(error(400, "工作时段须为不同的 HH:mm 时间"));
        }
        if !(1..=60).contains(&s.work_interval_minutes)
            || !(5..=120).contains(&s.off_hours_interval_minutes)
            || !(5..=1440).contains(&s.archive_interval_minutes)
            || !(5..=720).contains(&s.normal_digest_minutes)
            || s.work_interval_minutes
                > s.off_hours_interval_minutes.min(s.archive_interval_minutes)
        {
            return Err(error(
                400,
                "Teams 同步间隔无效，非工作时段和归档间隔不能短于工作时段",
            ));
        }
        Ok(s)
    }

    pub(super) fn delay(&self, at: chrono::DateTime<Utc>, failures: u32) -> Duration {
        let local = at.with_timezone(&self.time_zone.parse::<Tz>().expect("validated time zone"));
        let time = format!("{:02}:{:02}", local.hour(), local.minute());
        let day = local.weekday().number_from_monday();
        let working = if self.work_start < self.work_end {
            self.work_days.contains(&day) && time >= self.work_start && time < self.work_end
        } else {
            (time >= self.work_start && self.work_days.contains(&day))
                || (time < self.work_end && self.work_days.contains(&((day + 5) % 7 + 1)))
        };
        let base = if working {
            self.work_interval_minutes
        } else {
            self.off_hours_interval_minutes
        };
        backoff(base, failures)
    }

    pub(super) fn archive_delay(&self, failures: u32) -> Duration {
        backoff(self.archive_interval_minutes, failures)
    }
}

fn backoff(base: u64, failures: u32) -> Duration {
    Duration::from_secs(60 * base.max((base << failures.min(16)).min(60)))
}

pub(super) fn load(db: &Connection, old: Option<&Connection>) -> Read<Settings> {
    for conn in [Some(db), old].into_iter().flatten() {
        if has_table(conn, "teams_triage_settings")?
            && let Some(raw) = conn
                .query_row(
                    "SELECT value FROM teams_triage_settings WHERE id=1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(failure)?
        {
            return Settings::parse(
                &serde_json::from_str(&raw).map_err(|_| error(500, "Teams 同步设置损坏"))?,
            );
        }
    }
    Ok(Settings::default())
}

pub(super) fn save(db: &Connection, v: &Value) -> Read<Value> {
    let value = json!(Settings::parse(v)?);
    db.execute(
        "INSERT OR REPLACE INTO teams_triage_settings(id,value) VALUES(1,?)",
        [value.to_string()],
    )
    .map_err(failure)?;
    Ok(value)
}
