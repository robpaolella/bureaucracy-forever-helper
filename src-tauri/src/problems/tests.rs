use super::*;
use crate::savedvars::{Reading, Selection};
use serde_json::json;
use std::collections::BTreeMap;

fn raid(id: &str) -> ProblemRaid {
    ProblemRaid {
        id: id.into(),
        name: format!("Raid {id}"),
        starts_at: 100,
        ends_at: 3_700,
        cancelled: false,
    }
}
fn rejected(id: &str, code: &str, at: i64) -> SiteProblem {
    SiteProblem {
        id: id.into(),
        code: Some(code.into()),
        kind: "award".into(),
        key: None,
        at,
    }
}
fn pending(id: &str, kind: &str, at: i64) -> SiteProblem {
    SiteProblem {
        id: id.into(),
        code: None,
        kind: kind.into(),
        key: Some("award-1".into()),
        at,
    }
}
fn answer(rejected: Vec<SiteProblem>, pending: Vec<SiteProblem>) -> ProblemsAnswer {
    ProblemsAnswer {
        raid: "r1".into(),
        generated: 1_000,
        rejected,
        pending,
    }
}
fn reading(records: Vec<Value>) -> Reading {
    let mut awards = BTreeMap::new();
    awards.insert("r1".into(), records);
    Reading {
        account: "A".into(),
        saved_at: 0,
        selection: Selection::default(),
        operations: BTreeMap::new(),
        awards,
        no_raid: vec![],
        no_raid_ops: vec![],
    }
}
fn award(key: &str, item: i64, character: &str, sender: &str) -> Value {
    json!({ "key": key, "item": item, "char": character, "sender": sender })
}
fn input(answer: Result<ProblemsAnswer, ProblemsFailure>) -> ProblemsInput {
    ProblemsInput {
        raid: raid("r1"),
        answer,
        snapshot: Some(
            json!({ "bosses": [{ "items": [{ "id": 16805, "name": "Bindings of the Windseeker" }] }] }),
        ),
    }
}

#[test]
fn parses_the_site_answer_only_when_every_required_field_is_present() {
    let value = json!({ "raid": "r1", "generated": 1000,
        "rejected": [{ "id": "bad", "code": "unknown-character", "type": "award", "at": 900 }],
        "pending": [{ "id": "wait", "type": "void", "key": "award", "at": 800 }] });
    assert_eq!(
        ProblemsAnswer::parse(&value),
        Some(ProblemsAnswer {
            raid: "r1".into(),
            generated: 1000,
            rejected: vec![rejected("bad", "unknown-character", 900)],
            pending: vec![SiteProblem {
                id: "wait".into(),
                code: None,
                kind: "void".into(),
                key: Some("award".into()),
                at: 800
            }]
        })
    );
    value.as_object().unwrap().get("rejected").unwrap();
    let mut invalid = value.clone();
    invalid["pending"][0]["key"] = Value::Null;
    assert!(ProblemsAnswer::parse(&invalid).is_none());
    invalid = value;
    invalid["pending"][0]["type"] = Value::Null;
    assert!(ProblemsAnswer::parse(&invalid).is_none());
}

#[test]
fn builds_newest_first_and_waits_more_than_ten_minutes() {
    let view = build(
        vec![input(Ok(answer(
            vec![
                rejected("old", "unknown-character", 700),
                rejected("new", "unknown-boss", 950),
            ],
            vec![
                pending("ten", "void", 400),
                pending("older", "confirm", 399),
            ],
        )))],
        &[reading(vec![
            award("old", 16805, "Ana Vale", "Rae Quill"),
            award("new", 16805, "Bo Marsh", "Rae Quill"),
            award("award-1", 16805, "Cy Reed", "Rae Quill"),
        ])],
        &[],
        &ProblemsView::default(),
    );
    assert_eq!(view.refused_count, 2);
    assert_eq!(view.waiting_count, 1);
    assert_eq!(view.checked_at, Some(1_000));
    assert_eq!(view.raids[0].ends_at, 3_700);
    assert_eq!(
        serde_json::to_value(&view).unwrap()["raids"][0]["endsAt"],
        3_700
    );
    assert_eq!(
        view.raids[0]
            .records
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["new", "old", "older"]
    );
    assert_eq!(
        view.raids[0].records[2].reason,
        "The game's confirmation of Bindings of the Windseeker to Cy Reed, until the award reaches the site."
    );
}

#[test]
fn names_records_marks_ours_and_uses_unknown_item_and_unnamed_words() {
    let own = OwnRefusal {
        raid: "r1".into(),
        refusal: Refused {
            seq: 1,
            id: "ours".into(),
            item: Some(16805),
            character: Some("Ana Vale".into()),
            code: "unknown-character".into(),
        },
    };
    let view = build(
        vec![input(Ok(answer(
            vec![
                rejected("ours", "unknown-character", 900),
                rejected("unknown-item", "key-conflict", 800),
                rejected("unseen", "raid-cancelled", 700),
            ],
            vec![],
        )))],
        &[reading(vec![
            award("ours", 16805, "Ana Vale", "Rae Quill"),
            award("unknown-item", 12345, "Bo Marsh", "Rae Quill"),
        ])],
        &[own],
        &ProblemsView::default(),
    );
    let records = &view.raids[0].records;
    assert_eq!(records.len(), 3);
    assert!(records[0].yours);
    assert_eq!(records[0].sender.as_deref(), Some("Rae Quill"));
    assert_eq!(records[1].item.as_deref(), Some("Unknown item 12345"));
    assert_eq!(records[2].reason, "An award this computer hasn't seen.");
    assert_eq!(records[2].sender, None);
}

