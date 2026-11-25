// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The calendar half of the stand-in: `FindItem` of a stretch (a `CalendarView`) and of the
//! calendar's series by their `UID`s, and `GetItem` of a series whole, held to the schemas of
//! [MS-OXWSCAL]. The test fills the mailbox's calendar with made-up items ([`Item`]): a series is
//! spelled out as its master and as every occurrence the view is to say, each occurrence carrying
//! the master's `UID`, so that the client's own reading of the series — of what a view says it
//! leaves to two — is what the test sees.
//!
//! Every time and date is ISO 8601 in UTC, written the way the client writes its windows
//! (`2026-10-14T16:00:00Z`): a stretch the client asks for is compared with them as text, which
//! says the same thing for the same clock, and the client always asks in UTC.

use crate::soap::{MESSAGES, TYPES};
use crate::standin::{Check, Refusal, State, error_message, invalid, response};
use crate::standin_mail::ok_message;
use crate::xml::{Node, escape};

/// A calendar item of the stand-in's mailbox: an appointment of its own, one occurrence (changed
/// or not) of a series, or a series itself (its master), as the test spells it out. The whole of
/// what it is says how every request answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Its id.
    pub id: String,
    /// Its change key; changes with every edit.
    pub change_key: String,
    /// What kind it is, as the schema says it: `Single`, `Occurrence`, `Exception` or
    /// `RecurringMaster` (a master, the only item a view never answers with).
    pub kind: String,
    /// The `UID` its series is known by, wherever that series is.
    pub uid: String,
    /// Its subject.
    pub subject: String,
    /// Where it happens.
    pub location: String,
    /// What it says, as plain text (a master's; a listed item answers without it).
    pub body: String,
    /// When it starts and ends, and when the series has it (`RecurrenceId`, of an occurrence or
    /// an exception), as ISO 8601 in UTC.
    pub start: String,
    pub end: String,
    pub when: String,
    /// How a master repeats: the rule as the schema writes it (the XML of the pattern and of the
    /// range, inside `t:Recurrence`); empty for one that doesn't.
    pub recurrence: String,
    /// The zone the series was made in, as Microsoft names it (`Russian Standard Time`); empty
    /// for one the server said nothing of.
    pub zone: String,
    /// Whether it takes the whole day.
    pub all_day: bool,
    /// Whether it was cancelled.
    pub cancelled: bool,
    /// How it shows the time it takes: `Free`, `Tentative`, `Busy`, `OOF` or `NoData`.
    pub show_as: String,
    /// Whether it is private: `Normal`, `Personal`, `Private` or `Confidential`.
    pub sensitivity: String,
    /// How much it matters: `Low`, `Normal` or `High`.
    pub importance: String,
    /// What the account's owner answered to somebody else's meeting (`Accept`, `Tentative` or
    /// `Decline`); empty for none.
    pub response: String,
    /// Its categories.
    pub categories: Vec<String>,
    /// How many minutes before the start a reminder is set; `None` for none.
    pub reminder: Option<u32>,
    /// Who organizes the meeting (name and address); `None` for an appointment.
    pub organizer: Option<(String, String)>,
    /// Who is invited (name, address and the answer each gave), required and optional.
    pub required: Vec<(String, String, String)>,
    pub optional: Vec<(String, String, String)>,
    /// Whether it keeps files with it.
    pub attachments: bool,
}

impl Default for Item {
    fn default() -> Self {
        Item {
            id: String::new(),
            change_key: "AQAAAA==".into(),
            kind: "Single".into(),
            uid: String::new(),
            subject: String::new(),
            location: String::new(),
            body: String::new(),
            start: String::new(),
            end: String::new(),
            when: String::new(),
            recurrence: String::new(),
            zone: String::new(),
            all_day: false,
            cancelled: false,
            show_as: "Busy".into(),
            sensitivity: "Normal".into(),
            importance: "Normal".into(),
            response: String::new(),
            categories: Vec::new(),
            reminder: None,
            organizer: None,
            required: Vec::new(),
            optional: Vec::new(),
            attachments: false,
        }
    }
}

impl Item {
    /// Whether it happens within the stretch, from `from` up to, not including, `to`: both as
    /// ISO 8601 in UTC, so that the text of them says the same thing.
    fn within(&self, from: &str, to: &str) -> bool {
        !self.kind.is_empty() && self.kind != "RecurringMaster" && self.start.as_str() < to && (self.end.as_str() > from || self.end.is_empty())
    }

