//! The site's per-raid problems list (ADDON-SPEC 7.4) and the pure view builder used by
//! the window poller. Nothing starts the poller in this module; #155 owns that wiring.

use crate::key::{Refusal, Site};
use crate::raids::Raid;
use crate::savedvars::Reading;
use crate::upload::Refused;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub mod poller;

/// A successful `GET /api/helper/raids/{raid}/problems` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemsAnswer {
    pub raid: String,
    pub generated: i64,
    pub rejected: Vec<SiteProblem>,
    pub pending: Vec<SiteProblem>,
}

/// One refusal or record held by the site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteProblem {
    pub id: String,
    pub code: Option<String>,
    pub kind: String,
    pub key: Option<String>,
    pub at: i64,
}

impl ProblemsAnswer {
    pub fn parse(body: &Value) -> Option<Self> {
        let raid = text(body, "raid")?;
        let generated = body["generated"].as_i64()?;
        let rejected = body["rejected"]
            .as_array()?
            .iter()
            .map(|v| SiteProblem::parse(v, true))
            .collect::<Option<_>>()?;
        let pending = body["pending"]
            .as_array()?
            .iter()
            .map(|v| SiteProblem::parse(v, false))
            .collect::<Option<_>>()?;
        Some(Self {
            raid,
            generated,
            rejected,
            pending,
        })
    }
}

impl SiteProblem {
    fn parse(value: &Value, rejected: bool) -> Option<Self> {
        Some(Self {
            id: text(value, "id")?,
            code: if rejected {
                Some(text(value, "code")?)
            } else {
                None
            },
            kind: text(value, "type")?,
            key: if rejected {
                value["key"].as_str().map(str::to_string)
            } else {
                Some(text(value, "key")?)
            },
            at: value["at"].as_i64()?,
        })
    }
}

/// Why one problems request did not give a usable answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemsFailure {
    UnknownRaid,
    KeyRefused(Refusal),
    HelperOff,
    TryLater { retry_after: Option<u64> },
}

/// The raid details the problems view keeps, including cancelled raids that the normal
/// upcoming-raids list omits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemRaid {
    pub id: String,
    pub name: String,
    pub starts_at: i64,
    /// Unix seconds when the raid ends, retained so the window can name the last-list deadline.
    #[serde(default)]
    pub ends_at: i64,
    pub cancelled: bool,
}

impl From<&Raid> for ProblemRaid {
    fn from(raid: &Raid) -> Self {
        Self {
            id: raid.id.clone(),
            name: raid.name.clone(),
            starts_at: raid.starts_at,
            ends_at: raid.starts_at + raid.duration_min * 60,
            cancelled: false,
        }
    }
}

/// A refusal from this helper, with the raid preserved by the future poller. `Refused`
/// deliberately does not retain a raid today, so #155 supplies this small adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRefusal {
    pub raid: String,
    pub refusal: Refused,
}

/// Everything one pure build needs for a raid.
#[derive(Debug, Clone)]
pub struct ProblemsInput {
    pub raid: ProblemRaid,
    pub answer: Result<ProblemsAnswer, ProblemsFailure>,
    /// The snapshot's `bosses[].items[]` is the authoritative item-name table.
    pub snapshot: Option<Value>,
}

/// The serialisable data #155 will emit and #154 will render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProblemsView {
    pub raids: Vec<ProblemsRaidView>,
    pub refused_count: usize,
    pub waiting_count: usize,
    pub checked_at: Option<i64>,
    pub stale_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemsRaidView {
    pub id: String,
    pub name: String,
    pub starts_at: i64,
    /// Unix seconds when the raid ends, for the “Shown until” note after a raid.
    pub ends_at: i64,
    pub cancelled: bool,
    pub records: Vec<ProblemRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    Refused,
    Waiting,
}
impl Serialize for ProblemKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Refused => "refused",
            Self::Waiting => "waiting",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemRecord {
    pub id: String,
    pub kind: ProblemKind,
    pub at: i64,
    pub item: Option<String>,
    pub character: Option<String>,
    pub unnamed: bool,
    pub reason: String,
    pub sender: Option<String>,
    pub yours: bool,
}

