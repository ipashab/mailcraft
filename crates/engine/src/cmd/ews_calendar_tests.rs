// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The calendar of an Exchange server account (#252) as the engine has it: what a run's request
//! asks of the account's own calendar, and how the calendar a download brings back is taken in —
//! read-only, for nothing of it is ever sent up to the server. Results made by hand, as
//! [`super::tests`] makes the mail's.

use mailcraft_model::remote::{EventsDownload, RemoteEvent, RemoteEventKind};
use mailcraft_model::sync::MAX_EWS_CALENDAR_SERIES;
use mailcraft_model::{Freq, Recurrence, Rights};
use mailcraft_time::Timestamp;
use serde_json::json;

use super::*;
use crate::cmd::remote;

const ME: &str = "ada@example.org";
const URL: &str = "https://exchange.example.org/EWS/Exchange.asmx";

/// Monday 2026-11-23, 12:00 UTC.
const NOW: Timestamp = 1_792_478_400;

fn session() -> (Session, Id) {
    let mut s = Session::empty();
    let added = s.run("account.add", &json!({"email": ME, "kind": "exchange", "ews": {"url": URL}})).unwrap();
    (s, added["id"].as_u64().unwrap())
}

/// An event as the server says it, single or the master of a series.
fn said(id: &str, title: &str, start: Timestamp) -> RemoteEvent {
    RemoteEvent { id: id.into(), title: title.into(), start, end: start + 3_600, ..RemoteEvent::default() }
}

/// The download of the whole of a week, as the stand-in's run would bring it.
fn download(account: Id, events: Vec<RemoteEvent>, gone: Vec<String>) -> EventsDownload {
    EventsDownload {
        account,
        email: ME.into(),
        from: NOW,
        to: NOW + 7 * 86_400,
        complete: true,
        events,
        gone,
        has_categories: true,
        ..EventsDownload::default()
    }
}

/// The run's piece that carries the calendar beside the mail.
fn piece(account: Id, download: EventsDownload) -> EwsMailResult {
    EwsMailResult { account, email: ME.into(), url: URL.into(), partial: true, events: vec![download], ..Default::default() }
}

#[test]
fn a_run_asks_for_the_calendar_and_the_series_the_mailbox_expects() {
    let (mut s, account) = session();
    let answer = s.run("sync.ewsRequest", &json!({"account": account})).unwrap();
    let ask = answer["calendar"].as_object().unwrap();
    let (from, to) = s.calendar_window();
    assert_eq!((ask["from"].as_i64(), ask["to"].as_i64()), (Some(from), Some(to)));
    assert!(ask.get("series").is_none_or(|said| said == &json!([])), "nothing expected yet: {:?}", ask.get("series"));
    // The light look and the Inbox pass read mail alone.
    let light = s.run("sync.ewsRequest", &json!({"account": account, "light": true})).unwrap();
    assert!(light["calendar"].is_null(), "{light:?}");
    // A series the mailbox keeps comes down…
    let master = RemoteEvent {
        kind: RemoteEventKind::SeriesMaster,
        recurrence: Some(Recurrence { freq: Freq::Weekly, ..Recurrence::default() }),
        ..said("M1", "Stand-up", NOW + 3_600)
    };
    apply_ews_mail(&mut s, piece(account, download(account, vec![master], Vec::new()))).unwrap();
    // …and the next run asks about it by name, so that a stretch its occurrences all skip is
    // read as skipped and not held for ever.
    let answer = s.run("sync.ewsRequest", &json!({"account": account})).unwrap();
    assert_eq!(answer["calendar"]["series"], json!(["M1"]));
    // However many the mailbox expects, a run never asks about more than the ask holds.
    let many: Vec<RemoteEvent> = (0..MAX_EWS_CALENDAR_SERIES + 50)
        .map(|n| RemoteEvent {
            kind: RemoteEventKind::SeriesMaster,
            recurrence: Some(Recurrence { freq: Freq::Daily, ..Recurrence::default() }),
            ..said(&format!("S{n}"), &format!("Series {n}"), NOW)
        })
        .collect();
    apply_ews_mail(&mut s, piece(account, download(account, many, Vec::new()))).unwrap();
    let answer = s.run("sync.ewsRequest", &json!({"account": account})).unwrap();
    assert_eq!(answer["calendar"]["series"].as_array().unwrap().len(), MAX_EWS_CALENDAR_SERIES);
}

#[test]
fn the_calendar_comes_down_beside_the_mail_and_is_read_only() {
    let (mut s, account) = session();
    apply_ews_mail(&mut s, piece(account, download(account, vec![said("E1", "Lunch", NOW + 3_600)], Vec::new()))).unwrap();
    // Its own calendar, named as the account's own, and only ever read here.
    let calendar = s.mailbox.calendars.iter().find(|c| c.origin.account == account && c.origin.id.is_empty()).unwrap();
    assert_eq!(calendar.rights, Rights::Read);
    // The event is kept in it, by what the server calls it.
    let event = s.mailbox.events.values().find(|e| e.title == "Lunch").unwrap();
    assert_eq!((event.calendar, event.origin.id.as_str()), (calendar.id, "E1"));
    // Nothing of a calendar that is read is ever sent up: nothing waits.
    assert!(remote::event_upload(&s, account).unwrap().ops.is_empty());
    // And the account has no calendar job of its own beside the mail run: the run reads it.
    assert!(!s.calendar_accounts().contains(&account));
}

#[test]
fn a_whole_download_takes_away_what_the_server_no_longer_has() {
    let (mut s, account) = session();
    let lunch = said("E1", "Lunch", NOW + 3_600);
    let standup = RemoteEvent {
        kind: RemoteEventKind::SeriesMaster,
        recurrence: Some(Recurrence { freq: Freq::Daily, ..Recurrence::default() }),
        ..said("M1", "Stand-up", NOW + 7_200)
    };
    apply_ews_mail(&mut s, piece(account, download(account, vec![lunch, standup], Vec::new()))).unwrap();
    assert_eq!(s.mailbox.events.values().filter(|e| e.origin.account == account).count(), 2);
    // The server now has the lunch alone: the appointment is gone with the stretch, the series
    // with its name, and both are taken away here.
    apply_ews_mail(&mut s, piece(account, download(account, vec![said("E1", "Lunch", NOW + 3_600)], vec!["M1".into()]))).unwrap();
    let titles: Vec<&str> = s.mailbox.events.values().filter(|e| e.origin.account == account).map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Lunch"]);
}

#[test]
fn a_download_that_is_not_whole_removes_nothing() {
    let (mut s, account) = session();
    apply_ews_mail(&mut s, piece(account, download(account, vec![said("E1", "Lunch", NOW + 3_600)], Vec::new()))).unwrap();
    let mut not_whole = download(account, Vec::new(), Vec::new());
    not_whole.complete = false;
    apply_ews_mail(&mut s, piece(account, not_whole)).unwrap();
    assert_eq!(s.mailbox.events.values().filter(|e| e.origin.account == account).count(), 1);
}
