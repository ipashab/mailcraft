// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! An Exchange server account's calendar, read-only ([MS-OXWSCAL]): every item of a stretch of the
//! account's own calendar, and the series those items belong to.
//!
//! **The flow.** A [`CalendarView`] asks for every calendar item of the stretch: an appointment of
//! its own, every occurrence of a series that is as the series has it, and every occurrence that
//! was changed on its own (the schema calls it an exception; its id, and the moment the series
//! has it, are its own). A view never says a series of its own, so the series are read next
//! ([`GetCalendarMasters`]): the ones the engine knows by name (their ids are in the run's
//! calendar ask), and the ones the view's items name by their `UID`, the name every calendar a
//! series is in knows it by, found with a request of their own ([`FindSeries`]).
//!
//! **What a view says of a series it leaves to two.** A series the server no longer has answers
//! `ErrorItemNotFound` and goes into [`MastersPage::gone`]: a calendar view can't tell a series
//! that ended from one that was deleted, so the engine keeps every series it was told it no
//! has. A day a series skips nothing says either: a whole stretch's view holds every occurrence
//! that does happen, and the engine reads a missing one as the day's being skipped.
//!
//! **Times and zones.** Every time and date this asks for comes back as an instant in UTC (the
//! client says so in every request), so that reading one arranges nothing by the clock of this
//! computer. A series' own clock comes with it as the server names it (`Russian Standard Time`,
//! a name the rules of the program know), so that its rule keeps counting its own days wherever
//! the mailbox is read; the day of its first occurrence — the day its rule counts from — is that
//! day, in that clock.
//!
//! **Nothing of a server is trusted** (the program's rule, and [MS-OXWSCAL]'s own): an id that
//! can't be an id and a time that can't be a time make an item unreadable, and an item without a
//! kind or a time isn't read at all; a rule that can't be said as the model says it (a monthly or
//! a yearly rule that counts a day of the month the series' own day is not) is none, and the
//! engine reads a rule-less series' occurrences as events of their own rather than keep a rule
//! that would go on counting wrong. What is kept of a text, a list or a name is bounded as the
//! model bounds it again ([`RemoteEvent::tidy`]) before anything of it is used.

use mailcraft_model::remote::{MAX_KEY, RemoteEvent, RemoteEventKind};
use mailcraft_model::{Address, Attendee, Freq, Importance, Recurrence, Response, ShowAs};
use mailcraft_time::{Date, DateTime, Timestamp, Weekday, Zone};

use crate::error::{Error, ResponseCode};
use crate::folder::valid_id;
use crate::reply::Reply;
use crate::soap::{Element, MESSAGES, TYPES};
use crate::xml::Node;

/// The most items one calendar view is taken to have brought; what is beyond is left out, and the
/// read says it wasn't whole ([`Viewed::complete`]).
pub const MAX_VIEW_ITEMS: usize = mailcraft_model::remote::MAX_EVENTS;

/// Most series one run asks about by name (the engine's own list and those a view's items name by
/// their `UID`), at most a hundred of them to a request ([`MAX_MASTER_PAGE`]).
pub const MAX_MASTERS_ASKED: usize = 200;

/// How many masters one `GetItem` asks about, one page at a time.
pub const MAX_MASTER_PAGE: usize = 100;

/// Most of a view's series a request looks up by their `UID`, an `Or` of conditions; the rest go
/// unlooked and the read says it wasn't whole.
pub const MAX_UIDS_ASKED: usize = 32;

/// Longest subject, location and zone name kept, longest description kept, most categories: as
/// the model keeps them ([`RemoteEvent::tidy`]) before anything is used. (A subject the XML reader
/// had to cut short comes with none, as of a message.)
const MAX_LINE: usize = 500;
const MAX_TEXT: usize = 100_000;
const MAX_CATEGORIES: usize = 50;

/// The request `FindItem` of every calendar item in a stretch (a `CalendarView`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarView {
    /// The stretch's first moment, as an instant in UTC.
    pub from: Timestamp,
    /// The stretch's last moment, as an instant in UTC, not of it: from `from` up to, not
    /// including, `to`.
    pub to: Timestamp,
}