    /// The item as a view answers with it: everything but its body, its rule and its people.
    fn listed(&self) -> String {
        let mut xml = format!(
            "<t:CalendarItem><t:ItemId Id=\"{}\" ChangeKey=\"{}\"/><t:CalendarItemType>{}</t:CalendarItemType>",
            escape(&self.id),
            escape(&self.change_key),
            escape(&self.kind)
        );
        if !self.uid.is_empty() {
            xml.push_str(&format!("<t:UID>{}</t:UID>", escape(&self.uid)));
        }
        xml.push_str(&self.said());
        xml.push_str("</t:CalendarItem>");
        xml
    }

    /// The item as the `IdOnly` answer names it: its id, its kind and its `UID`, nothing else.
    fn named(&self) -> String {
        format!(
            "<t:CalendarItem><t:ItemId Id=\"{}\" ChangeKey=\"{}\"/><t:CalendarItemType>{}</t:CalendarItemType><t:UID>{}</t:UID></t:CalendarItem>",
            escape(&self.id),
            escape(&self.change_key),
            escape(&self.kind),
            escape(&self.uid)
        )
    }

    /// The item as `GetItem` answers with it, whole: what a listing says, its body, its rule,
    /// its zone and its people.
    fn whole(&self) -> String {
        let mut xml = self.listed();
        if !self.recurrence.is_empty() {
            xml = xml.replacen("</t:CalendarItem>", &format!("<t:Recurrence>{}</t:Recurrence></t:CalendarItem>", self.recurrence), 1);
        }
        let extra = format!(
            "{}{}{}{}",
            if self.body.is_empty() { String::new() } else { format!("<t:Body BodyType=\"Text\">{}</t:Body>", escape(&self.body)) },
            if self.zone.is_empty() { String::new() } else { format!("<t:StartTimeZone Id=\"{}\"/>", escape(&self.zone)) },
            people("RequiredAttendees", &self.required),
            people("OptionalAttendees", &self.optional),
        );
        if !extra.is_empty() {
            xml = xml.replacen("</t:CalendarItem>", &format!("{extra}</t:CalendarItem>"), 1);
        }
        xml
    }

    /// What every answer says of it, whatever the shape.
    fn said(&self) -> String {
        let mut xml = String::new();
        if !self.subject.is_empty() {
            xml.push_str(&format!("<t:Subject>{}</t:Subject>", escape(&self.subject)));
        }
        xml.push_str(&format!("<t:Sensitivity>{}</t:Sensitivity>", escape(&self.sensitivity)));
        xml.push_str(&format!("<t:Start>{}</t:Start>", escape(&self.start)));
        xml.push_str(&format!("<t:End>{}</t:End>", escape(&self.end)));
        if !self.when.is_empty() {
            xml.push_str(&format!(
                "<t:RecurrenceId>{}</t:RecurrenceId><t:OriginalStart>{}</t:OriginalStart>",
                escape(&self.when),
                escape(&self.when)
            ));
        }
        xml.push_str(&format!("<t:Location>{}</t:Location>", escape(&self.location)));
        xml.push_str(&format!("<t:IsAllDayEvent>{}</t:IsAllDayEvent>", self.all_day));
        xml.push_str(&format!("<t:LegacyFreeBusyStatus>{}</t:LegacyFreeBusyStatus>", escape(&self.show_as)));
        xml.push_str(&format!("<t:MyResponseType>{}</t:MyResponseType>", escape(&self.response)));
        if self.cancelled {
            xml.push_str("<t:IsCancelled>true</t:IsCancelled>");
        }
        xml.push_str(&format!("<t:Importance>{}</t:Importance>", escape(&self.importance)));
        if let Some(who) = &self.organizer {
            xml.push_str(&format!(
                "<t:Organizer><t:Mailbox><t:Name>{}</t:Name><t:EmailAddress>{}</t:EmailAddress></t:Mailbox></t:Organizer>",
                escape(&who.0),
                escape(&who.1)
            ));
        }
        if !self.categories.is_empty() {
            xml.push_str(&format!(
                "<t:Categories><t:String>{}</t:String></t:Categories>",
                self.categories.iter().map(|one| escape(one)).collect::<Vec<_>>().join("</t:String><t:String>")
            ));
        }
        xml.push_str(&format!(
            "<t:ReminderIsSet>{}</t:ReminderIsSet>{}",
            self.reminder.is_some(),
            self.reminder.map_or(String::new(), |minutes| format!("<t:ReminderMinutesBeforeStart>{minutes}</t:ReminderMinutesBeforeStart>"))
        ));
        xml.push_str(&format!("<t:HasAttachments>{}</t:HasAttachments>", self.attachments));
        xml
    }
}

