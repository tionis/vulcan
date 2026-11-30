//! Parsing, round-trip, editing and expansion over the vendor-style fixtures
//! in `testdata/vendors/` (synthetic files modelled on real exports).

use jiff::tz::TimeZone;
use jiff::Timestamp;

use super::contentline::{escape_text, Document, Edit};
use super::ical::{project, Trigger};
use super::occurrences::{occurrences, OccurrenceTime, Occurrences, Window, DEFAULT_SERIES_LIMIT};
use super::tz::{ZoneResolver, ZoneSource};
use super::vcard;

const GOOGLE: &str = include_str!("testdata/vendors/google.ics");
const APPLE: &str = include_str!("testdata/vendors/apple.ics");
const OUTLOOK: &str = include_str!("testdata/vendors/outlook.ics");
const SERVER: &str = include_str!("testdata/vendors/caldav-server.ics");
const APPLE_CARDS: &str = include_str!("testdata/vendors/apple.vcf");
const GOOGLE_CARDS: &str = include_str!("testdata/vendors/google.vcf");

const ALL: [(&str, &str); 6] = [
    ("google.ics", GOOGLE),
    ("apple.ics", APPLE),
    ("outlook.ics", OUTLOOK),
    ("caldav-server.ics", SERVER),
    ("apple.vcf", APPLE_CARDS),
    ("google.vcf", GOOGLE_CARDS),
];

fn expand(text: &str, from: &str, to: &str, zone: &str) -> Occurrences {
    let document = Document::parse(text);
    let (calendar, roots) = project(&document);
    assert!(
        calendar.diagnostics.is_empty(),
        "{:?}",
        calendar.diagnostics
    );
    let (zones, diagnostics) = ZoneResolver::from_calendar(&document, &roots);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    occurrences(
        &calendar,
        &zones,
        &Window {
            from: from.parse().unwrap(),
            to: to.parse().unwrap(),
            zone: TimeZone::get(zone).unwrap(),
            series_limit: DEFAULT_SERIES_LIMIT,
        },
    )
}

fn local_starts(result: &Occurrences) -> Vec<String> {
    result
        .occurrences
        .iter()
        .map(|occurrence| match &occurrence.start {
            OccurrenceTime::Date(date) => date.to_string(),
            OccurrenceTime::Floating(local) | OccurrenceTime::Instant { local, .. } => {
                local.to_string()
            }
        })
        .collect()
}

#[test]
fn fixtures_use_crlf_and_round_trip_byte_for_byte() {
    for (name, text) in ALL {
        assert!(text.contains("\r\n"), "{name} lost its CRLF line breaks");
        let document = Document::parse(text);
        assert!(
            document.diagnostics().is_empty(),
            "{name}: {:?}",
            document.diagnostics()
        );
        assert_eq!(document.apply(&[]), text, "{name} did not round-trip");
    }
}

#[test]
fn editing_one_property_changes_only_its_line() {
    let document = Document::parse(GOOGLE);
    let index = document
        .lines()
        .iter()
        .position(|line| line.name == "SUMMARY" && line.value == "Team sync")
        .unwrap();
    let mut summary = document.lines()[index].clone();
    summary.value = escape_text("Team sync, renamed");
    let edited = document.apply(&[Edit::Replace(index, summary)]);
    let before: Vec<&str> = GOOGLE.split("\r\n").collect();
    let after: Vec<&str> = edited.split("\r\n").collect();
    assert_eq!(before.len(), after.len());
    let changed: Vec<(&str, &str)> = before
        .iter()
        .zip(&after)
        .filter(|(left, right)| left != right)
        .map(|(left, right)| (*left, *right))
        .collect();
    assert_eq!(
        changed,
        [("SUMMARY:Team sync", "SUMMARY:Team sync\\, renamed")]
    );
}

#[test]
fn google_export() {
    let document = Document::parse(GOOGLE);
    let (calendar, _) = project(&document);
    assert_eq!(calendar.default_timezone.as_deref(), Some("Europe/Berlin"));
    let master = &calendar.events[0];
    assert_eq!(master.attendees[0].name.as_deref(), Some("Alex Example"));
    assert!(master
        .description
        .as_deref()
        .unwrap()
        .contains("ccc\n\nLearn more"));
    assert_eq!(
        master.alarms[0].trigger,
        Some(Trigger::Relative {
            offset: super::ical::IcalDuration::parse("-PT10M").unwrap(),
            related_to_end: false,
        })
    );
    let result = expand(
        GOOGLE,
        "2026-11-01T00:00:00Z",
        "2027-01-01T00:00:00Z",
        "Europe/Berlin",
    );
    assert_eq!(
        local_starts(&result),
        [
            "2026-11-03T10:00:00",
            "2026-11-10T10:00:00",
            "2026-11-24T10:00:00",
            "2026-12-01T15:00:00",
            "2026-12-08T10:00:00",
            "2026-12-15T10:00:00",
            "2026-12-22T10:00:00",
            "2026-12-24",
        ]
    );
    assert!(result.occurrences[3].overridden);
}

