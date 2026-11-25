// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The calendar of an Exchange server account (#252, [MS-OXWSCAL]), read in the same run as the
//! mail: a stretch of the account's own calendar asked with a `CalendarView`, the series its items
//! name by their `UID` looked up and read whole, the whole of it brought down in a piece of its
//! own beside the mail. Against the strict stand-in; every item is invented, and every time is
//! UTC, as the client asks for ([`crate::soap::envelope`]).

use std::sync::atomic::AtomicBool;

use mailcraft_model::Freq;
use mailcraft_model::remote::{EventsDownload, RemoteEventKind};
use mailcraft_model::sync::{EwsCalendarAsk, EwsMailRequest, EwsMailResult};
use mailcraft_time::{Date, Timestamp, Weekday, iso_to_timestamp};

use crate::calendar::MAX_MASTERS_ASKED;
use crate::standin::{AUTHORIZATION, StandIn, block_on};
use crate::standin_calendar::Item;
use crate::*;

const URL: &str = "https://mail.example.org/EWS/Exchange.asmx";

/// The stretch every run below asks for: November 2026, in UTC.
const FROM: &str = "2026-11-01T00:00:00Z";
const TO: &str = "2026-12-01T00:00:00Z";

/// An instant of a made-up time, as the stand-in spells it, UTC.
fn at(time: &str) -> Timestamp {
    iso_to_timestamp(time, 0).unwrap()
}

/// The run of a whole mailbox whose calendar is asked for, with these ids of series the mailbox
/// knows by name. Whatever the stand-in says comes back in pieces, as the host takes it in.
fn run(standin: &StandIn, series: Vec<String>) -> Vec<EwsMailResult> {
    run_pass(standin, series, false)
}

/// [`run`], with the run an Inbox pass or not (a pass never reads the calendar).
fn run_pass(standin: &StandIn, series: Vec<String>, inbox_pass: bool) -> Vec<EwsMailResult> {
    let client = Client::new(URL, Secret::new(AUTHORIZATION)).unwrap();
    let request = EwsMailRequest {
        email: "ada@example.org".into(),
        url: URL.into(),
        list_folders: true,
        inbox_pass,
        calendar: Some(EwsCalendarAsk { from: at(FROM), to: at(TO), series }),
        ..Default::default()
    };
    let mut pieces = Vec::new();
    block_on(sync_mail(&client, standin, &request, &AtomicBool::new(false), &mut |_| true, &mut |piece| pieces.push(piece))).unwrap();
    pieces
}

/// The one calendar download of a run, of which each run has at most one.
fn download_of(pieces: &[EwsMailResult]) -> &EventsDownload {
    let said: Vec<&EventsDownload> = pieces.iter().flat_map(|piece| &piece.events).collect();
    assert_eq!(said.len(), 1, "one calendar piece came down, not {said:?}");
    said[0]
}

#[test]
fn an_appointment_comes_down_in_a_piece_of_its_own() {
    let standin = StandIn::new();
    standin.state().calendar.push(Item {
        id: "AAMkAGFwcg".into(),
        uid: "uid-appointment".into(),
        subject: "Lunch with Ada".into(),
        location: "The canteen".into(),
        start: "2026-11-25T12:00:00Z".into(),
        end: "2026-11-25T13:00:00Z".into(),
        categories: vec!["Team".into()],
        reminder: Some(15),
        importance: "High".into(),
        ..Item::default()
    });
    let pieces = run(&standin, Vec::new());
    // The whole of a month asked for, with everything the server had of it, and its categories.
    let download = download_of(&pieces);
    assert_eq!((download.from, download.to), (at(FROM), at(TO)));
    assert!(download.complete && download.has_categories);
    assert!(download.calendar.is_empty(), "the ask was of the account's own calendar");
    assert_eq!(download.events.len(), 1, "{:?}", download.events);
    let event = &download.events[0];
    assert_eq!(event.kind, RemoteEventKind::Single);
    assert_eq!(event.id, "AAMkAGFwcg");
    assert_eq!(event.uid, "uid-appointment");
    assert_eq!(event.title, "Lunch with Ada");
    assert_eq!(event.location, "The canteen");
    assert_eq!((event.start, event.end), (at("2026-11-25T12:00:00"), at("2026-11-25T13:00:00")));
    assert_eq!(event.categories, ["Team"]);
    assert_eq!(event.reminder_minutes, Some(15));
    // It came in its own partial piece; the run's last piece says the run and nothing of it.
    assert!(pieces.iter().find(|piece| !piece.events.is_empty()).unwrap().partial);
    assert!(pieces.last().unwrap().events.is_empty());
    assert!(pieces.last().unwrap().check().is_ok(), "{:?}", pieces.last().unwrap().errors);
}