/// The people invited to an item, as the schema writes them.
fn people(name: &str, list: &[(String, String, String)]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let all = list
        .iter()
        .map(|(name_, address, answer)| {
            format!(
                "<t:Attendee><t:Mailbox><t:Name>{}</t:Name><t:EmailAddress>{}</t:EmailAddress></t:Mailbox><t:ResponseType>{}</t:ResponseType></t:Attendee>",
                escape(name_),
                escape(address),
                escape(answer)
            )
        })
        .collect::<String>();
    format!("<t:{name}>{all}</t:{name}>")
}

impl State {
    /// The calendar item `id`, if the mailbox has it.
    pub fn calendar_item(&self, id: &str) -> Option<&Item> {
        self.calendar.iter().find(|item| item.id == id)
    }

    /// `FindItem`: of a stretch (a `CalendarView`), the items that happen in it; of a
    /// restriction on the `UID`s, the series named by them. The folder must be the mailbox's own
    /// calendar; the shape names properties of a calendar's item and nothing else.
    pub(crate) fn find_calendar(&self, operation: &Node) -> Result<(u16, String, String), Refusal> {
        Check::is(operation, MESSAGES, "FindItem", &["Traversal"])?;
        Check::no_text(operation)?;
        let shape = Check::required(operation, operation.child_in(MESSAGES, "ItemShape"), "ItemShape")?;
        Check::is(shape, MESSAGES, "ItemShape", &[])?;
        let base = Check::required(shape, shape.child_in(TYPES, "BaseShape"), "BaseShape")?;
        Check::no_children(base)?;
        match base.text.trim() {
            "Default" | "IdOnly" => {}
            other => return Err(invalid(format!("the BaseShape {other} is not one this answers"))),
        }
        if let Some(extra) = shape.child_in(TYPES, "AdditionalProperties") {
            for uri in &extra.children {
                Check::is(uri, TYPES, "FieldURI", &["FieldURI"])?;
                let name = Check::attribute(uri, "FieldURI")?;
                let known = name == "calendar:UID"
                    || name == "calendar:RecurrenceId"
                    || name == "calendar:OriginalStart"
                    || name == "calendar:CalendarItemType"
                    || name == "calendar:IsAllDayEvent"
                    || name == "calendar:IsCancelled"
                    || name == "calendar:MyResponseType"
                    || name == "item:Sensitivity"
                    || name == "item:Importance"
                    || name == "item:Categories"
                    || name == "item:ReminderIsSet"
                    || name == "item:ReminderMinutesBeforeStart";
                if !known {
                    return Err(invalid(format!("the property {name} is not one this knows")));
                }
            }
        }
        let folders = Check::required(operation, operation.child_in(MESSAGES, "ParentFolderIds"), "ParentFolderIds")?;
        Check::is(folders, MESSAGES, "ParentFolderIds", &[])?;
        Check::no_text(folders)?;
        let [one] = folders.children.as_slice() else { return Err(invalid("ParentFolderIds names one folder")) };
        let by_name = one.is(TYPES, "DistinguishedFolderId").then(|| Check::attribute(one, "Id")).transpose()?;
        let calendar = self.folder("calendar", true).ok_or_else(|| invalid("no calendar"))?.id.clone();
        let by_id = if one.is(TYPES, "FolderId") { Check::attribute(one, "Id")?.to_owned() } else { String::new() };
        if by_name != Some("calendar") && by_id != calendar {
            return Err(invalid("FindItem reads the mailbox's own calendar"));
        }
        // A view of a stretch, or a restriction on `UID`s: how the answer is drawn up.
        let view = operation.child_in(MESSAGES, "CalendarView");
        let restriction = operation.child_in(MESSAGES, "Restriction");
        let (total, items) = match (view, restriction) {
            (Some(view), None) => {
                let from = Check::attribute(view, "StartDate")?.to_owned();
                let to = Check::attribute(view, "EndDate")?.to_owned();
                let all: Vec<String> = self.calendar.iter().filter(|item| item.within(&from, &to)).map(Item::listed).collect();
                (all.len(), all.concat())
            }
            (None, Some(restriction)) => {
                let asked: Vec<&str> = uids_of(restriction);
                if asked.is_empty() {
                    return Err(invalid("the restriction names a UID"));
                }
                let all: Vec<String> = self
                    .calendar
                    .iter()
                    .filter(|item| item.kind == "RecurringMaster" && asked.contains(&item.uid.as_str()))
                    .map(Item::named)
                    .collect();
                (all.len(), all.concat())
            }
            (None, None) => return Err(invalid("FindItem names a CalendarView or a Restriction")),
            _ => return Err(invalid("FindItem names a CalendarView or a Restriction, not both")),
        };
        let inner = ok_message(
            "FindItem",
            &format!("<m:RootFolder TotalCount=\"{total}\" IncludesLastItemInRange=\"true\"><t:Items>{items}</t:Items></m:RootFolder>"),
        );
        Ok((200, "NoError".into(), response("FindItem", &inner)))
    }

