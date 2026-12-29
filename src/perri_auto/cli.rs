//! `nostromo perri auto status|off|log`: the kill switch that always works at
//! the Mac, uplink or not. There is no `on`: turning it on takes a person at the
//! Mac app (or, on a personal Mac, an accepted phone).

use std::io::Write;

use anyhow::{bail, Result};
use chrono::{DateTime, Local, Utc};

use super::audit::MAX_ROWS;
use super::{AuditRow, AutoSetError, AutoState, AutoStatus};
use crate::device_cli::{await_reply, new_request_id, EXIT_FAILED, EXIT_OK};
use crate::ipc::client::DaemonClient;
use crate::ipc::protocol::{ClientMsg, ServerMsg};

pub async fn status(client: &DaemonClient, out: &mut impl Write) -> Result<i32> {
    let request_id = new_request_id();
    let (auto, _) = ask(client, &request_id, |request_id| ClientMsg::PerriAutoGet {
        request_id,
    })
    .await?;
    let Some(auto) = auto else {
        writeln!(out, "Perri is not set up on this Mac.")?;
        return Ok(EXIT_FAILED);
    };
    write!(out, "{}", status_text(&auto))?;
    Ok(EXIT_OK)
}

pub async fn off(client: &DaemonClient, out: &mut impl Write) -> Result<i32> {
    let request_id = new_request_id();
    let (_, error) = ask(client, &request_id, |request_id| ClientMsg::PerriAutoSet {
        request_id,
        enabled: false,
        reconfirm: false,
        scope_digest: None,
        operator_nonce: None,
    })
    .await?;
    let (line, code) = off_line(error);
    writeln!(out, "{line}")?;
    Ok(code)
}

pub async fn log(
    client: &DaemonClient,
    since: Option<chrono::Duration>,
    limit: u16,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::PerriAutoLog {
        request_id: request_id.clone(),
        since_ms: since.map(|s| (Utc::now() - s).timestamp_millis()),
        limit: limit.min(MAX_ROWS),
    })?;
    let rows = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::PerriAutoLogRows {
            request_id: id,
            rows,
        } if id == request_id => Some(rows),
        _ => None,
    })
    .await?;
    if rows.is_empty() {
        writeln!(out, "Nothing recorded.")?;
    }
    for row in &rows {
        writeln!(out, "{}", row_line(row))?;
    }
    Ok(EXIT_OK)
}

async fn ask(
    client: &DaemonClient,
    request_id: &str,
    msg: impl FnOnce(String) -> ClientMsg,
) -> Result<(Option<AutoState>, Option<AutoSetError>)> {
    let mut rx = client.subscribe();
    client.send(msg(request_id.to_string()))?;
    await_reply(&mut rx, request_id, |m| match m {
        ServerMsg::PerriAutoState {
            request_id: Some(id),
            auto,
            error,
        } if id == request_id => Some((auto, error)),
        _ => None,
    })
    .await
}

fn off_line(error: Option<AutoSetError>) -> (&'static str, i32) {
    match error {
        None => ("Perri's auto mode is off on this Mac.", EXIT_OK),
        Some(AutoSetError::SaveFailed) => (
            "Perri's auto mode posts nothing now, but that could not be saved. Run this again before the daemon restarts.",
            EXIT_FAILED,
        ),
        Some(_) => ("Perri is not set up on this Mac.", EXIT_FAILED),
    }
}

/// The state in words. The GitHub account is left out.
pub fn status_text(s: &AutoState) -> String {
    let mut lines = vec![match s.state {
        AutoStatus::Off => "Auto mode: off".to_string(),
        AutoStatus::On => "Auto mode: on".to_string(),
        AutoStatus::ReconfirmDue => {
            "Auto mode: on, and waiting to be kept on at the Mac app".to_string()
        }
        AutoStatus::Tripped => format!(
            "Auto mode: turned itself off ({})",
            s.trip.map_or("unknown", |t| t.as_str())
        ),
        AutoStatus::Lapsed => format!(
            "Auto mode: lapsed ({})",
            s.lapse.map_or("unknown", |l| l.as_str())
        ),
        AutoStatus::Unavailable => format!(
            "Auto mode: not available here ({})",
            s.why_unavailable.map_or("unknown", |w| w.as_str())
        ),
        AutoStatus::Unknown => "Auto mode: unknown".to_string(),
    }];
    lines.push(format!("Rules version: {}", s.rules_version));
    lines.push(format!(
        "Posted since it was turned on: {}",
        s.posts_since_armed
    ));
    let mut at = |label: &str, ms: Option<i64>| {
        if let Some(t) = ms.and_then(DateTime::<Utc>::from_timestamp_millis) {
            lines.push(format!("{label}: {}", local(t)));
        }
    };
    at("Last post", s.last_post_at_ms);
    at("Turned on", s.armed_at_ms);
    at("Last confirmed", s.confirmed_at_ms);
    at("Must be kept on from", s.reconfirm_due_at_ms);
    at("Lapses", s.lapses_at_ms);
    at("Ended", s.ended_at_ms);
    lines.join("\n") + "\n"
}

