//! What a data route answers to a client that holds an earlier answer, and what it reads to
//! answer the same thing twice.

use crate::admission::{until, waiting_for_a_lock};
use crate::db;
use crate::support::{self, Answer, caught_up, no_database};
use axum::Router;
use axum::http::StatusCode;
use bt_api::{ApiConfig, router};
use bt_domain::ToF64;
use bt_store::{PoolSettings, Store};
use chrono::{TimeDelta, Utc};
use flate2::read::GzDecoder;
use metrics::Label;
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use std::collections::BTreeSet;
use std::io::Read;

const SUBNET_7: &str = "/v1/subnets/7/stakes";
const SUBNET_8: &str = "/v1/subnets/8/stakes";
const HOTKEY_3: &str = "/v1/validators/5C8etthaGJi5SkQeEDSaK32ABBjkhwDeK9ksQCTLEGM3EH14/stakes";
const HOTKEY_2: &str = "/v1/validators/5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt/stakes";

async fn serving(store: &Store) -> Router {
    router(support::state(store.clone(), ApiConfig::default()))
}

/// A database where every job has committed, with one validator and its stake on subnet 7, a
/// validator with no stake, and subnet 8 with a pool and no stake.
async fn seeded() -> Store {
    seeded_at().await.0
}

/// `seeded`, with the URL of its database, for a test that gives the server a pool of its own.
async fn seeded_at() -> (Store, String) {
    let (store, url) = db::migrated().await;
    caught_up(&store).await;
    validator(&store, 2, "1000").await;
    execute(
        &store,
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
         VALUES (decode(repeat('02', 32), 'hex'), 7, 500, 9491300)",
    )
    .await;
    support::pools(&store, &[8]).await;
    support::unranked_validator(&store, 3).await;

    (store, url)
}

async fn execute(store: &Store, statement: &str) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(statement).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// Writes the validator whose hotkey is 32 bytes of `byte`, with `stake`, over the one stored.
async fn validator(store: &Store, byte: u8, stake: &str) {
    execute(
        store,
        &format!(
            "INSERT INTO validator \
                 (hotkey, take, weighted_stake, nominators, active_subnets, \
                  updated_block, rank) \
             VALUES (decode(repeat('{byte:02x}', 32), 'hex'), 0, {stake}, 0, 0, 9491300, {byte}) \
             ON CONFLICT (hotkey) DO UPDATE \
             SET weighted_stake = EXCLUDED.weighted_stake, rank = EXCLUDED.rank"
        ),
    )
    .await;
}

/// Moves the checkpoint of `worker` on by `blocks`, as a commit of the job does.
async fn commit(store: &Store, worker: &str, blocks: i32) {
    execute(
        store,
        &format!(
            "UPDATE checkpoint SET last_block = last_block + {blocks}, updated_at = now() \
             WHERE worker = '{worker}'"
        ),
    )
    .await;
}

fn tag(answer: &Answer) -> &str {
    answer.header("etag").unwrap()
}