    /// `GetItem` of calendar items, whole: a series' rule, its description, its zone and its
    /// people, in the order asked. An id the calendar doesn't have is `ErrorItemNotFound`, as one
    /// that went between the asking and the answer ([`standin::State::gone_from_get_item`]).
    pub(crate) fn get_calendar_item(&self, operation: &Node) -> Result<(u16, String, String), Refusal> {
        Check::is(operation, MESSAGES, "GetItem", &[])?;
        let parts = Check::children(operation, MESSAGES, &["ItemShape", "ItemIds"])?;
        let shape = Check::required(operation, parts.first().copied().flatten(), "ItemShape")?;
        Check::is(shape, MESSAGES, "ItemShape", &[])?;
        let base = Check::required(shape, shape.child_in(TYPES, "BaseShape"), "BaseShape")?;
        Check::no_children(base)?;
        if base.text.trim() != "AllProperties" {
            return Err(invalid("the BaseShape of a calendar item is AllProperties"));
        }
        let ids_node = Check::required(operation, parts.get(1).copied().flatten(), "ItemIds")?;
        Check::is(ids_node, MESSAGES, "ItemIds", &[])?;
        Check::no_text(ids_node)?;
        let (mut messages, mut first) = (String::new(), String::new());
        for one in &ids_node.children {
            Check::is(one, TYPES, "ItemId", &["Id", "ChangeKey"])?;
            Check::empty(one)?;
            let id = Check::attribute(one, "Id")?;
            let code = match self.calendar_item(id).filter(|_| !self.gone_from_get_item.iter().any(|gone| gone == id)) {
                Some(item) => {
                    let xml = format!("<m:Items>{}</m:Items>", item.whole());
                    messages.push_str(&ok_message("GetItem", &xml));
                    "NoError"
                }
                None => {
                    messages.push_str(&error_message("GetItem", "ErrorItemNotFound"));
                    "ErrorItemNotFound"
                }
            };
            if first.is_empty() {
                first = code.to_owned();
            }
        }
        Ok((200, first, response("GetItem", &messages)))
    }
}

/// Whether a `GetItem` asks for a calendar item: it names a property of the calendar's own.
pub(crate) fn is_calendar_get(operation: &Node) -> bool {
    operation.child_in(MESSAGES, "ItemShape").and_then(|shape| shape.child_in(TYPES, "AdditionalProperties")).is_some_and(|extra| {
        extra.children.iter().any(|uri| {
            uri.is(TYPES, "FieldURI") && uri.attribute("FieldURI").is_some_and(|name| name == "calendar:UID" || name == "calendar:Recurrence")
        })
    })
}

/// Whether a `FindItem` asks about the calendar: a view of a stretch (`CalendarView`), or a
/// restriction on the calendar's own `UID`s — never the drafts' marker or the delete-check's
/// listing, which restrict a mail folder's items.
pub(crate) fn is_calendar_find(operation: &Node) -> bool {
    if operation.child_in(MESSAGES, "CalendarView").is_some() {
        return true;
    }
    let on_uid = |equal: &Node| {
        equal
            .children
            .iter()
            .find(|one| one.is(TYPES, "FieldURI"))
            .and_then(|one| one.attribute("FieldURI"))
            .is_some_and(|name| name == "calendar:UID")
    };
    operation.child_in(MESSAGES, "Restriction").is_some_and(|restriction| {
        restriction
            .children
            .iter()
            .filter(|child| child.is(TYPES, "Or"))
            .flat_map(|or| or.children.iter())
            .chain(restriction.children.iter().filter(|child| child.is(TYPES, "IsEqualTo")))
            .any(on_uid)
    })
}

/// The `UID`s a restriction names, of the `IsEqualTo` conditions it holds (`t:Or` of them, or
/// one of its own).
fn uids_of(node: &Node) -> Vec<&str> {
    node.children
        .iter()
        .filter(|child| child.is(TYPES, "IsEqualTo") || child.is(TYPES, "Or"))
        .flat_map(|child| {
            if child.is(TYPES, "Or") {
                child.children.iter().filter(|one| one.is(TYPES, "IsEqualTo")).collect::<Vec<_>>().into_iter().collect::<Vec<_>>()
            } else {
                vec![child]
            }
        })
        .filter_map(|equal| {
            equal
                .children
                .iter()
                .find(|one| one.is(TYPES, "FieldURIOrConstant"))
                .and_then(|one| one.children.iter().find(|constant| constant.is(TYPES, "Constant")))
                .and_then(|constant| constant.attribute("Value"))
        })
        .collect()
}