impl CalendarView {
    /// The operation as the schema has it: `FindItem` of the account's calendar, `ItemShape` with
    /// the `Default` shape (a calendar item's subject, place and times are of it) and what a list
    /// may not hold asked for by name, the `CalendarView` of the stretch, the folder the schema
    /// calls `calendar`.
    pub fn element(self) -> Element {
        let uri = |name: &str| Element::new("t:FieldURI").attr("FieldURI", name);
        let shape = Element::new("m:ItemShape").child(Element::new("t:BaseShape").text("Default")).child(
            Element::new("t:AdditionalProperties")
                .child(uri("calendar:UID"))
                .child(uri("calendar:RecurrenceId"))
                .child(uri("calendar:OriginalStart"))
                .child(uri("calendar:CalendarItemType"))
                .child(uri("calendar:IsAllDayEvent"))
                .child(uri("calendar:IsCancelled"))
                .child(uri("calendar:MyResponseType"))
                .child(uri("item:Sensitivity"))
                .child(uri("item:Importance"))
                .child(uri("item:Categories"))
                .child(uri("item:ReminderIsSet"))
                .child(uri("item:ReminderMinutesBeforeStart")),
        );
        let view = Element::new("m:CalendarView").attr("StartDate", &stamp(self.from)).attr("EndDate", &stamp(self.to));
        let folders = Element::new("m:ParentFolderIds").child(Element::new("t:DistinguishedFolderId").attr("Id", "calendar"));
        Element::new("m:FindItem").attr("Traversal", "Shallow").child(shape).child(view).child(folders)
    }

    /// The items of the stretch as the server has them. An answer that is one the service gives
    /// but says nothing of what was asked for is [`Error::Unexpected`]: a stretch the calendar
    /// holds nothing of says so with an empty list. An item without a usable id, kind or time is
    /// passed over, and the read says it wasn't whole; so does a series' master, which an
    /// expanded view doesn't say, and anything past [`MAX_VIEW_ITEMS`].
    pub fn answer(&self, reply: &Reply) -> Result<Viewed, Error> {
        let messages = reply.messages("FindItem")?;
        let [message] = messages.as_slice() else { return Err(Error::Unexpected) };
        let node = message.ok()?;
        let mut viewed = Viewed { complete: true, ..Viewed::default() };
        let Some(items) = node.child_in(MESSAGES, "RootFolder").and_then(|root| root.child_in(TYPES, "Items")) else {
            return Ok(viewed);
        };
        for item in items.children.iter().filter(|c| *c.namespace == *TYPES && c.name == "CalendarItem") {
            if viewed.items.len() >= MAX_VIEW_ITEMS {
                viewed.complete = false;
                break;
            }
            match view_item(item) {
                Some(read) if read.kind != ItemKind::Master => viewed.items.push(read),
                _ => {
                    viewed.passed_over = viewed.passed_over.saturating_add(1);
                    viewed.complete = false;
                }
            }
        }
        Ok(viewed)
    }
}

/// What a listed item of the view says. Its description is not one of them: a body is read where a
/// series is, from the master; an appointment of its own carries its text in its title and its
/// place (`Body` is not asked of a list, so that one stretch doesn't ask for every body it has).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewItem {
    /// The item's id, as the server has it: for a series' occurrence, the occurrence's own
    /// (an exception of its own too, not the master's).
    pub id: String,
    /// The id's change key, as the server has it; empty where it said none that is one.
    pub change_key: String,
    /// The item's kind as the server says it (`CalendarItemType`).
    pub kind: ItemKind,
    /// The `UID` the item's series is known by, wherever the series is: one a series and all its
    /// occurrences (its exceptions too) share. Empty when the server said none.
    pub uid: String,
    /// The item's subject; empty where the server said none.
    pub title: String,
    /// Where it happens, as text; empty where the server said none.
    pub location: String,
    /// When it begins, as an instant in UTC.
    pub start: Timestamp,
    /// When it ends, as an instant in UTC; the instant it begins where the server said none that
    /// could be read (an end before a start is the start).
    pub end: Timestamp,
    /// For an occurrence or an exception: when the series has it, whenever it happens now
    /// (`RecurrenceId`; `OriginalStart` where a server said no such thing).
    pub original: Option<Timestamp>,
    /// Whether it takes the whole day (`IsAllDayEvent`).
    pub all_day: bool,
    /// Whether it was cancelled (`IsCancelled`).
    pub cancelled: bool,
    /// How it shows the time it takes.
    pub show_as: ShowAs,
    /// Whether it is private (`Sensitivity`).
    pub private: bool,
    /// How important it is.
    pub importance: Importance,
    /// What the account's owner answered, when the item is somebody else's meeting.
    pub response: Response,
    /// The categories it carries, as names.
    pub categories: Vec<String>,
    /// Remind this many minutes before the start; `None` when no reminder is set.
    pub reminder_minutes: Option<u32>,
}

