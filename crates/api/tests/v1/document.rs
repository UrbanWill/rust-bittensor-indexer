//! Every route's answers, its successes and its failures, checked against the schemas, the
//! statuses, the content types, and the headers that `openapi.json` gives for them.
//!
//! The check closes every object schema with `additionalProperties: false`, so a key that a
//! handler adds without the document fails it, and so do a key it drops and a key whose type
//! changes.

#![allow(clippy::indexing_slicing)]

use crate::db;
use crate::stake::{FULL_TAKE, ROOT_FALLING_PRICE, seeded, stakes_of};
use crate::support::{self, Answer, caught_up, no_database};
use axum::Router;
use axum::http::StatusCode;
use bt_api::{ApiConfig, router};
use bt_domain::Hotkey;
use bt_store::Store;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The document, and each route and status that an answer has shown.
struct Document {
    doc: Value,
    seen: BTreeSet<(String, String)>,
}

impl Document {
    fn new() -> Document {
        Document {
            doc: serde_json::from_str(&bt_api::openapi_json().unwrap()).unwrap(),
            seen: BTreeSet::new(),
        }
    }

    /// `value`, or what it names when it is a `$ref` into this document.
    fn resolved<'a>(&'a self, value: &'a Value) -> &'a Value {
        match value.get("$ref").and_then(Value::as_str) {
            Some(pointer) => self.doc.pointer(pointer.trim_start_matches('#')).unwrap(),
            None => value,
        }
    }

    /// The validator of `schema`, with every object schema closed.
    fn validator(&self, schema: &Value) -> jsonschema::Validator {
        let mut root = closed(schema.clone());
        root.as_object_mut().unwrap().insert(
            "components".to_owned(),
            closed(self.doc["components"].clone()),
        );

        jsonschema::validator_for(&root).unwrap()
    }