/// Builds the view from the responses received in a pass. A retryable failure leaves that
/// raid's previous records in place and makes the result stale; auth/switch failures add no
/// records, and an unknown raid disappears.
/// Builds with production wording and no extra item-name source. #155 uses
/// `build_with_names` with the current site and the names it has observed.
pub fn build(
    inputs: Vec<ProblemsInput>,
    readings: &[Reading],
    own_refusals: &[OwnRefusal],
    previous: &ProblemsView,
) -> ProblemsView {
    build_with_names(
        inputs,
        readings,
        own_refusals,
        &HashMap::new(),
        Site::Production,
        previous,
    )
}

/// Builds with the caller's site and item names observed by the helper.
pub fn build_with_names(
    inputs: Vec<ProblemsInput>,
    readings: &[Reading],
    own_refusals: &[OwnRefusal],
    heard_item_names: &HashMap<i64, String>,
    site: Site,
    previous: &ProblemsView,
) -> ProblemsView {
    let old: HashMap<_, _> = previous.raids.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut raids = Vec::new();
    let mut checked_at = None;
    let mut stale = false;
    for input in inputs {
        match input.answer {
            Ok(answer) => {
                checked_at = Some(
                    checked_at.map_or(answer.generated, |time: i64| time.max(answer.generated)),
                );
                let records = records(
                    &input.raid.id,
                    &answer,
                    readings,
                    own_refusals,
                    input.snapshot.as_ref(),
                    heard_item_names,
                    site,
                );
                raids.push(ProblemsRaidView {
                    id: input.raid.id,
                    name: input.raid.name,
                    starts_at: input.raid.starts_at,
                    ends_at: input.raid.ends_at,
                    cancelled: input.raid.cancelled
                        || answer
                            .rejected
                            .iter()
                            .any(|record| record.code.as_deref() == Some("raid-cancelled")),
                    records,
                });
            }
            Err(ProblemsFailure::TryLater { .. }) => {
                stale = true;
                if let Some(old) = old.get(input.raid.id.as_str()) {
                    raids.push((*old).clone());
                }
            }
            Err(
                ProblemsFailure::UnknownRaid
                | ProblemsFailure::KeyRefused(_)
                | ProblemsFailure::HelperOff,
            ) => {}
        }
    }
    let (refused_count, waiting_count) = counts(&raids);
    ProblemsView {
        raids,
        refused_count,
        waiting_count,
        checked_at: checked_at.or(previous.checked_at),
        stale_at: stale.then_some(previous.checked_at).flatten(),
    }
}

fn records(
    raid: &str,
    answer: &ProblemsAnswer,
    readings: &[Reading],
    own: &[OwnRefusal],
    snapshot: Option<&Value>,
    heard_item_names: &HashMap<i64, String>,
    site: Site,
) -> Vec<ProblemRecord> {
    let own_ids: HashSet<_> = own
        .iter()
        .filter(|r| r.raid == raid)
        .map(|r| r.refusal.id.as_str())
        .collect();
    let names = Names::new(raid, readings, snapshot, heard_item_names);
    let mut records: Vec<_> = answer
        .rejected
        .iter()
        .map(|record| {
            named(
                record,
                ProblemKind::Refused,
                own_ids.contains(record.id.as_str()),
                &names,
                site,
            )
        })
        .collect();
    records.extend(
        answer
            .pending
            .iter()
            .filter(|record| answer.generated.saturating_sub(record.at) > 600)
            .map(|record| named(record, ProblemKind::Waiting, false, &names, site)),
    );
    records.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.id.cmp(&b.id)));
    records
}

struct Names {
    records: HashMap<String, Value>,
    items: HashMap<i64, String>,
}
impl Names {
    fn new(
        raid: &str,
        readings: &[Reading],
        snapshot: Option<&Value>,
        heard: &HashMap<i64, String>,
    ) -> Self {
        let mut records = HashMap::new();
        for reading in readings {
            for value in reading
                .awards
                .get(raid)
                .into_iter()
                .flatten()
                .chain(reading.operations.get(raid).into_iter().flatten())
            {
                add_record(&mut records, value);
            }
        }
        let mut items = HashMap::new();
        for boss in snapshot
            .and_then(|s| s["bosses"].as_array())
            .into_iter()
            .flatten()
        {
            for item in boss["items"].as_array().into_iter().flatten() {
                if let (Some(id), Some(name)) = (item["id"].as_i64(), item["name"].as_str()) {
                    items.insert(id, name.to_string());
                }
            }
        }
        items.extend(heard.iter().map(|(id, name)| (*id, name.clone())));
        Self { records, items }
    }
}
fn add_record(records: &mut HashMap<String, Value>, record: &Value) {
    if let Some(id) = record["id"].as_str().or_else(|| record["key"].as_str()) {
        records
            .entry(id.to_string())
            .or_insert_with(|| record.clone());
    }
    if let Some(award) = record.get("award") {
        add_record(records, award);
    }
}
fn named_source(value: &Value) -> Option<&Value> {
    if value["item"].is_i64() && value["char"].is_string() {
        Some(value)
    } else {
        value
            .get("award")
            .filter(|award| award["item"].is_i64() && award["char"].is_string())
    }
}