impl ViewItem {
    /// The item as an event of its own, with `series` filled in where it belongs to one: for an
    /// occurrence, what the server calls the series; for an exception, the same, with the moment
    /// the series has it. One whose series was never named (the run's reading of it wasn't whole,
    /// which the engine is told) is an event of its own rather than dropped: what was had of the
    /// stretch is shown, whether or not the series was read — and it has no moment the series
    /// has it.
    pub fn event(&self, series: Option<&str>) -> RemoteEvent {
        let series = series.unwrap_or_default().to_owned();
        let kind = match (self.kind, series.is_empty()) {
            (ItemKind::Single, _) | (_, true) => RemoteEventKind::Single,
            (ItemKind::Occurrence, false) => RemoteEventKind::Occurrence,
            (ItemKind::Exception, false) => RemoteEventKind::Exception,
            // (A master never comes out of a view: [`CalendarView::answer`] passes one over.)
            (ItemKind::Master, _) => RemoteEventKind::Single,
        };
        let original = if series.is_empty() { None } else { self.original };
        RemoteEvent {
            id: self.id.clone(),
            change_key: self.change_key.clone(),
            uid: self.uid.clone(),
            title: self.title.clone(),
            location: self.location.clone(),
            start: self.start,
            end: self.end.max(self.start),
            all_day: self.all_day,
            show_as: self.show_as,
            private: self.private,
            cancelled: self.cancelled,
            kind,
            series,
            original,
            importance: self.importance,
            response: self.response,
            categories: self.categories.clone(),
            reminder_minutes: self.reminder_minutes,
            ..RemoteEvent::default()
        }
    }
}

/// What a calendar item is, as the server says it ([MS-OXWSCAL]'s `CalendarItemType`): `None` for
/// a kind this program doesn't know, which nothing of can be taken in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemKind {
    /// An appointment or a meeting of its own.
    #[default]
    Single,
    /// One occurrence of a series, as the series has it.
    Occurrence,
    /// One occurrence that was changed on its own.
    Exception,
    /// The series itself (one a view never says; a series is read by name).
    Master,
}

fn item_kind(said: &str) -> Option<ItemKind> {
    match said.trim() {
        "Single" => Some(ItemKind::Single),
        "Occurrence" => Some(ItemKind::Occurrence),
        "Exception" => Some(ItemKind::Exception),
        "RecurringMaster" => Some(ItemKind::Master),
        _ => None,
    }
}

/// What a view of a stretch brought.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Viewed {
    /// The items of the stretch, as each happens.
    pub items: Vec<ViewItem>,
    /// Everything the view had is here; `false` when some had to be passed over or cut short, and
    /// then nothing is removed for not being here.
    pub complete: bool,
    /// Items that couldn't be read, none of them taken in.
    pub passed_over: usize,
}

impl Viewed {
    /// The distinct `UID`s of its items that belong to a series (its occurrences and its
    /// exceptions), in the order they came, each once, at most [`MAX_UIDS_ASKED`]: what
    /// [`FindSeries`] looks up where the run's own list named none.
    pub fn series_uids(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in self.items.iter().filter(|item| item.kind != ItemKind::Single && !item.uid.is_empty()) {
            if out.len() < MAX_UIDS_ASKED && !out.contains(&item.uid) {
                out.push(item.uid.clone());
            }
        }
        out
    }
}

/// The request `FindItem` of a calendar's series by their `UID`, an `Or` of `IsEqualTo` conditions,
/// by name: the id of the master a view's occurrences belong to, where the run's own list named
/// none. (It never tells of a series whose every occurrence is outside the stretch.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindSeries {
    uids: Vec<String>,
}

impl FindSeries {
    /// Asks for the series with these `UID`s, the first [`MAX_UIDS_ASKED`] of them that are ids.
    pub fn new(uids: &[String]) -> Self {
        Self { uids: uids.iter().filter(|uid| valid_id(uid)).take(MAX_UIDS_ASKED).cloned().collect() }
    }

    /// Whether there is nothing to ask.
    pub fn is_empty(&self) -> bool {
        self.uids.is_empty()
    }

    /// The operation as the schema has it: `FindItem` with `IdOnly` and the `UID` and the kind of
    /// an item, restricted to the items whose `UID` is one of those asked for, on the account's
    /// calendar.
    pub fn element(&self) -> Element {
        let uri = |name: &str| Element::new("t:FieldURI").attr("FieldURI", name);
        let shape = Element::new("m:ItemShape")
            .child(Element::new("t:BaseShape").text("IdOnly"))
            .child(Element::new("t:AdditionalProperties").child(uri("calendar:UID")).child(uri("calendar:CalendarItemType")));
        let equal = |uid: &str| {
            Element::new("t:IsEqualTo")
                .child(Element::new("t:FieldURI").attr("FieldURI", "calendar:UID"))
                .child(Element::new("t:FieldURIOrConstant").child(Element::new("t:Constant").attr("Value", uid)))
        };
        let restriction = match self.uids.as_slice() {
            [] => None,
            [one] => Some(equal(one)),
            many @ [_, ..] => Some(many.iter().fold(Element::new("t:Or"), |all, uid| all.child(equal(uid)))),
        };
        let folders = Element::new("m:ParentFolderIds").child(Element::new("t:DistinguishedFolderId").attr("Id", "calendar"));
        let find = Element::new("m:FindItem").attr("Traversal", "Shallow").child(shape);
        let find = if let Some(restriction) = restriction { find.child(Element::new("m:Restriction").child(restriction)) } else { find };
        find.child(folders)
    }