#[test]
fn a_series_comes_down_as_its_master_and_its_occurrences() {
    let standin = StandIn::new();
    {
        let mut state = standin.state();
        // The series itself: its master, which a view never says; its rule and its description
        // come of the whole master alone.
        state.calendar.push(Item {
            id: "AAMkAG1hc3Rlcg".into(),
            kind: "RecurringMaster".into(),
            uid: "uid-series".into(),
            subject: "Stand-up".into(),
            location: "Room 2".into(),
            body: "Every week, half an hour".into(),
            start: "2026-11-02T09:00:00Z".into(),
            end: "2026-11-02T09:30:00Z".into(),
            recurrence: "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek></t:WeeklyRecurrence>\
                         <t:NoEndRecurrence/>"
                .into(),
            zone: "Russian Standard Time".into(),
            required: vec![("Ben".into(), "ben@example.org".into(), "Accept".into())],
            ..Item::default()
        });
        for (id, when, start, end) in [
            ("AAMkAG9jY3Ex", "2026-11-02T09:00:00Z", "2026-11-02T09:00:00Z", "2026-11-02T09:30:00Z"),
            ("AAMkAG9jY3My", "2026-11-04T09:00:00Z", "2026-11-04T09:00:00Z", "2026-11-04T09:30:00Z"),
        ] {
            state.calendar.push(Item {
                id: id.into(),
                kind: "Occurrence".into(),
                uid: "uid-series".into(),
                subject: "Stand-up".into(),
                location: "Room 2".into(),
                start: start.into(),
                end: end.into(),
                when: when.into(),
                ..Item::default()
            });
        }
        // One that was changed on its own: an exception, with a time of its own.
        state.calendar.push(Item {
            id: "AAMkAGV4Y2VwdA".into(),
            kind: "Exception".into(),
            uid: "uid-series".into(),
            subject: "Stand-up (moved)".into(),
            location: "Room 3".into(),
            start: "2026-11-09T10:00:00Z".into(),
            end: "2026-11-09T10:30:00Z".into(),
            when: "2026-11-09T09:00:00Z".into(),
            ..Item::default()
        });
    }
    let pieces = run(&standin, Vec::new());
    let download = download_of(&pieces);
    assert!(download.complete && download.gone.is_empty(), "{download:?}");
    assert_eq!(download.events.len(), 4, "{:?}", download.events);
    // The master first, whole: its rule as the model says it, the day its rule counts from in the
    // clock it was made in (nine in the morning UTC is noon in Moscow), who is invited.
    let master = &download.events[0];
    assert_eq!((master.kind, master.id.as_str()), (RemoteEventKind::SeriesMaster, "AAMkAG1hc3Rlcg"));
    assert_eq!(master.description, "Every week, half an hour");
    assert_eq!(master.start_zone, "Russian Standard Time");
    assert_eq!(master.series_day, Some(Date::new(2026, 11, 2).unwrap()));
    let rule = master.recurrence.as_ref().unwrap();
    assert_eq!((rule.freq, rule.interval), (Freq::Weekly, 1));
    assert_eq!(rule.by_day, [Weekday::Mon, Weekday::Wed]);
    assert_eq!((master.attendees.len(), master.attendees[0].address.email.as_str()), (1, "ben@example.org"));
    // Its events in the stretch follow, each saying whose it is and when the series has it.
    let rest = &download.events[1..];
    assert!(rest.iter().all(|one| one.series == "AAMkAG1hc3Rlcg" && one.uid == "uid-series"), "{rest:?}");
    assert_eq!(rest.iter().filter(|one| one.kind == RemoteEventKind::Occurrence).count(), 2);
    let exception = rest.iter().find(|one| one.kind == RemoteEventKind::Exception).unwrap();
    assert_eq!(exception.title, "Stand-up (moved)");
    assert_eq!(exception.original, Some(at("2026-11-09T09:00:00Z")));
    assert_eq!(exception.start, at("2026-11-09T10:00:00Z"));
}