#[test]
fn apple_export() {
    let document = Document::parse(APPLE);
    let (calendar, roots) = project(&document);
    let book_club = &calendar.events[0];
    assert_eq!(
        book_club.location.as_deref(),
        Some("Example Library\n1 Main Street\nSpringfield")
    );
    let structured = document
        .lines()
        .iter()
        .find(|line| line.name == "X-APPLE-STRUCTURED-LOCATION")
        .unwrap();
    assert_eq!(
        structured.param_value("X-ADDRESS"),
        Some(r"1 Main Street\\nSpringfield")
    );
    assert_eq!(structured.value, "geo:40.000000,-75.000000");
    let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
    assert_eq!(
        zones.resolve("America/New_York").unwrap().source,
        ZoneSource::Iana
    );

    let result = expand(
        APPLE,
        "2026-11-01T00:00:00Z",
        "2027-06-01T00:00:00Z",
        "America/New_York",
    );
    let book_club: Vec<String> = result
        .occurrences
        .iter()
        .filter(|occurrence| occurrence.summary.as_deref() == Some("Book club"))
        .map(|occurrence| occurrence.span.0.to_string())
        .collect();
    assert_eq!(
        book_club,
        [
            "2026-11-05T23:00:00Z",
            "2026-12-03T23:00:00Z",
            "2027-01-07T23:00:00Z",
            "2027-02-04T23:00:00Z",
            "2027-03-04T23:00:00Z",
            // Daylight saving time started on 14 March: 18:00 EDT.
            "2027-04-01T22:00:00Z",
        ]
    );
    let weekend = result
        .occurrences
        .iter()
        .find(|occurrence| occurrence.all_day)
        .unwrap();
    assert_eq!(
        weekend.end,
        OccurrenceTime::Date(jiff::civil::date(2026, 11, 28))
    );
}

#[test]
fn outlook_export_with_windows_and_custom_zones() {
    let document = Document::parse(OUTLOOK);
    let (calendar, roots) = project(&document);
    assert!(calendar.events[0].uid.as_deref().unwrap().len() > 100);
    assert_eq!(calendar.events[0].summary.as_deref(), Some("Lecture"));
    let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
    assert_eq!(
        zones.resolve("W. Europe Standard Time").unwrap().source,
        ZoneSource::Windows
    );
    assert_eq!(
        zones.resolve("Customized Time Zone").unwrap().source,
        ZoneSource::Embedded
    );

    let result = expand(
        OUTLOOK,
        "2026-11-30T00:00:00Z",
        "2027-01-31T00:00:00Z",
        "Europe/Berlin",
    );
    let lectures: Vec<String> = result
        .occurrences
        .iter()
        .filter(|occurrence| occurrence.summary.as_deref() == Some("Lecture"))
        .map(|occurrence| occurrence.span.0.to_string())
        .collect();
    assert_eq!(lectures.len(), 8, "{lectures:?}");
    assert!(!lectures.contains(&"2026-12-07T08:00:00Z".to_string()));
    assert!(!lectures.contains(&"2026-12-09T08:00:00Z".to_string()));
    assert_eq!(
        lectures.last().map(String::as_str),
        Some("2026-12-30T08:00:00Z")
    );
    let exam = result
        .occurrences
        .iter()
        .find(|occurrence| occurrence.summary.as_deref() == Some("Exam"))
        .unwrap();
    assert_eq!(
        exam.span.0,
        "2026-12-15T13:00:00Z".parse::<Timestamp>().unwrap()
    );
}

#[test]
fn server_feed_with_duplicates_floating_times_rdates_and_exdates() {
    let result = expand(
        SERVER,
        "2026-12-01T00:00:00Z",
        "2027-02-01T00:00:00Z",
        "Europe/Berlin",
    );
    assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
    assert!(result.diagnostics[0]
        .message
        .contains("feed-dup@example.invalid"));
    let summaries: Vec<&str> = result
        .occurrences
        .iter()
        .filter_map(|occurrence| occurrence.summary.as_deref())
        .collect();
    assert_eq!(
        summaries
            .iter()
            .filter(|summary| summary.starts_with("Talk"))
            .count(),
        2
    );
    let breakfast = result
        .occurrences
        .iter()
        .find(|occurrence| occurrence.summary.as_deref() == Some("Floating breakfast"))
        .unwrap();
    assert_eq!(breakfast.span.0.to_string(), "2026-12-03T07:00:00Z");
    let checks: Vec<String> = result
        .occurrences
        .iter()
        .filter(|occurrence| occurrence.summary.as_deref() == Some("Morning check"))
        .map(|occurrence| match &occurrence.start {
            OccurrenceTime::Instant { local, .. } => local.date().to_string(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        checks,
        [
            "2026-12-28",
            "2026-12-29",
            "2026-12-30",
            "2027-01-02",
            "2027-01-03",
            "2027-01-04",
            "2027-01-05",
            "2027-01-06",
            "2027-01-15"
        ]
    );
}

#[test]
fn contact_exports() {
    let apple = vcard::project(&Document::parse(APPLE_CARDS));
    assert!(apple.diagnostics.is_empty(), "{:?}", apple.diagnostics);
    let robin = &apple.contacts[0];
    assert_eq!(robin.emails[0].label.as_deref(), Some("Other"));
    assert_eq!(robin.emails[0].preference, Some(1));
    assert_eq!(robin.phones[1].label.as_deref(), Some("Studio"));
    assert_eq!(robin.addresses[0].locality, "Exampletown");
    assert_eq!(robin.urls[0].label.as_deref(), Some("HomePage"));
    assert_eq!(robin.birthday.unwrap().year, Some(1990));
    assert!(robin.has_photo);
    assert_eq!(robin.kind.as_deref(), Some("individual"));
    let group = &apple.contacts[1];
    assert_eq!(group.kind.as_deref(), Some("group"));
    assert_eq!(group.members.len(), 1);

    let google = vcard::project(&Document::parse(GOOGLE_CARDS));
    assert!(google.diagnostics.is_empty(), "{:?}", google.diagnostics);
    let kim = &google.contacts[0];
    assert_eq!(kim.urls[0].value, "https://kim.example.invalid");
    assert_eq!(kim.birthday.unwrap().year, None);
    assert_eq!(kim.nicknames, ["Kimmy"]);
    assert_eq!(kim.categories, ["myContacts", "starred"]);
}