    /// The series the server named: the `UID` asked about and the id of the master that has it, the
    /// pairs in the order the server answered them. Items that are not a series' master, or a
    /// `UID` that wasn't asked for or was cut short, are passed over.
    pub fn answer(&self, reply: &Reply) -> Result<Vec<(String, String)>, Error> {
        let messages = reply.messages("FindItem")?;
        let [message] = messages.as_slice() else { return Err(Error::Unexpected) };
        let node = message.ok()?;
        let mut out = Vec::with_capacity(self.uids.len());
        let Some(items) = node.child_in(MESSAGES, "RootFolder").and_then(|root| root.child_in(TYPES, "Items")) else { return Ok(out) };
        for item in items.children.iter().filter(|c| *c.namespace == *TYPES && c.name == "CalendarItem") {
            let id = item.child_in(TYPES, "ItemId").and_then(|n| n.attribute("Id")).filter(|id| valid_id(id));
            let uid = item.child_in(TYPES, "UID").map(|n| n.text.trim());
            let kind = item.child_in(TYPES, "CalendarItemType").and_then(|n| item_kind(&n.text));
            if kind != Some(ItemKind::Master) {
                continue;
            }
            if let (Some(id), Some(uid)) = (id, uid)
                && self.uids.iter().any(|asked| asked == uid)
            {
                out.push((uid.to_owned(), id.to_owned()));
            }
        }
        Ok(out)
    }
}

/// A series of the calendar, whole, as `GetItem` has it: its own event, and the rule it repeats
/// by. [`GetCalendarMasters`] reads one; a series without a usable id or a time isn't one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MasterItem {
    /// The series' own id, as the server has it.
    pub id: String,
    /// The id's change key, as the server has it; empty where it said none that is one.
    pub change_key: String,
    /// The `UID` the series is known by, wherever it is; empty where the server said none.
    pub uid: String,
    /// The series' subject; empty where the server said none.
    pub title: String,
    /// Where it happens, as text; empty where the server said none.
    pub location: String,
    /// The series' description, as plain text; empty where the server said none.
    pub description: String,
    /// When its first occurrence begins, as an instant in UTC.
    pub start: Timestamp,
    /// When its first occurrence ends, as an instant in UTC; the instant it begins where the
    /// server said none that could be read (an end before a start is the start).
    pub end: Timestamp,
    /// Whether its occurrences take the whole day (`IsAllDayEvent`).
    pub all_day: bool,
    /// How it shows the time its occurrences take.
    pub show_as: ShowAs,
    /// Whether it is private (`Sensitivity`).
    pub private: bool,
    /// Whether it was cancelled (`IsCancelled`).
    pub cancelled: bool,
    /// How important it is.
    pub importance: Importance,
    /// What the account's owner answered, when the series is somebody else's meeting.
    pub response: Response,
    /// The categories it carries, as names.
    pub categories: Vec<String>,
    /// Remind this many minutes before the start of an occurrence; `None` when no reminder is set.
    pub reminder_minutes: Option<u32>,
    /// How the series repeats, when its rule can be said as the model says it. A rule that can't
    /// be — a monthly or a yearly rule that counts a day of the month the series' own day is not —
    /// is `None`, and the engine reads the series' occurrences as events of their own.
    pub recurrence: Option<Recurrence>,
    /// The day its rule counts from, in the zone the series was made in: the day of its first
    /// occurrence there, which may be the day before or after the one its `start` says here.
    pub series_day: Option<Date>,
    /// Who organizes the meeting; `None` for an appointment.
    pub organizer: Option<Address>,
    /// The people invited, and what each answered; the optional ones say so.
    pub attendees: Vec<Attendee>,
    /// The zone the series was made in, as Microsoft names it (`Russian Standard Time`): its rule
    /// counts that clock's days. Empty when the server said none.
    pub zone: String,
    /// Whether the series keeps files with it.
    pub attachments: bool,
}