fn named(
    record: &SiteProblem,
    kind: ProblemKind,
    yours: bool,
    names: &Names,
    site: Site,
) -> ProblemRecord {
    // An operation is indexed by its own id, but void/confirm records carry no award
    // details. Prefer a source that can name the line, then follow its award key.
    let source = names
        .records
        .get(&record.id)
        .and_then(named_source)
        .or_else(|| {
            record
                .key
                .as_ref()
                .and_then(|key| names.records.get(key))
                .and_then(named_source)
        });
    let item_id = source.and_then(|v| v["item"].as_i64());
    let item = item_id.map(|id| {
        names
            .items
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("Unknown item {id}"))
    });
    let character = source.and_then(|v| v["char"].as_str()).map(str::to_string);
    let unnamed = item.is_none() || character.is_none();
    let sender = (kind == ProblemKind::Refused)
        .then(|| {
            source
                .and_then(|v| v["sender"].as_str())
                .map(str::to_string)
        })
        .flatten();
    let reason = reason(
        record,
        kind,
        unnamed,
        site,
        item.as_deref(),
        character.as_deref(),
    );
    ProblemRecord {
        id: record.id.clone(),
        kind,
        at: record.at,
        item,
        character,
        unnamed,
        reason,
        sender,
        yours,
    }
}
fn reason(
    record: &SiteProblem,
    kind: ProblemKind,
    unnamed: bool,
    site: Site,
    item: Option<&str>,
    character: Option<&str>,
) -> String {
    if unnamed {
        return match kind {
            ProblemKind::Refused => "An award this computer hasn't seen.".into(),
            ProblemKind::Waiting => "A void of an award this computer hasn't seen.".into(),
        };
    }
    match kind {
        ProblemKind::Waiting => {
            let item = item.expect("named record has an item");
            let character = character.expect("named record has a character");
            let lead = match record.kind.as_str() {
                "void" => "A void of",
                "replace" => "A replacement for",
                "confirm" => "The game's confirmation of",
                "not-confirmed" => "The game's “not received” for",
                _ => "Waiting for",
            };
            format!("{lead} {item} to {character}, until the award reaches the site.")
        }
        ProblemKind::Refused => match record.code.as_deref() {
            Some("key-conflict") => "It clashes with an award the site already has.".into(),
            Some("raid-cancelled") => "The raid was cancelled.".into(),
            Some("item-not-forever") => "It's not a WoW Forever item.".into(),
            Some("item-lookup-failed") => "The site couldn't check the item yet.".into(),
            Some("unknown-boss") => "That boss isn't in this raid's loot table.".into(),
            Some("unknown-character") => "No character on the site has that name.".into(),
            Some("user-mismatch") => "That character belongs to a different member.".into(),
            Some("unknown-sender") => {
                "It was handed out by a character without officer access.".into()
            }
            Some("wrong-environment") => match site {
                Site::Production => "It was meant for the staging site.",
                Site::Staging => "It was meant for the guild site.",
            }
            .into(),
            Some("practice-refused") => "A practice award can't go to the real site.".into(),
            Some("unknown-raid") => "It names a different raid.".into(),
            _ => "The site refused it.".into(),
        },
    }
}
fn counts(raids: &[ProblemsRaidView]) -> (usize, usize) {
    raids
        .iter()
        .flat_map(|raid| &raid.records)
        .fold((0, 0), |(refused, waiting), record| match record.kind {
            ProblemKind::Refused => (refused + 1, waiting),
            ProblemKind::Waiting => (refused, waiting + 1),
        })
}
fn text(value: &Value, field: &str) -> Option<String> {
    value[field]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests;