#[test]
fn a_series_the_engine_names_is_read_whole_though_the_view_says_nothing_of_it() {
    let standin = StandIn::new();
    standin.state().calendar.push(Item {
        id: "AAMkAG5hbWVk".into(),
        kind: "RecurringMaster".into(),
        uid: "uid-named".into(),
        subject: "One-to-one".into(),
        start: "2026-11-03T15:00:00Z".into(),
        end: "2026-11-03T16:00:00Z".into(),
        recurrence: "<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NumberedRecurrence><t:NumberOfOccurrences>10</t:NumberOfOccurrences></t:NumberedRecurrence>".into(),
        ..Item::default()
    });
    // Nothing happens in the stretch itself (its one occurrence being outside), but the mailbox
    // knows the series by name and asks for it on its own.
    let pieces = run(&standin, vec!["AAMkAG5hbWVk".into()]);
    let download = download_of(&pieces);
    assert!(download.complete, "{download:?}");
    let event = download.events.first().unwrap();
    assert_eq!((event.kind, event.id.as_str(), event.title.as_str()), (RemoteEventKind::SeriesMaster, "AAMkAG5hbWVk", "One-to-one"));
    let rule = event.recurrence.as_ref().unwrap();
    assert_eq!((rule.freq, rule.count), (Freq::Daily, Some(10)), "{rule:?}");
    // Past what a run asks about by name, the rest go unread and the read says it wasn't whole.
    let too_many: Vec<String> = (0..=MAX_MASTERS_ASKED).map(|n| format!("AAMkAGNo{n:04}")).collect();
    let pieces = run(&standin, too_many);
    assert!(!download_of(&pieces).complete);
}

#[test]
fn a_series_the_server_no_longer_has_is_said_gone() {
    let standin = StandIn::new();
    let pieces = run(&standin, vec!["AAMkAGdvbmU".into()]);
    let download = download_of(&pieces);
    assert_eq!(download.gone, ["AAMkAGdvbmU".to_owned()]);
    assert!(download.events.is_empty() && download.complete, "{download:?}");
}

#[test]
fn an_occurrence_whose_master_could_not_be_found_stands_alone() {
    let standin = StandIn::new();
    standin.state().calendar.push(Item {
        id: "AAMkAG9yX2V5ZQ".into(),
        kind: "Occurrence".into(),
        uid: "uid-nobody".into(),
        subject: "Whose is this".into(),
        start: "2026-11-18T11:00:00Z".into(),
        end: "2026-11-18T12:00:00Z".into(),
        when: "2026-11-18T11:00:00Z".into(),
        ..Item::default()
    });
    let pieces = run(&standin, Vec::new());
    let download = download_of(&pieces);
    // Nothing of it is dropped: what was had of the stretch is shown, though the series never
    // came; the read is whole, for the engine to take in as an event of its own.
    assert!(download.complete, "{download:?}");
    let event = download.events.first().unwrap();
    assert_eq!((event.kind, event.id.as_str()), (RemoteEventKind::Single, "AAMkAG9yX2V5ZQ"));
    assert!(event.series.is_empty() && event.original.is_none());
}