impl MasterItem {
    /// The series as an event of its own, its rule and the description with it. Who organizes it
    /// this doesn't say: the account's own address, which the engine knows, does.
    pub fn event(&self) -> RemoteEvent {
        RemoteEvent {
            id: self.id.clone(),
            change_key: self.change_key.clone(),
            uid: self.uid.clone(),
            title: self.title.clone(),
            location: self.location.clone(),
            description: self.description.clone(),
            start: self.start,
            end: self.end.max(self.start),
            all_day: self.all_day,
            show_as: self.show_as,
            private: self.private,
            cancelled: self.cancelled,
            kind: RemoteEventKind::SeriesMaster,
            importance: self.importance,
            response: self.response,
            categories: self.categories.clone(),
            reminder_minutes: self.reminder_minutes,
            attachments: self.attachments,
            start_zone: self.zone.clone(),
            organizer: self.organizer.clone(),
            attendees: self.attendees.clone(),
            recurrence: self.recurrence.clone(),
            series_day: self.series_day,
            ..RemoteEvent::default()
        }
    }
}

/// The request `GetItem` of several series of a calendar, whole (`AllProperties`, with the body as
/// plain text), by name: the ids the engine knows a series by, and those [`FindSeries`] found for
/// its `UID`s. A hundred to a request ([`MAX_MASTER_PAGE`]).
///
/// A series the server no longer has answers with an error of its own and goes into
/// [`MastersPage::gone`]: a calendar view can't tell a series that ended from one that was
/// deleted, and this is the only way to ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetCalendarMasters {
    ids: Vec<String>,
}

impl GetCalendarMasters {
    /// Asks for the masters with these ids, the first [`MAX_MASTERS_ASKED`] of them that are ids.
    pub fn new(ids: &[String]) -> Self {
        Self { ids: ids.iter().filter(|id| valid_id(id)).take(MAX_MASTERS_ASKED).cloned().collect() }
    }

    /// The ids asked about, in order.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    /// Whether there is nothing to ask.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The operation as the schema has it: `GetItem` with `AllProperties` and the body as text,
    /// and what that shape may leave out asked for by name (`UID`, `Recurrence`).
    pub fn element(&self) -> Element {
        let uri = |name: &str| Element::new("t:FieldURI").attr("FieldURI", name);
        let shape = Element::new("m:ItemShape")
            .child(Element::new("t:BaseShape").text("AllProperties"))
            .child(Element::new("m:BodyType").text("Text"))
            .child(
                Element::new("t:AdditionalProperties")
                    .child(uri("calendar:UID"))
                    .child(uri("calendar:Recurrence"))
                    .child(uri("item:Categories"))
                    .child(uri("item:ReminderIsSet"))
                    .child(uri("item:ReminderMinutesBeforeStart")),
            );
        let ids = self.ids().iter().fold(Element::new("m:ItemIds"), |all, id| all.child(Element::new("t:ItemId").attr("Id", id)));
        Element::new("m:GetItem").child(shape).child(ids)
    }

    /// What the server said of each series asked about, in the order asked: its master, whole, or
    /// `None` where it was left out — a series the server no longer has goes into `gone`, and one
    /// whose answer couldn't be read into `passed_over`. A busy server is [`Error::Busy`] for the
    /// whole request.
    pub fn answer(&self, reply: &Reply) -> Result<MastersPage, Error> {
        let messages = reply.messages("GetItem")?;
        let mut page = MastersPage { answered: self.ids.len(), ..MastersPage::default() };
        for (id, message) in self.ids.iter().zip(&messages) {
            match message.ok() {
                Ok(node) => match node
                    .child_in(MESSAGES, "Items")
                    .and_then(|items| items.children.iter().find(|c| *c.namespace == *TYPES))
                    .and_then(master_item)
                {
                    Some(master) => page.masters.push(master),
                    None => page.passed_over = page.passed_over.saturating_add(1),
                },
                Err(busy @ Error::Busy { .. }) => return Err(busy),
                Err(Error::Server(ResponseCode::ItemNotFound)) => page.gone.push(id.clone()),
                Err(_) => page.passed_over = page.passed_over.saturating_add(1),
            }
        }
        Ok(page)
    }
}

/// What the page of a masters request said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MastersPage {
    /// How many ids the page asked about.
    pub answered: usize,
    /// The series it answered for, whole.
    pub masters: Vec<MasterItem>,
    /// The ids of the series the server no longer has.
    pub gone: Vec<String>,
    /// The ids whose answer couldn't be read, none of them taken in: a series it happened to is
    /// neither here nor in `gone`.
    pub passed_over: usize,
}

// ---- the readers of one item ----------------------------------------------------------------------------