    /// Asserts that `answer` is one that the document lists for the `GET` of `template`.
    fn check(&mut self, template: &str, answer: &Answer) {
        let status = answer.status.as_u16().to_string();
        let operation = &self.doc["paths"][template]["get"];
        let listed = &operation["responses"][&status];
        assert!(
            listed.is_object(),
            "{template} answered {status}, which the document does not list: {}",
            answer.body
        );
        let response = self.resolved(listed);

        for name in response["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, _)| name)
        {
            assert!(
                answer.header(name).is_some(),
                "{template} {status} lacks the header {name}"
            );
        }
        match response.get("content").and_then(Value::as_object) {
            None => assert!(
                answer.bytes.is_empty(),
                "{template} {status}: {}",
                answer.body
            ),
            Some(content) => {
                let (media, entry) = content.iter().next().unwrap();
                assert_eq!(content.len(), 1, "{template} {status}");
                assert_eq!(
                    answer.header("content-type"),
                    Some(media.as_str()),
                    "{template}"
                );
                let body: Value = serde_json::from_str(&answer.body).unwrap();
                let errors = self.errors(&entry["schema"], &body);
                assert!(
                    errors.is_empty(),
                    "{template} {status}: {errors:?}\n{}",
                    answer.body
                );
            }
        }
        self.seen.insert((template.to_owned(), status));
    }

    /// What does not match `schema` in `body`, one line per error.
    fn errors(&self, schema: &Value, body: &Value) -> Vec<String> {
        self.validator(schema)
            .iter_errors(body)
            .map(|err| format!("{} at {}", err, err.instance_path()))
            .collect()
    }

    /// Every route and status the document lists.
    fn listed(&self) -> BTreeSet<(String, String)> {
        let paths = self.doc["paths"].as_object().unwrap();
        paths
            .iter()
            .flat_map(|(template, item)| {
                let responses = item["get"]["responses"].as_object().unwrap();
                responses
                    .keys()
                    .map(|status| (template.clone(), status.clone()))
            })
            .collect()
    }
}

/// `schema` with `additionalProperties: false` on every object schema that has `properties`
/// and says nothing of other keys.
fn closed(mut schema: Value) -> Value {
    match &mut schema {
        Value::Object(map) => {
            if map.contains_key("properties") && !map.contains_key("additionalProperties") {
                map.insert("additionalProperties".to_owned(), Value::Bool(false));
            }
            for value in map.values_mut() {
                *value = closed(value.take());
            }
        }
        Value::Array(items) => {
            for value in items.iter_mut() {
                *value = closed(value.take());
            }
        }
        _ => {}
    }
    schema
}

/// The stakes of `stake::seeded`, with a pool at the tip and a day before on subnets 7 and 8,
/// the identity of 7, two ranked validators, and a checkpoint for every job.
async fn every_route_seeded() -> Store {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    for statement in [
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, \
              lifetime_volume) \
         VALUES ('2025-11-12T16:00:00Z', 100000, 7, 23400000, 45000000000000, \
                 4000000000000000, 900000000000000, 1654321000000000000), \
                ('2025-11-11T15:00:00Z', 99975, 7, 22100000, 1, 1, 1, 1000000000000000000), \
                ('2025-11-12T16:00:00Z', 100000, 8, 1000000000, 1, 1, 1, 0)",
        "INSERT INTO subnet_identity \
             (netuid, name, description, url, github_repo, discord, contact, logo_url, \
              additional, updated_block) \
         VALUES (7, 'Seven', 'A subnet', 'https://example.com', NULL, NULL, NULL, NULL, NULL, \
                 99000)",
        "INSERT INTO validator \
             (hotkey, name, take, weighted_stake, nominators, active_subnets, \
              updated_block, rank) \
         VALUES (decode(repeat('01', 32), 'hex'), 'One', 11796, 5000, 12, 2, 100000, 1), \
                (decode(repeat('06', 32), 'hex'), NULL, 0, 4000, 3, 1, 100000, 2) \
         ON CONFLICT (hotkey) DO UPDATE SET name = EXCLUDED.name, take = EXCLUDED.take, \
             weighted_stake = EXCLUDED.weighted_stake, nominators = EXCLUDED.nominators, \
             active_subnets = EXCLUDED.active_subnets, rank = EXCLUDED.rank",
        "INSERT INTO checkpoint \
             (worker, start_block, start_block_ts, last_block, last_block_ts, \
              target_block, blocks_per_sec) \
         VALUES ('prices', 99000, '2025-10-31T00:00:00Z', 100000, \
                 '2025-11-12T16:00:00Z', 100000, 1), \
                ('validators', 99000, '2025-10-31T00:00:00Z', 100000, \
                 '2025-11-12T16:00:00Z', 100000, 1), \
                ('identities', 99000, '2025-10-31T00:00:00Z', 100000, \
                 '2025-11-12T16:00:00Z', 100000, 1)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();

    store
}

fn app(store: Store) -> Router {
    router(support::state(store, ApiConfig::default()))
}

#[tokio::test]
async fn every_answer_of_every_route_matches_the_document() {
    let mut document = Document::new();
    let seeded = app(every_route_seeded().await);
    let one = stakes_of(ROOT_FALLING_PRICE).replace("/stakes", "");
    let unknown = stakes_of(Hotkey::new([20; 32]));
    let found = [
        ("/v1/subnets", "/v1/subnets".to_owned()),
        ("/v1/subnets/{netuid}", "/v1/subnets/7".to_owned()),
        (
            "/v1/subnets/{netuid}/stakes",
            "/v1/subnets/7/stakes".to_owned(),
        ),
        (
            "/v1/subnets/{netuid}/stakes",
            "/v1/subnets/0/stakes".to_owned(),
        ),
        ("/v1/validators", "/v1/validators".to_owned()),
        ("/v1/validators/{hotkey}", one.clone()),
        (
            "/v1/validators/{hotkey}",
            stakes_of(FULL_TAKE).replace("/stakes", ""),
        ),
        (
            "/v1/validators/{hotkey}/stakes",
            stakes_of(ROOT_FALLING_PRICE),
        ),
        ("/v1/validators/{hotkey}/stakes", stakes_of(FULL_TAKE)),
    ];
    for (template, path) in &found {
        let answer = support::get(seeded.clone(), path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        assert!(
            answer.body.len() > 120,
            "{path} serves too little to check: {}",
            answer.body
        );
        document.check(template, &answer);

        let held = [("if-none-match", answer.header("etag").unwrap())];
        let not_modified = support::get_with(seeded.clone(), path, &held).await;
        document.check(template, &not_modified);
    }

    let failing = [
        ("/v1/subnets", "/v1/subnets?limit=0".to_owned()),
        ("/v1/subnets/{netuid}", "/v1/subnets/x".to_owned()),
        ("/v1/subnets/{netuid}", "/v1/subnets/999".to_owned()),
        (
            "/v1/subnets/{netuid}/stakes",
            "/v1/subnets/x/stakes".to_owned(),
        ),
        (
            "/v1/subnets/{netuid}/stakes",
            "/v1/subnets/999/stakes".to_owned(),
        ),
        (
            "/v1/validators",
            "/v1/validators?min_stake_rao=x".to_owned(),
        ),
        ("/v1/validators/{hotkey}", "/v1/validators/x".to_owned()),
        ("/v1/validators/{hotkey}", unknown.replace("/stakes", "")),
        (
            "/v1/validators/{hotkey}/stakes",
            "/v1/validators/x/stakes".to_owned(),
        ),
        ("/v1/validators/{hotkey}/stakes", unknown.clone()),
        ("/status", "/status".to_owned()),
        ("/readyz", "/readyz".to_owned()),
        ("/healthz", "/healthz".to_owned()),
    ];
    for (template, path) in &failing {
        document.check(template, &support::get(seeded.clone(), path).await);
    }

    let down = app(no_database());
    for (template, path) in found.iter().chain([&("/status", "/status".to_owned())]) {
        document.check(template, &support::get(down.clone(), path).await);
    }
    let (ready, _) = db::migrated().await;
    caught_up(&ready).await;
    document.check("/readyz", &support::get(app(ready), "/readyz").await);

    let no_failure_on_purpose: BTreeSet<(String, String)> = document
        .listed()
        .into_iter()
        .filter(|(_, status)| status == "500" || status == "504")
        .collect();
    let unseen: BTreeSet<_> = document
        .listed()
        .difference(&document.seen)
        .cloned()
        .collect();
    assert_eq!(unseen, no_failure_on_purpose);
}

/// The check fails a body whose shape differs from the document by one key, so the test above
/// fails when a handler changes a body and the document does not follow.
#[tokio::test]
async fn a_body_with_a_key_added_dropped_or_retyped_does_not_match() {
    let document = Document::new();
    let answer = support::get(app(every_route_seeded().await), "/v1/subnets/7").await;
    let schema = json!({"$ref": "#/components/schemas/Item_SubnetDto"});
    let served: Value = serde_json::from_str(&answer.body).unwrap();
    assert_eq!(document.errors(&schema, &served), Vec::<String>::new());

    let mut added = served.clone();
    added["data"]["apy"] = json!(0.1);
    let mut dropped = served.clone();
    dropped["data"].as_object_mut().unwrap().remove("price_rao");
    let mut retyped = served.clone();
    retyped["data"]["netuid"] = json!("7");
    let mut nested = served;
    nested["data"]["identity"]["name"] = json!(7);

    for body in [added, dropped, retyped, nested] {
        assert_eq!(document.errors(&schema, &body).len(), 1, "{body}");
    }
}

/// Each example in the document is a body that the document allows.
#[tokio::test]
async fn every_example_in_the_document_matches_its_schema() {
    let document = Document::new();
    let schemas = document.doc["components"]["schemas"].as_object().unwrap();

    let mut checked = 0;
    for (name, schema) in schemas {
        for example in schema["examples"].as_array().into_iter().flatten() {
            let schema = json!({"$ref": format!("#/components/schemas/{name}")});
            assert_eq!(
                document.errors(&schema, example),
                Vec::<String>::new(),
                "{name}"
            );
            checked += 1;
        }
    }
    assert!(checked >= 7, "{checked}");
}
