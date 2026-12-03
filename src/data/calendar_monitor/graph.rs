//! The two Graph reads of the calendar monitor, and the parsing of what they
//! return. Both ask for exactly [`SELECT`]: ids, instants and flags. No
//! subject, location, attendees or body is ever requested, so none can reach
//! this code.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::mother::notices::calendar_source::{valid_graph_id, CalendarInstance};

/// The `$select` of both reads.
pub const SELECT: &str = "id,seriesMasterId,type,start,end,isCancelled,responseStatus,isAllDay";

/// `[start, end)` of the upcoming read, as a Graph path.
pub fn upcoming_path(start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    format!(
        "/me/calendarView?startDateTime={}&endDateTime={}&$select={SELECT}&$top=100",
        fmt(start),
        fmt(end)
    )
}

/// The instances of series `series_id` in `[start, end)`, as a Graph path
/// (the id percent-encoded).
pub fn series_path(series_id: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    format!(
        "/me/events/{}/instances?startDateTime={}&endDateTime={}&$select={SELECT}&$top=100",
        encode(series_id),
        fmt(start),
        fmt(end)
    )
}

fn fmt(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphInstance {
    id: Option<String>,
    series_master_id: Option<String>,
    start: Option<GraphDateTime>,
    end: Option<GraphDateTime>,
    is_cancelled: Option<bool>,
    response_status: Option<GraphResponse>,
    is_all_day: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphDateTime {
    date_time: Option<String>,
    time_zone: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphResponse {
    response: Option<String>,
}

/// Why an instance is left out (counted, never logged by value).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    BadId,
    BadTime,
    NotUtc,
}

fn parse_utc(d: Option<&GraphDateTime>) -> Result<DateTime<Utc>, Skip> {
    let d = d.ok_or(Skip::BadTime)?;
    if d.time_zone.as_deref() != Some("UTC") {
        return Err(Skip::NotUtc);
    }
    let raw = d.date_time.as_deref().ok_or(Skip::BadTime)?;
    let clean = raw.trim_end_matches('Z').split('.').next().unwrap_or(raw);
    DateTime::parse_from_rfc3339(&format!("{clean}Z"))
        .map(|t| t.with_timezone(&Utc))
        .map_err(|_| Skip::BadTime)
}

/// One Graph instance as a [`CalendarInstance`].
pub fn instance_of(g: &GraphInstance) -> Result<CalendarInstance, Skip> {
    let instance_id =
        g.id.as_deref()
            .filter(|i| valid_graph_id(i))
            .ok_or(Skip::BadId)?;
    let series_id = match g.series_master_id.as_deref() {
        None => None,
        Some(s) if valid_graph_id(s) => Some(s.to_owned()),
        Some(_) => return Err(Skip::BadId),
    };
    let start = parse_utc(g.start.as_ref())?;
    let end = parse_utc(g.end.as_ref())?;
    Ok(CalendarInstance {
        series_id,
        instance_id: instance_id.to_owned(),
        start_ms: start.timestamp_millis(),
        end_ms: end.timestamp_millis(),
        cancelled: g.is_cancelled == Some(true),
        declined: g
            .response_status
            .as_ref()
            .and_then(|r| r.response.as_deref())
            == Some("declined"),
        all_day: g.is_all_day == Some(true),
    })
}

/// Parse every raw page item; returns the instances with the number skipped.
/// An item that does not even deserialize (a number where a time object
/// belongs, say) is counted with the ones [`instance_of`] rejects.
pub fn instances_of_values(raw: &[serde_json::Value]) -> (Vec<CalendarInstance>, usize) {
    let mut skipped = 0;
    let out = raw
        .iter()
        .filter_map(|v| {
            let parsed = serde_json::from_value::<GraphInstance>(v.clone())
                .ok()
                .and_then(|g| instance_of(&g).ok());
            if parsed.is_none() {
                skipped += 1;
            }
            parsed
        })
        .collect();
    (out, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(v: serde_json::Value) -> Result<CalendarInstance, Skip> {
        instance_of(&serde_json::from_value::<GraphInstance>(v).unwrap())
    }

    fn base(extra: serde_json::Value) -> serde_json::Value {
        let mut v = json!({
            "id": "AAMkInst1=",
            "type": "occurrence",
            "seriesMasterId": "AAMkSeries+/=_-",
            "start": {"dateTime": "2026-10-20T15:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-10-20T15:30:00.0000000", "timeZone": "UTC"},
            "isCancelled": false,
            "isAllDay": false,
            "responseStatus": {"response": "accepted", "time": "0001-01-01T00:00:00Z"}
        });
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        v
    }

    #[test]
    fn an_occurrence_and_an_exception_carry_their_series() {
        for ty in ["occurrence", "exception"] {
            let i = one(base(json!({"type": ty}))).unwrap();
            assert_eq!(i.series_id.as_deref(), Some("AAMkSeries+/=_-"));
            assert_eq!(i.instance_id, "AAMkInst1=");
            assert_eq!(i.start_ms, 1_792_508_400_000);
            assert_eq!(i.end_ms - i.start_ms, 30 * 60_000);
            assert!(!i.cancelled && !i.declined && !i.all_day);
        }
    }

    #[test]
    fn a_single_instance_has_no_series() {
        let i = one(base(
            json!({"type": "singleInstance", "seriesMasterId": null}),
        ))
        .unwrap();
        assert_eq!(i.series_id, None);
    }

    #[test]
    fn cancelled_declined_and_all_day_are_flags() {
        assert!(one(base(json!({"isCancelled": true}))).unwrap().cancelled);
        assert!(
            one(base(json!({"responseStatus": {"response": "declined"}})))
                .unwrap()
                .declined
        );
        assert!(one(base(json!({"isAllDay": true}))).unwrap().all_day);
    }

    #[test]
    fn a_non_utc_zone_a_bad_time_and_a_bad_id_are_skipped() {
        let local = json!({"start": {"dateTime": "2026-10-20T10:00:00.0000000", "timeZone": "Central Standard Time"}});
        assert_eq!(one(base(local)), Err(Skip::NotUtc));
        let bad = json!({"end": {"dateTime": "soon", "timeZone": "UTC"}});
        assert_eq!(one(base(bad)), Err(Skip::BadTime));
        assert_eq!(one(base(json!({"start": null}))), Err(Skip::BadTime));
        assert_eq!(one(base(json!({"id": "a b"}))), Err(Skip::BadId));
        assert_eq!(one(base(json!({"id": null}))), Err(Skip::BadId));
        assert_eq!(
            one(base(json!({"seriesMasterId": "x\"y"}))),
            Err(Skip::BadId)
        );
    }

    #[test]
    fn the_select_asks_for_no_title_location_attendees_or_body() {
        let t = Utc::now();
        for path in [upcoming_path(t, t), series_path("A+/=", t, t)] {
            let select = path
                .split("$select=")
                .nth(1)
                .unwrap()
                .split('&')
                .next()
                .unwrap();
            assert_eq!(select, SELECT);
            for banned in ["subject", "location", "attendees", "body", "organizer"] {
                assert!(!path.contains(banned), "{banned}");
            }
        }
        assert!(series_path("A+/=", t, t).starts_with("/me/events/A%2B%2F%3D/instances?"));
    }

    #[test]
    fn an_undeserializable_item_is_counted_as_skipped() {
        let good = base(json!({}));
        let number_start = base(json!({"start": 5}));
        let bad_zone =
            base(json!({"start": {"dateTime": "2026-10-20T10:00:00", "timeZone": "Pacific"}}));
        let (got, skipped) =
            instances_of_values(&[good.clone(), number_start, json!("junk"), bad_zone, good]);
        assert_eq!(got.len(), 2);
        assert_eq!(skipped, 3);
        assert_eq!(instances_of_values(&[]), (vec![], 0));
    }
}