/// A listed item of the view. Without a usable id, or a kind that isn't one, it is not read; a
/// time that can't be read makes it not read either, for nothing of where it happens could say
/// when it does. What a server left out is read as nothing said (E7).
fn view_item(item: &Node) -> Option<ViewItem> {
    let id_node = item.child_in(TYPES, "ItemId")?;
    let id = id_node.attribute("Id").filter(|id| valid_id(id))?;
    Some(ViewItem {
        id: id.to_owned(),
        change_key: id_node.attribute("ChangeKey").filter(|key| valid_id(key)).unwrap_or_default().to_owned(),
        kind: item_kind(item.child_in(TYPES, "CalendarItemType").map_or("", |n| n.text.trim()))?,
        uid: line(item.child_in(TYPES, "UID").map_or("", |n| n.text.trim()), MAX_KEY),
        title: text(item, "Subject"),
        location: text(item, "Location"),
        start: time(item, "Start")?,
        end: time(item, "End").unwrap_or_default(),
        original: time(item, "RecurrenceId").or_else(|| time(item, "OriginalStart")),
        all_day: flag(item, "IsAllDayEvent"),
        cancelled: flag(item, "IsCancelled"),
        show_as: show_as(item),
        private: sensitivity(item),
        importance: importance(item),
        response: response(item),
        categories: categories(item),
        reminder_minutes: reminder(item),
    })
}

/// A series as `GetItem` has it ([`MasterItem`]'s reader); the limits of the view item's apply.
fn master_item(item: &Node) -> Option<MasterItem> {
    let id_node = item.child_in(TYPES, "ItemId")?;
    let id = id_node.attribute("Id").filter(|id| valid_id(id))?;
    let start = time(item, "Start")?;
    let end = time(item, "End").unwrap_or(start);
    let (recurrence, series_day) = recurrence_of(item, start);
    Some(MasterItem {
        id: id.to_owned(),
        change_key: id_node.attribute("ChangeKey").filter(|key| valid_id(key)).unwrap_or_default().to_owned(),
        uid: line(item.child_in(TYPES, "UID").map_or("", |n| n.text.trim()), MAX_KEY),
        title: text(item, "Subject"),
        location: text(item, "Location"),
        description: body(item),
        start,
        end: end.max(start),
        all_day: flag(item, "IsAllDayEvent"),
        show_as: show_as(item),
        private: sensitivity(item),
        cancelled: flag(item, "IsCancelled"),
        importance: importance(item),
        response: response(item),
        categories: categories(item),
        reminder_minutes: reminder(item),
        recurrence,
        series_day,
        organizer: item.child_in(TYPES, "Organizer").and_then(person),
        attendees: attendees(item),
        zone: item.child_in(TYPES, "StartTimeZone").and_then(|n| n.attribute("Id")).map(|name| line(name, MAX_LINE)).unwrap_or_default(),
        attachments: flag(item, "HasAttachments"),
    })
}

/// A series' rule and the day it counts from ([MS-OXWSCAL]'s `Recurrence`: a pattern and a
/// range), when they can be said as the model says them. `start` is the series' own start, as
/// an instant; `zone` its clock where the server named one, which is the clock the schema says
/// a pattern's days are named by. The day the rule counts from is the day of that start, in that
/// clock — with no clock named, the day of the instant as it was read (UTC), which the model
/// shifts by the day of the first occurrence it is told.
fn rule_of(rule: &Node, start: Timestamp, zone: Option<Zone>) -> Option<(Recurrence, Date)> {
    let day = wall_day(start, zone);
    let mut made = Recurrence { freq: Freq::Weekly, ..Recurrence::default() };
    let mut said = false;
    for child in rule.children.iter().filter(|c| *c.namespace == *TYPES) {
        match child.name.as_str() {
            "DailyRecurrence" => {
                made.freq = Freq::Daily;
                made.interval = whole(child, "Interval").unwrap_or(1);
                said = true;
            }
            "WeeklyRecurrence" => {
                made.freq = Freq::Weekly;
                made.interval = whole(child, "Interval").unwrap_or(1);
                made.by_day = weekdays(child);
                said = true;
            }
            "MonthlyRecurrence" => {
                made.freq = Freq::Monthly;
                made.interval = whole(child, "Interval").unwrap_or(1);
                let day_of_month = whole(child, "DayOfMonth");
                let nth = nth_weekday(child, "DayOfWeekIndex");
                let days = weekdays(child);
                // The series' own day of the month, the model says by the day its start is on;
                // a rule that counts another (one this can't say) is not one to keep.
                if day_of_month.is_some_and(|number| number == u32::from(day.day)) {
                    said = true;
                } else if let (Some(nth), days) = (nth, days)
                    && !days.is_empty()
                {
                    made.nth = Some(nth);
                    made.by_day = days;
                    said = true;
                }
            }
            "YearlyRecurrence" => {
                made.freq = Freq::Yearly;
                let day_of_month = whole(child, "DayOfMonth");
                let month = child.child_in(TYPES, "Month").map_or(0, |n| month_of(n.text.trim()));
                let nth = nth_weekday(child, "DayOfWeekIndex");
                let days = weekdays(child);
                if day_of_month.is_some_and(|number| number == u32::from(day.day)) && month != 0 && day.month == month {
                    said = true;
                } else if let (Some(nth), days) = (nth, days)
                    && month != 0
                    && !days.is_empty()
                {
                    made.nth = Some(nth);
                    made.by_day = days;
                    said = true;
                }
            }
            // Ranges: a series that goes on for ever says none of either.
            "NoEndRecurrence" => {}
            "NumberedRecurrence" => made.count = whole(child, "NumberOfOccurrences"),
            "EndDateRecurrence" => made.until = child.child_in(TYPES, "EndDate").and_then(|n| Date::parse_iso(n.text.trim())),
            // A pattern this program doesn't know (a task's regeneration, say) is none.
            _ => return None,
        }
    }
    said.then_some((made, day))
}