#[test]
fn names_pending_and_refused_operations_from_the_award_they_name() {
    let mut saved = reading(vec![award("award-1", 16805, "Ana Vale", "Rae Quill")]);
    saved.operations.insert("r1".into(), vec![
        json!({ "id": "void-1", "type": "void", "key": "award-1" }),
        json!({ "id": "confirm-1", "type": "confirm", "key": "award-1" }),
        json!({ "id": "replace-1", "type": "replace", "key": "award-1", "award": { "id": "award-2", "item": 16805, "char": "Bo Marsh", "sender": "Rae Quill" } }),
    ]);
    let view = build(
        vec![input(Ok(answer(
            vec![
                SiteProblem {
                    id: "void-1".into(),
                    code: Some("key-conflict".into()),
                    kind: "void".into(),
                    key: Some("award-1".into()),
                    at: 900,
                },
                SiteProblem {
                    id: "replace-1".into(),
                    code: Some("key-conflict".into()),
                    kind: "replace".into(),
                    key: Some("award-1".into()),
                    at: 800,
                },
            ],
            vec![
                pending("void-1", "void", 300),
                pending("confirm-1", "confirm", 200),
            ],
        )))],
        &[saved],
        &[],
        &ProblemsView::default(),
    );
    let records = &view.raids[0].records;
    assert!(records.iter().all(|record| !record.unnamed));
    assert_eq!(
        records[0].item.as_deref(),
        Some("Bindings of the Windseeker")
    );
    assert_eq!(records[1].character.as_deref(), Some("Bo Marsh"));
    assert_eq!(
        records[2].reason,
        "A void of Bindings of the Windseeker to Ana Vale, until the award reaches the site."
    );
    assert_eq!(records[3].reason, "The game's confirmation of Bindings of the Windseeker to Ana Vale, until the award reaches the site.");
}

#[test]
fn covers_every_refusal_code_and_each_waiting_type() {
    let codes = [
        (
            "key-conflict",
            "It clashes with an award the site already has.",
        ),
        ("raid-cancelled", "The raid was cancelled."),
        ("item-not-forever", "It's not a WoW Forever item."),
        (
            "item-lookup-failed",
            "The site couldn't check the item yet.",
        ),
        ("unknown-boss", "That boss isn't in this raid's loot table."),
        (
            "unknown-character",
            "No character on the site has that name.",
        ),
        (
            "user-mismatch",
            "That character belongs to a different member.",
        ),
        (
            "unknown-sender",
            "It was handed out by a character without officer access.",
        ),
        ("wrong-environment", "It was meant for the staging site."),
        (
            "practice-refused",
            "A practice award can't go to the real site.",
        ),
        ("unknown-raid", "It names a different raid."),
        ("other", "The site refused it."),
    ];
    let refusal = |code: &str, expected: &str| {
        let record = SiteProblem {
            id: "x".into(),
            code: Some(code.into()),
            kind: "award".into(),
            key: None,
            at: 1,
        };
        assert_eq!(
            reason(
                &record,
                ProblemKind::Refused,
                false,
                crate::key::Site::Production,
                None,
                None,
            ),
            expected
        );
    };
    for (code, expected) in codes {
        refusal(code, expected);
    }
    for kind in ["void", "replace", "confirm", "not-confirmed"] {
        assert!(reason(
            &pending("x", kind, 1),
            ProblemKind::Waiting,
            false,
            crate::key::Site::Production,
            Some("Item"),
            Some("Character"),
        )
        .contains("until the award reaches the site."));
    }
}

#[test]
fn keeps_a_cancelled_raid_in_the_view() {
    let view = build(
        vec![input(Ok(answer(
            vec![rejected("cancelled", "raid-cancelled", 900)],
            vec![],
        )))],
        &[],
        &[],
        &ProblemsView::default(),
    );
    assert!(view.raids[0].cancelled);
}

#[test]
fn preserves_only_retryable_previous_records_and_marks_them_stale() {
    let previous = ProblemsView {
        raids: vec![ProblemsRaidView {
            id: "r1".into(),
            name: "Old".into(),
            starts_at: 1,
            ends_at: 3_601,
            cancelled: true,
            records: vec![ProblemRecord {
                id: "old".into(),
                kind: ProblemKind::Refused,
                at: 1,
                item: None,
                character: None,
                unnamed: true,
                reason: "old".into(),
                sender: None,
                yours: false,
            }],
        }],
        refused_count: 1,
        waiting_count: 0,
        checked_at: Some(500),
        stale_at: None,
    };
    let stale = build(
        vec![input(Err(ProblemsFailure::TryLater {
            retry_after: Some(30),
        }))],
        &[],
        &[],
        &previous,
    );
    assert_eq!(stale.raids, previous.raids);
    assert_eq!(stale.stale_at, Some(500));
    for error in [
        ProblemsFailure::UnknownRaid,
        ProblemsFailure::HelperOff,
        ProblemsFailure::KeyRefused(crate::key::Refusal::BadKey),
    ] {
        assert!(build(vec![input(Err(error))], &[], &[], &previous)
            .raids
            .is_empty());
    }
}
