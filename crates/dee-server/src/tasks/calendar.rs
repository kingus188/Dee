use super::*;
use chrono::{DateTime, Datelike, NaiveTime, TimeZone};
use chrono_tz::Tz;

pub(super) fn configure(item: &mut Value, b: &Value, now: i64) -> Api<()> {
    item["text"] = json!(required(&b["text"], 1000)?);
    let repeat = match b.get("everyMinutes") {
        None => 0.,
        Some(v) => v
            .as_f64()
            .filter(|x| *x == 0. || (1.0..=525600.).contains(x))
            .ok_or(INVALID)?,
    };
    item["everyMinutes"] = if repeat == 0. {
        json!(0)
    } else {
        b["everyMinutes"].clone()
    };
    if b["calendar"].is_null() {
        let delay = b["minutesFromNow"]
            .as_f64()
            .filter(|x| (0.25..=525600.).contains(x))
            .ok_or(INVALID)?;
        item["nextAt"] = json!(now + (delay * 60000.).round() as i64);
        if let Some(map) = item.as_object_mut() {
            map.remove("calendar");
        }
    } else {
        if b.get("minutesFromNow").is_some() || repeat != 0. {
            return Err(INVALID);
        }
        let rule = &b["calendar"];
        let mut cal = json!({"time":rule["time"],"timeZone":rule["timeZone"],"kind":rule["kind"]});
        match string(&rule["kind"]) {
            "daily" => {}
            "weekly" => {
                let days = rule["weekdays"].as_array().ok_or(INVALID)?;
                if days.is_empty() || days.len() > 7 {
                    return Err(INVALID);
                }
                let mut sorted: Vec<_> = days.iter().map(number).collect();
                sorted.sort();
                sorted.dedup();
                if sorted.len() != days.len() || sorted.iter().any(|d| !(1..=7).contains(d)) {
                    return Err(INVALID);
                }
                cal["weekdays"] = json!(sorted);
            }
            "monthly" if (1..=31).contains(&number(&rule["monthDay"])) => {
                cal["monthDay"] = rule["monthDay"].clone()
            }
            _ => return Err(INVALID),
        }
        item["nextAt"] = json!(next(&cal, now)?);
        item["calendar"] = cal;
    }
    Ok(())
}

pub(super) fn next(rule: &Value, after: i64) -> Api<i64> {
    let name = string(&rule["timeZone"]);
    let time = string(&rule["time"]);
    if (name != "UTC" && !name.contains('/')) || time.len() != 5 {
        return Err(INVALID);
    }
    let zone: Tz = name.parse().map_err(|_| INVALID)?;
    let clock = NaiveTime::parse_from_str(time, "%H:%M").map_err(|_| INVALID)?;
    if clock.format("%H:%M").to_string() != time {
        return Err(INVALID);
    }
    let start = DateTime::from_timestamp_millis(after)
        .ok_or(INVALID)?
        .with_timezone(&zone)
        .date_naive();
    for day in start.iter_days().take(371) {
        if rule["kind"] == "weekly"
            && !rule["weekdays"]
                .as_array()
                .ok_or(INVALID)?
                .contains(&json!(day.weekday().number_from_monday()))
        {
            continue;
        }
        if rule["kind"] == "monthly" && rule["monthDay"] != day.day() {
            continue;
        }
        // Skip nonexistent local times and use only the first instant of a repeated time.
        if let Some(at) = zone.from_local_datetime(&day.and_time(clock)).earliest()
            && at.timestamp_millis() > after
        {
            return Ok(at.timestamp_millis());
        }
    }
    Err(INVALID)
}

pub(super) fn advance(item: &mut Value, now: i64) -> Sql<()> {
    let at = number(&item["nextAt"]);
    let interval = (item["everyMinutes"].as_f64().unwrap_or_default() * 60000.).round() as i64;
    let next = if !item["calendar"].is_null() {
        Some(next(&item["calendar"], now.max(at)).map_err(|_| rusqlite::Error::InvalidQuery)?)
    } else if interval > 0 {
        Some(at + ((now - at) / interval + 1).max(1) * interval)
    } else {
        None
    };
    item["nextAt"] = json!(next);
    if next.is_some() {
        item["revision"] = json!(number(&item["revision"]) + 1)
    } else {
        item["status"] = json!("completed")
    }
    Ok(())
}