/// A series' rule and the day it counts from, read of the item; `None` where it said nothing that
/// could be said. (Its zone comes with the item, not the rule.)
fn recurrence_of(item: &Node, start: Timestamp) -> (Option<Recurrence>, Option<Date>) {
    let zone = item.child_in(TYPES, "StartTimeZone").and_then(|n| n.attribute("Id")).and_then(Zone::named);
    item.child_in(TYPES, "Recurrence").and_then(|rule| rule_of(rule, start, zone)).map_or((None, None), |(made, day)| (Some(made), Some(day)))
}

// ---- the small readers, shared by both ----------------------------------------------------------------------------

/// The time an element says, as an instant in UTC.
fn time(item: &Node, name: &str) -> Option<Timestamp> {
    item.child_in(TYPES, name).and_then(|n| mailcraft_time::iso_to_timestamp(n.text.trim(), 0))
}

/// An instant as the schema writes one, in UTC: `2026-10-14T16:00:00Z`.
fn stamp(at: Timestamp) -> String {
    let utc = DateTime::from_timestamp(at, 0);
    format!("{}Z", utc.iso())
}

/// The text of an element, on one line, `MAX_LINE` characters at the most.
fn text(item: &Node, name: &str) -> String {
    line(item.child_in(TYPES, name).map_or("", |n| n.text.trim()), MAX_LINE)
}

/// The body of an item as plain text (asked for as text), on one line, at most [`MAX_TEXT`]
/// characters: what the model keeps of a description.
fn body(item: &Node) -> String {
    line(item.child_in(TYPES, "Body").map_or("", |n| n.text.trim()), MAX_TEXT)
}

/// `text` with its runs of space made one line, at most `most` characters.
fn line(text: &str, most: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    one_line.chars().take(most).collect()
}

fn flag(item: &Node, name: &str) -> bool {
    item.child_in(TYPES, name).is_some_and(|n| n.text.trim().eq_ignore_ascii_case("true"))
}

/// A whole number element; `None` where it says none that can be one.
fn whole(item: &Node, name: &str) -> Option<u32> {
    item.child_in(TYPES, name).and_then(|n| n.text.trim().parse().ok())
}

/// The days of an element's list, as the model counts them; an empty list where none could be
/// read. Of the schema's weekly words, `Day` is every day, `Weekday` the five of them and
/// `WeekendDay` the two (a daily rule with the interval of the week says the first, a `Weekly`
/// one with every day, and the model keeps either as what it says).
fn weekdays(item: &Node) -> Vec<Weekday> {
    let Some(list) = item.child_in(TYPES, "DaysOfWeek") else { return Vec::new() };
    for name in list.text.split_whitespace() {
        match name.trim() {
            "Day" => return Weekday::ALL.to_vec(),
            "Weekday" => return Weekday::ALL[..5].to_vec(),
            "WeekendDay" => return Weekday::ALL[5..].to_vec(),
            _ => {}
        }
    }
    list.text
        .split_whitespace()
        .filter_map(|name| match name.trim() {
            "Monday" => Some(Weekday::Mon),
            "Tuesday" => Some(Weekday::Tue),
            "Wednesday" => Some(Weekday::Wed),
            "Thursday" => Some(Weekday::Thu),
            "Friday" => Some(Weekday::Fri),
            "Saturday" => Some(Weekday::Sat),
            "Sunday" => Some(Weekday::Sun),
            _ => None,
        })
        .collect()
}