/// `<time>  <event>  <repo>#<n>  <short head>  review <id>  (<why>)`.
pub fn row_line(r: &AuditRow) -> String {
    let mut parts = vec![local(r.at), r.event.as_str().to_string()];
    if let (Some(repo), Some(number)) = (&r.repo, r.number) {
        parts.push(format!("{repo}#{number}"));
    }
    if let Some(head) = &r.head {
        parts.push(head.chars().take(7).collect());
    }
    if let Some(id) = r.review_id {
        parts.push(format!("review {id}"));
    }
    if let Some(why) = r.code.as_ref().or(r.reason.as_ref()) {
        parts.push(format!("({why})"));
    }
    if let Some(by) = &r.by {
        if !by.name.is_empty() {
            parts.push(format!("by {}", by.name));
        }
    }
    parts.join("  ")
}

fn local(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()
}

/// `30m`, `24h` or `7d`.
pub fn parse_since(s: &str) -> Result<chrono::Duration> {
    let bad = || anyhow::anyhow!("'{s}': expected a time such as 30m, 24h or 7d");
    let unit = s.chars().last().ok_or_else(bad)?;
    let n: i64 = s[..s.len() - unit.len_utf8()].parse().map_err(|_| bad())?;
    if !(1..=100_000).contains(&n) {
        bail!(bad());
    }
    match unit {
        'm' => Ok(chrono::Duration::minutes(n)),
        'h' => Ok(chrono::Duration::hours(n)),
        'd' => Ok(chrono::Duration::days(n)),
        _ => Err(bad()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perri_auto::card::tests::full_state;
    use crate::perri_auto::{AuditEvent, HostEgress};

    #[test]
    fn the_status_says_the_state_the_count_and_the_times_and_never_the_account() {
        let mut s = full_state(HostEgress::Work);
        s.account = "ACCOUNT-MARKER".into();
        let text = status_text(&s);
        assert!(text.starts_with("Auto mode: "), "{text}");
        assert!(text.contains("Rules version: 1"), "{text}");
        assert!(text.contains("Posted since it was turned on: "), "{text}");
        assert!(!text.contains("ACCOUNT-MARKER"), "{text}");
    }

    #[test]
    fn a_row_names_the_pr_the_short_head_and_the_review() {
        let row = AuditRow {
            repo: Some("owner/repo".into()),
            number: Some(12),
            head: Some("abcdef0123456789abcdef0123456789abcdef01".into()),
            review_id: Some(99),
            ..AuditRow::new(Utc::now(), AuditEvent::Posted)
        };
        let line = row_line(&row);
        assert!(
            line.ends_with("posted  owner/repo#12  abcdef0  review 99"),
            "{line}"
        );
    }

    #[test]
    fn an_off_that_could_not_be_saved_says_so_and_fails() {
        assert_eq!(off_line(None).1, EXIT_OK);
        let (line, code) = off_line(Some(AutoSetError::SaveFailed));
        assert_eq!(code, EXIT_FAILED);
        assert!(line.contains("could not be saved"));
    }

    #[test]
    fn since_takes_minutes_hours_and_days_only() {
        assert_eq!(parse_since("24h").unwrap(), chrono::Duration::hours(24));
        assert_eq!(parse_since("30m").unwrap(), chrono::Duration::minutes(30));
        assert_eq!(parse_since("7d").unwrap(), chrono::Duration::days(7));
        for bad in ["", "h", "24", "-1h", "0h", "1w", "24é", "99999999999h"] {
            assert!(parse_since(bad).is_err(), "{bad:?}");
        }
    }
}