#[test]
fn an_item_the_view_could_not_read_says_the_read_was_not_whole() {
    let standin = StandIn::new();
    standin.state().calendar.push(Item {
        id: "AAMkAG9mcmFn".into(),
        kind: "AFragment".into(),
        subject: "What is this".into(),
        start: "2026-11-20T08:00:00Z".into(),
        end: "2026-11-20T09:00:00Z".into(),
        ..Item::default()
    });
    let pieces = run(&standin, Vec::new());
    let download = download_of(&pieces);
    assert!(!download.complete && download.events.is_empty(), "{download:?}");
}

#[test]
fn a_rule_the_model_cannot_say_is_not_kept() {
    let standin = StandIn::new();
    {
        let mut state = standin.state();
        // The series' first occurrence is on the second of the month; a rule that counts the
        // fifth is not one this can keep, and the series comes without a rule.
        state.calendar.push(Item {
            id: "AAMkAG1vbnRobHk".into(),
            kind: "RecurringMaster".into(),
            uid: "uid-monthly".into(),
            subject: "Payroll".into(),
            start: "2026-11-02T10:00:00Z".into(),
            end: "2026-11-02T11:00:00Z".into(),
            recurrence: "<t:MonthlyRecurrence><t:Interval>1</t:Interval><t:DayOfMonth>5</t:DayOfMonth></t:MonthlyRecurrence>\
                         <t:NoEndRecurrence/>"
                .into(),
            ..Item::default()
        });
        state.calendar.push(Item {
            id: "AAMkAG9jY3Vycg".into(),
            kind: "Occurrence".into(),
            uid: "uid-monthly".into(),
            subject: "Payroll".into(),
            start: "2026-11-02T10:00:00Z".into(),
            end: "2026-11-02T11:00:00Z".into(),
            when: "2026-11-02T10:00:00Z".into(),
            ..Item::default()
        });
    }
    let pieces = run(&standin, Vec::new());
    let download = download_of(&pieces);
    assert!(download.complete, "{download:?}");
    let master = &download.events[0];
    assert_eq!(master.kind, RemoteEventKind::SeriesMaster);
    assert!(master.recurrence.is_none() && master.series_day.is_none(), "{master:?}");
    // The occurrence still says whose it is: the engine reads a rule-less series' occurrences as
    // events of its own, knowing the master's id from this.
    assert_eq!(download.events[1].kind, RemoteEventKind::Occurrence);
    assert_eq!(download.events[1].series, "AAMkAG1vbnRobHk");
}

#[test]
fn the_calendar_is_not_read_in_an_inbox_pass_nor_by_a_run_without_an_ask() {
    let standin = StandIn::new();
    standin.state().calendar.push(Item {
        id: "AAMkAGFwcG9pbg".into(),
        subject: "Lunch with Ada".into(),
        start: "2026-11-25T12:00:00Z".into(),
        end: "2026-11-25T13:00:00Z".into(),
        ..Item::default()
    });
    let pieces = run_pass(&standin, Vec::new(), true);
    assert!(pieces.iter().all(|piece| piece.events.is_empty()));
    // And a run the engine sent without the calendar ask (the light look of an Inbox pass aside).
    let client = Client::new(URL, Secret::new(AUTHORIZATION)).unwrap();
    let request = EwsMailRequest { email: "ada@example.org".into(), url: URL.into(), list_folders: true, ..Default::default() };
    let mut pieces = Vec::new();
    block_on(sync_mail(&client, &standin, &request, &AtomicBool::new(false), &mut |_| true, &mut |piece| pieces.push(piece))).unwrap();
    assert!(pieces.iter().all(|piece| piece.events.is_empty()));
}