/// The `nth` a `DayOfWeekIndex` names (the schema's `First` to `Fourth`, and `Last`), as the
/// model counts it (1 to 5, -1 for the last).
fn nth_weekday(item: &Node, name: &str) -> Option<i8> {
    item.child_in(TYPES, name)
        .map(|n| match n.text.trim() {
            "First" => 1,
            "Second" => 2,
            "Third" => 3,
            "Fourth" => 4,
            "Last" => -1,
            _ => 0,
        })
        .filter(|nth| *nth != 0)
}

/// The month a `Month` element names, 1 to 12; 0 for none that could be read.
fn month_of(name: &str) -> u8 {
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    (MONTHS.iter().position(|month| month.eq_ignore_ascii_case(name.trim()))).map_or(0, |at| (at as u8).saturating_add(1))
}

/// How the item shows the time it takes ([MS-OXWSCAL]'s `LegacyFreeBusyStatus`).
fn show_as(item: &Node) -> ShowAs {
    match item.child_in(TYPES, "LegacyFreeBusyStatus").map_or("", |n| n.text.trim()) {
        "Free" => ShowAs::Free,
        "Tentative" => ShowAs::Tentative,
        "OOF" => ShowAs::OutOfOffice,
        // `Busy`, `NoData` and nothing said.
        _ => ShowAs::Busy,
    }
}

/// What the owner answered to somebody else's meeting ([MS-OXWSCAL]'s `MyResponseType`): a
/// meeting the owner organizes is no answer to give, and the item of a meeting says who organizes
/// it by the address.
fn response(item: &Node) -> Response {
    match item.child_in(TYPES, "MyResponseType").map_or("", |n| n.text.trim()) {
        "Accept" => Response::Accepted,
        "Tentative" => Response::Tentative,
        "Decline" => Response::Declined,
        // "Organizer" is said by `is_organizer` of the event, not by this.
        _ => Response::None,
    }
}

/// Whether the item is private (`Sensitivity`; the schema's `Normal`, `Personal`, `Private` and
/// `Confidential`; the last three are said of the model's one mark `private`).
fn sensitivity(item: &Node) -> bool {
    matches!(item.child_in(TYPES, "Sensitivity").map_or("", |n| n.text.trim()), "Personal" | "Private" | "Confidential")
}

fn importance(item: &Node) -> Importance {
    match item.child_in(TYPES, "Importance").map_or("", |n| n.text.trim()) {
        "Low" => Importance::Low,
        "High" => Importance::High,
        _ => Importance::Normal,
    }
}

/// The categories the item carries, as names.
fn categories(item: &Node) -> Vec<String> {
    let Some(list) = item.child_in(TYPES, "Categories") else { return Vec::new() };
    list.children.iter().take(MAX_CATEGORIES).map(|one| line(&one.text, MAX_LINE)).filter(|name| !name.is_empty()).collect()
}

/// The minutes before the start a reminder is shown; `None` where none is set, and for a
/// reminder the server said nothing of.
fn reminder(item: &Node) -> Option<u32> {
    flag(item, "ReminderIsSet").then(|| whole(item, "ReminderMinutesBeforeStart")).flatten()
}

/// A `Mailbox` element as an address (the reader the mail items share).
fn person(node: &Node) -> Option<Address> {
    node.child_in(TYPES, "Mailbox").and_then(crate::items::mailbox)
}

/// The people invited to an item ([MS-OXWSCAL]'s attendees): the required ones and the optional
/// ones, each with the answer they gave; a resource (a room, a screen) is passed over.
fn attendees(item: &Node) -> Vec<Attendee> {
    let mut out = Vec::new();
    for (name, optional) in [("RequiredAttendees", false), ("OptionalAttendees", true)] {
        let Some(list) = item.child_in(TYPES, name) else { continue };
        for one in list.children.iter().filter(|c| *c.namespace == *TYPES && c.name == "Attendee") {
            let Some(address) = one.child_in(TYPES, "Mailbox").and_then(crate::items::mailbox) else { continue };
            let answered = match one.child_in(TYPES, "ResponseType").map_or("", |n| n.text.trim()) {
                "Accept" => Response::Accepted,
                "Tentative" => Response::Tentative,
                "Decline" => Response::Declined,
                _ => Response::None,
            };
            out.push(Attendee { address, optional, response: answered });
        }
    }
    out
}

/// The day an instant falls on, on the clock of `zone` where there is one, else on the clock it
/// was read by (UTC).
fn wall_day(at: Timestamp, zone: Option<Zone>) -> Date {
    zone.map_or_else(|| DateTime::from_timestamp(at, 0).date, |zone| zone.wall(at).date)
}