fn validator_stakes(answer: &Answer) -> Vec<String> {
    support::data(&answer.body)
        .iter()
        .map(|row| row["weighted_stake_rao"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_success_carries_a_weak_tag_and_says_that_it_varies_by_encoding() {
    let app = serving(&seeded().await).await;

    for path in ["/v1/subnets", "/v1/validators", SUBNET_7, HOTKEY_2] {
        let answer = support::get(app.clone(), path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}");
        let tag = tag(&answer);
        let hex = tag
            .strip_prefix("W/\"")
            .and_then(|tag| tag.strip_suffix('"'));
        assert!(
            hex.is_some_and(|hex| hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit())),
            "{path}: {tag}"
        );
        assert_eq!(answer.header("vary"), Some("accept-encoding"), "{path}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/json"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_request_with_the_tag_of_the_newest_answer_gets_304_and_no_body() {
    let app = serving(&seeded().await).await;
    let first = support::get(app.clone(), "/v1/validators").await;
    let tag = tag(&first);
    let strong = tag.trim_start_matches("W/");

    for held in [
        tag.to_owned(),
        strong.to_owned(),
        format!("\"an-older-answer\", {tag}"),
        "*".to_owned(),
    ] {
        let again =
            support::get_with(app.clone(), "/v1/validators", &[("if-none-match", &held)]).await;

        assert_eq!(again.status, StatusCode::NOT_MODIFIED, "{held}");
        assert_eq!(again.bytes, b"", "{held}");
        assert_eq!(again.header("etag"), Some(tag), "{held}");
        assert_eq!(
            again.header("cache-control"),
            first.header("cache-control"),
            "{held}"
        );
        assert_eq!(again.header("vary"), Some("accept-encoding"), "{held}");
        assert_eq!(again.header("content-type"), None, "{held}");
    }
}

/// `If-None-Match: *` matches any answer that exists, and an unknown netuid or hotkey has none.
#[tokio::test]
async fn a_request_for_any_answer_of_a_resource_that_does_not_exist_gets_404() {
    let app = serving(&seeded().await).await;
    let unknown_hotkey = "/v1/validators/5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";

    for path in ["/v1/subnets/99", "/v1/subnets/99/stakes", unknown_hotkey] {
        let answer = support::get_with(app.clone(), path, &[("if-none-match", "*")]).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(answer.header("etag"), None, "{path}");
    }
}

#[tokio::test]
async fn a_request_with_another_tag_gets_the_body() {
    let app = serving(&seeded().await).await;
    let first = support::get(app.clone(), "/v1/validators").await;

    for held in ["\"an-older-answer\"", "W/\"0000000000000000\"", ""] {
        let again =
            support::get_with(app.clone(), "/v1/validators", &[("if-none-match", held)]).await;

        assert_eq!(again.status, StatusCode::OK, "{held}");
        assert_eq!(again.body, first.body, "{held}");
        assert_eq!(again.header("etag"), first.header("etag"), "{held}");
    }
}

#[tokio::test]
async fn a_commit_of_the_feeding_job_gives_a_new_tag_and_the_new_body() {
    let store = seeded().await;
    let app = serving(&store).await;
    let before = support::get(app.clone(), "/v1/validators").await;
    assert_eq!(validator_stakes(&before), ["1000"]);

    validator(&store, 2, "2000").await;
    commit(&store, "validators", 100).await;
    let held = [("if-none-match", tag(&before))];
    let after = support::get_with(app.clone(), "/v1/validators", &held).await;

    assert_eq!(after.status, StatusCode::OK);
    assert_eq!(validator_stakes(&after), ["2000"]);
    assert_ne!(tag(&after), tag(&before));
    let held = [("if-none-match", tag(&after))];
    let again = support::get_with(app, "/v1/validators", &held).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
}

/// `checkpoint set` moves a job back to a block it has committed before. The rows differ from
/// the ones it had then, so the tag must differ too.
#[tokio::test]
async fn a_job_that_comes_back_to_a_block_gives_a_tag_it_has_not_given_before() {
    let store = seeded().await;
    let app = serving(&store).await;
    let first = support::get(app.clone(), "/v1/validators").await;

    commit(&store, "validators", 100).await;
    commit(&store, "validators", -100).await;
    let held = [("if-none-match", tag(&first))];
    let back = support::get_with(app, "/v1/validators", &held).await;

    assert_eq!(back.status, StatusCode::OK);
    assert_ne!(tag(&back), tag(&first));
}

#[tokio::test]
async fn the_tag_changes_with_each_job_the_route_reads_and_with_no_other() {
    let store = seeded().await;
    let app = serving(&store).await;
    let all = ["prices", "validators", "epochs", "baskets", "identities"];
    let stakes = ["validators", "epochs", "baskets", "prices"];
    let on_a_subnet = ["validators", "epochs", "prices"];
    let on_root = ["validators", "baskets"];
    let routes: [(&str, &[&str]); 5] = [
        ("/v1/subnets", &["prices", "epochs", "identities"]),
        ("/v1/validators", &["validators"]),
        (SUBNET_7, &on_a_subnet),
        ("/v1/subnets/0/stakes", &on_root),
        (HOTKEY_2, &stakes),
    ];

    for (path, feeds) in routes {
        for job in all {
            let before = support::get(app.clone(), path).await;
            commit(&store, job, 500).await;
            let held = [("if-none-match", tag(&before))];
            let after = support::get_with(app.clone(), path, &held).await;

            let changed = after.status == StatusCode::OK && tag(&after) != tag(&before);
            let same = after.status == StatusCode::NOT_MODIFIED && tag(&after) == tag(&before);
            assert!(
                if feeds.contains(&job) { changed } else { same },
                "{path} after a commit of {job}: {} {}, was {}",
                after.status,
                tag(&after),
                tag(&before)
            );
        }
    }
}

#[tokio::test]
async fn each_answer_has_a_tag_of_its_own() {
    let app = serving(&seeded().await).await;
    let paths = [
        "/v1/subnets",
        "/v1/validators",
        SUBNET_7,
        SUBNET_8,
        HOTKEY_3,
        HOTKEY_2,
    ];

    let mut tags = BTreeSet::new();
    for path in paths {
        tags.insert(tag(&support::get(app.clone(), path).await).to_owned());
    }

    assert_eq!(tags.len(), paths.len(), "{tags:?}");
    let of_subnet_7 = support::get(app.clone(), SUBNET_7).await;
    let held = [("if-none-match", tag(&of_subnet_7))];
    let subnet_8 = support::get_with(app, SUBNET_8, &held).await;
    assert_eq!(subnet_8.status, StatusCode::OK);
    assert!(support::data(&subnet_8.body).is_empty());
}

/// A page and a filter select rows, so each is part of the answer's tag. A `limit` of 100 is the
/// default, so it names the answer of a request with no `limit`.
#[tokio::test]
async fn each_page_and_each_filter_has_a_tag_of_its_own() {
    let app = serving(&seeded().await).await;
    let paths = [
        "/v1/validators",
        "/v1/validators?limit=1",
        "/v1/validators?limit=1&cursor=0200000001",
        "/v1/validators?min_stake_rao=1",
        "/v1/validators/5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt",
        "/v1/subnets",
        "/v1/subnets?limit=1",
        "/v1/subnets?cursor=010007",
        SUBNET_7,
        "/v1/subnets/7/stakes?limit=1",
    ];

    let mut tags = BTreeSet::new();
    for path in paths {
        let answer = support::get(app.clone(), path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        tags.insert(tag(&answer).to_owned());
    }

    assert_eq!(tags.len(), paths.len(), "{tags:?}");
    let default = support::get(app.clone(), "/v1/validators").await;
    let held = [("if-none-match", tag(&default))];
    let same_page = support::get_with(app.clone(), "/v1/validators?limit=100", &held).await;
    let other_page = support::get_with(app, "/v1/validators?limit=99", &held).await;
    assert_eq!(same_page.status, StatusCode::NOT_MODIFIED);
    assert_eq!(other_page.status, StatusCode::OK);
}

/// A parameter that no route takes is refused, not ignored, so it never shares a tag with the
/// answer without it.
#[tokio::test]
async fn a_query_parameter_the_route_does_not_take_gets_no_answer_and_no_tag() {
    let app = serving(&seeded().await).await;
    let plain = support::get(app.clone(), SUBNET_7).await;

    let with_a_query = support::get(app.clone(), "/v1/subnets/7/stakes?page=2").await;
    let held = [("if-none-match", tag(&plain))];
    let conditional = support::get_with(app, "/v1/subnets/7/stakes?page=3", &held).await;

    for answer in [with_a_query, conditional] {
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
        assert_eq!(answer.header("etag"), None);
    }
}

#[tokio::test]
async fn a_tag_of_another_server_process_of_the_same_release_matches() {
    let store = seeded().await;
    let one_replica = support::get(serving(&store).await, "/v1/validators").await;

    let held = [("if-none-match", tag(&one_replica))];
    let another = support::get_with(serving(&store).await, "/v1/validators", &held).await;

    assert_eq!(another.status, StatusCode::NOT_MODIFIED);
    assert_eq!(tag(&another), tag(&one_replica));
}

/// A deploy that changes how a value is computed changes no checkpoint, so only the commit of
/// the build tells the old bodies from the new ones.
#[tokio::test]
async fn the_tag_changes_with_the_commit_of_the_build_and_not_between_its_processes() {
    let store = seeded().await;
    let built_from =
        |commit| router(support::state(store.clone(), ApiConfig::default()).built_from(commit));
    let answer = |commit| support::get(built_from(commit), "/v1/validators");
    let first = answer("3f428fe1a2b3").await;

    let held = [("if-none-match", tag(&first))];
    let same_build = support::get_with(built_from("3f428fe1a2b3"), "/v1/validators", &held).await;
    let next_build = support::get_with(built_from("6df59d9c0d1e"), "/v1/validators", &held).await;
    let outside_git = answer("unknown").await;

    assert_eq!(same_build.status, StatusCode::NOT_MODIFIED);
    assert_eq!(next_build.status, StatusCode::OK);
    assert_ne!(tag(&next_build), tag(&first));
    assert_eq!(validator_stakes(&next_build), ["1000"]);
    let default = support::get(serving(&store).await, "/v1/validators").await;
    assert_eq!(tag(&outside_git), tag(&default));
}

#[tokio::test]
async fn an_error_carries_no_tag_and_no_cache_control() {
    let store = seeded().await;
    let app = serving(&store).await;
    let held = tag(&support::get(app.clone(), SUBNET_7).await).to_owned();
    let without_a_database = router(support::state(no_database(), ApiConfig::default()));

    let failures = [
        (
            app.clone(),
            "/v1/subnets/70000/stakes",
            StatusCode::BAD_REQUEST,
        ),
        (app.clone(), "/nope", StatusCode::NOT_FOUND),
        (
            without_a_database,
            SUBNET_7,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ];
    for (app, path, status) in failures {
        let answer = support::get_with(app, path, &[("if-none-match", &held)]).await;

        assert_eq!(answer.status, status, "{path}");
        assert_eq!(answer.header("etag"), None, "{path}");
        assert_eq!(answer.header("cache-control"), None, "{path}");
    }
}

#[tokio::test]
async fn a_read_that_fails_is_not_kept_and_the_next_request_reads_again() {
    let store = seeded().await;
    let app = serving(&store).await;

    execute(&store, "ALTER TABLE validator RENAME TO validator_away").await;
    let failed = support::get(app.clone(), "/v1/validators").await;
    execute(&store, "ALTER TABLE validator_away RENAME TO validator").await;
    let answered = support::get(app, "/v1/validators").await;

    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(failed.header("etag"), None);
    assert_eq!(failed.header("cache-control"), None);
    assert_eq!(answered.status, StatusCode::OK);
    assert_eq!(validator_stakes(&answered), ["1000"]);
}

/// A job writes its rows and its checkpoint in one transaction. Rows that change with no commit
/// are a state that only this test makes, to show that the second answer was not read again.
#[tokio::test]
async fn a_second_request_at_the_same_version_gets_the_kept_body_until_the_next_commit() {
    let store = seeded().await;
    let app = serving(&store).await;
    let first = support::get(app.clone(), "/v1/validators").await;

    validator(&store, 2, "2000").await;
    let kept = support::get(app.clone(), "/v1/validators").await;
    commit(&store, "validators", 100).await;
    let read_again = support::get(app, "/v1/validators").await;

    assert_eq!(validator_stakes(&first), ["1000"]);
    assert_eq!(kept.body, first.body);
    assert_eq!(tag(&kept), tag(&first));
    assert_eq!(validator_stakes(&read_again), ["2000"]);
}

/// The answers the cache counted on this thread since `recorder` was installed, as
/// `(encoded, kept)`, and the bytes it holds.
fn counted(recorder: &DebuggingRecorder) -> ((u64, u64), f64) {
    let mut answers = (0, 0);
    let mut bytes = 0.0;
    for (key, _, _, value) in recorder.snapshotter().snapshot().into_vec() {
        let outcome = key.key().labels().next().map(Label::value);
        match (key.key().name(), outcome, value) {
            ("bt_api_cache_answers_total", Some("miss"), DebugValue::Counter(n)) => answers.0 = n,
            ("bt_api_cache_answers_total", Some("hit"), DebugValue::Counter(n)) => answers.1 = n,
            ("bt_api_cache_bytes", None, DebugValue::Gauge(held)) => bytes = held.into_inner(),
            _ => {}
        }
    }

    (answers, bytes)
}

#[tokio::test]
async fn the_cache_counts_each_answer_it_encoded_and_each_it_kept() {
    let store = seeded().await;
    let app = serving(&store).await;
    let recorder = DebuggingRecorder::new();
    let _local = metrics::set_default_local_recorder(&recorder);

    let first = support::get(app.clone(), "/v1/validators").await;
    support::get(app.clone(), "/v1/validators").await;
    support::get(app.clone(), "/v1/validators").await;
    let held = [("if-none-match", tag(&first))];
    let not_modified = support::get_with(app.clone(), "/v1/validators", &held).await;
    let empty = support::get(app, SUBNET_8).await;

    assert_eq!(not_modified.status, StatusCode::NOT_MODIFIED);
    let bodies = first.bytes.len() + empty.bytes.len();
    let two_resources = 2 * 256;
    assert_eq!(
        counted(&recorder),
        ((2, 2), (bodies + two_resources).to_f64())
    );
}

/// The sessions of this database that are idle after the statement that reads the version,
/// and that sent it after the statement that now waits for a lock.
async fn read_the_version_after_the_waiting_statement(admin: &Store) -> i64 {
    let mut tx = admin.begin().await.unwrap();

    // The pattern does not match its own text, so a session that ran this query does not count.
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity asked \
         WHERE asked.datname = current_database() AND asked.state = 'idle' \
             AND asked.query ~ 'FROM checkpoint ORDER BY w[o]rker' \
             AND asked.query_start > ( \
                 SELECT max(waiting.query_start) FROM pg_stat_activity waiting \
                 WHERE waiting.datname = current_database() \
                     AND waiting.wait_event_type = 'Lock')",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap()
}

/// The server has a pool of its own, so that the sessions this test reads in
/// `pg_stat_activity` are the server's, and no statement of the test runs on them.
#[tokio::test]
async fn a_request_that_asks_while_another_reads_the_same_answer_waits_for_that_read() {
    let (admin, url) = seeded_at().await;
    let pool = Store::connect(&url, PoolSettings::api(4)).await.unwrap();
    let app = router(support::state(pool, ApiConfig::default()));
    let recorder = DebuggingRecorder::new();
    let _local = metrics::set_default_local_recorder(&recorder);
    let mut lock = admin.begin().await.unwrap();
    sqlx::query("LOCK TABLE validator IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();

    let reading = tokio::spawn(support::get(app.clone(), "/v1/validators"));
    until(
        "the first request's statement waits for the lock",
        async || waiting_for_a_lock(&admin).await == 1,
    )
    .await;
    let asking = tokio::spawn(support::get(app.clone(), "/v1/validators"));
    until("the second request has read its version", async || {
        read_the_version_after_the_waiting_statement(&admin).await == 1
            || waiting_for_a_lock(&admin).await == 2
    })
    .await;
    lock.commit().await.unwrap();

    let (read, asked) = (reading.await.unwrap(), asking.await.unwrap());
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(validator_stakes(&read), ["1000"]);
    assert_eq!(asked.status, StatusCode::OK);
    assert_eq!(asked.body, read.body);
    assert_eq!(tag(&asked), tag(&read));
    assert_eq!(counted(&recorder).0, (1, 1));
}

#[tokio::test]
async fn a_client_that_reads_gzip_gets_the_same_body_and_tag_compressed() {
    let store = seeded().await;
    for byte in 3..40 {
        validator(&store, byte, "7").await;
    }
    let app = serving(&store).await;
    let plain = support::get(app.clone(), "/v1/validators").await;
    assert_eq!(plain.header("content-encoding"), None);

    for accepted in ["gzip", "br, gzip", "gzip;q=0.5, deflate", "x-gzip", "GZIP"] {
        let zipped = support::get_with(
            app.clone(),
            "/v1/validators",
            &[("accept-encoding", accepted)],
        )
        .await;

        assert_eq!(zipped.status, StatusCode::OK, "{accepted}");
        assert_eq!(
            zipped.header("content-encoding"),
            Some("gzip"),
            "{accepted}"
        );
        assert_eq!(zipped.header("vary"), Some("accept-encoding"), "{accepted}");
        assert_eq!(tag(&zipped), tag(&plain), "{accepted}");
        assert!(zipped.bytes.len() < plain.bytes.len(), "{accepted}");
        let mut unzipped = String::new();
        GzDecoder::new(zipped.bytes.as_slice())
            .read_to_string(&mut unzipped)
            .unwrap();
        assert_eq!(unzipped, plain.body, "{accepted}");
    }
}

#[tokio::test]
async fn a_client_that_does_not_read_gzip_gets_no_encoding() {
    let app = serving(&seeded().await).await;
    let plain = support::get(app.clone(), "/v1/validators").await;

    for refused in ["gzip;q=0", "br", "identity, gzip;q=0.5", "gzip;q=2", ""] {
        let answer = support::get_with(
            app.clone(),
            "/v1/validators",
            &[("accept-encoding", refused)],
        )
        .await;

        assert_eq!(answer.header("content-encoding"), None, "{refused}");
        assert_eq!(answer.body, plain.body, "{refused}");
    }
}

/// The `max-age` of `answer`, in seconds.
fn max_age(answer: &Answer) -> u64 {
    let cache_control = answer.header("cache-control").unwrap();
    cache_control
        .strip_prefix("public, max-age=")
        .unwrap()
        .parse()
        .unwrap()
}

/// The checkpoint times come from this process's clock, as the server's `now` does. The
/// database's clock can differ from it.
#[tokio::test]
async fn max_age_runs_until_the_next_block_the_feeding_job_reads_is_due() {
    let store = seeded().await;
    let committed_200_s_ago = Utc::now() - TimeDelta::seconds(200);
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET last_block_ts = $1 WHERE worker = 'validators'")
        .bind(committed_200_s_ago)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let app = serving(&store).await;

    let answer = support::get(app.clone(), "/v1/validators").await;
    let held = [("if-none-match", tag(&answer))];
    let not_modified = support::get_with(app.clone(), "/v1/validators", &held).await;

    for max_age in [max_age(&answer), max_age(&not_modified)] {
        assert!((970..=1_000).contains(&max_age), "{max_age}");
    }
}

#[tokio::test]
async fn max_age_is_one_block_time_for_a_route_that_an_every_block_job_feeds() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET last_block_ts = $1")
        .bind(Utc::now())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let app = serving(&store).await;

    for path in ["/v1/subnets", SUBNET_7, HOTKEY_2] {
        assert_eq!(
            max_age(&support::get(app.clone(), path).await),
            12,
            "{path}"
        );
    }
}

#[tokio::test]
async fn max_age_is_one_block_time_while_the_next_block_is_overdue_or_no_job_has_committed() {
    let lagging = seeded().await;
    let (empty, _) = db::migrated().await;

    for store in [lagging, empty] {
        let answer = support::get(serving(&store).await, "/v1/validators").await;

        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(max_age(&answer), 12);
    }
}

#[tokio::test]
async fn a_server_that_keeps_no_bodies_answers_the_same() {
    let store = seeded().await;
    let config = ApiConfig {
        response_cache_bytes: 0,
        ..ApiConfig::default()
    };
    let app = router(support::state(store, config));

    let first = support::get(app.clone(), "/v1/validators").await;
    let second = support::get(app.clone(), "/v1/validators").await;
    let held = [("if-none-match", tag(&first))];
    let third = support::get_with(app, "/v1/validators", &held).await;

    assert_eq!(validator_stakes(&first), ["1000"]);
    assert_eq!(second.body, first.body);
    assert_eq!(tag(&second), tag(&first));
    assert_eq!(third.status, StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn the_ops_routes_say_no_store_whatever_they_answer() {
    let store = seeded().await;
    let ready = serving(&store).await;
    let not_ready = router(support::state(no_database(), ApiConfig::default()));

    for (app, path, status) in [
        (ready.clone(), "/healthz", StatusCode::OK),
        (ready.clone(), "/readyz", StatusCode::OK),
        (ready, "/status", StatusCode::OK),
        (
            not_ready.clone(),
            "/readyz",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (not_ready, "/status", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let answer = support::get(app, path).await;

        assert_eq!(answer.status, status, "{path}");
        assert_eq!(answer.header("cache-control"), Some("no-store"), "{path}");
        assert_eq!(answer.header("etag"), None, "{path}");
    }
}
