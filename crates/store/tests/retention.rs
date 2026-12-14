#![allow(clippy::unwrap_used)]
//! The retention policies of the windowed tables, run by hand on back-dated rows.

use bt_test_support::db as support;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::{Connection, PgConnection};
use std::time::Duration;

struct Windowed {
    table: &'static str,
    policy: &'static str,
    chunk: &'static str,
    insert: &'static str,
}

const TABLES: [Windowed; 4] = [
    Windowed {
        table: "subnet_price",
        policy: "4 days",
        chunk: "1 day",
        insert: "INSERT INTO subnet_price VALUES ($1, $2, 1, 1, 1, 1, 1, 1)",
    },
    Windowed {
        table: "epoch_dividend",
        policy: "33 days",
        chunk: "7 days",
        insert: "INSERT INTO epoch_dividend VALUES ($1, $2, 1, decode(repeat('00', 32), 'hex'), 1, 1)",
    },
    Windowed {
        table: "subnet_epoch",
        policy: "33 days",
        chunk: "7 days",
        insert: "INSERT INTO subnet_epoch VALUES ($1, $2, 1)",
    },
    Windowed {
        table: "basket_snapshot",
        policy: "33 days",
        chunk: "7 days",
        insert: "INSERT INTO basket_snapshot VALUES ($1, $2, decode(repeat('00', 32), 'hex'), 0, 0, 0)",
    },
];

/// The row past the policy by more than one chunk.
const OLD: i32 = 1;
/// The row past the policy whose chunk still reaches into the window.
const EDGE: i32 = 2;
const RECENT: i32 = 3;

const MARGIN: TimeDelta = TimeDelta::seconds(10);

#[tokio::test]
async fn retention_drops_rows_past_each_policy() {
    let (_, url) = support::migrated().await;
    let mut conn = PgConnection::connect(&url).await.unwrap();

    for windowed in TABLES {
        let table = windowed.table;
        let job = retention_job(&mut conn, &windowed).await;
        sqlx::query("SELECT alter_job($1, scheduled => false)")
            .bind(job)
            .execute(&mut conn)
            .await
            .unwrap();
        let edge = insert_edge_row(&mut conn, &windowed).await;
        let policy = interval(&mut conn, windowed.policy).await;
        let chunk = interval(&mut conn, windowed.chunk).await;
        let cutoff = edge.cutoff;
        let hour = TimeDelta::hours(1);
        insert(&mut conn, &windowed, cutoff - chunk - hour, OLD).await;
        insert(&mut conn, &windowed, cutoff + hour, RECENT).await;

        sqlx::query("CALL run_job($1)")
            .bind(job)
            .execute(&mut conn)
            .await
            .unwrap();

        let kept: Vec<i32> = sqlx::query_scalar(&format!(
            "SELECT block_number FROM {table} ORDER BY block_number"
        ))
        .fetch_all(&mut conn)
        .await
        .unwrap();
        assert_eq!(kept, [EDGE, RECENT], "{table}");
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        let age = now - edge.ts;
        assert!(
            age > policy && age <= policy + chunk + MARGIN,
            "{table}: the kept row is {age} old, not past the policy of {policy} by up to a chunk"
        );
    }
}

struct Edge {
    cutoff: DateTime<Utc>,
    ts: DateTime<Utc>,
}

/// Inserts the `EDGE` row at the start of the chunk that holds the policy's cutoff. Where chunks
/// start depends on the date, so the row's age is read from the chunk, not fixed. Waits for the
/// next chunk when the cutoff is within `MARGIN` of the chunk's end, because the policy would
/// then pass the end before it runs.
async fn insert_edge_row(conn: &mut PgConnection, windowed: &Windowed) -> Edge {
    let table = windowed.table;
    loop {
        let cutoff: DateTime<Utc> = sqlx::query_scalar("SELECT now() - $1::text::interval")
            .bind(windowed.policy)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        insert(conn, windowed, cutoff, EDGE).await;
        let (start, end): (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
            "SELECT range_start, range_end FROM timescaledb_information.chunks \
             WHERE hypertable_name = $1 AND range_start <= $2 AND range_end > $2",
        )
        .bind(table)
        .bind(cutoff)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        if end - cutoff > MARGIN {
            sqlx::query(&format!(
                "UPDATE {table} SET ts = $1 WHERE block_number = $2"
            ))
            .bind(start)
            .bind(EDGE)
            .execute(&mut *conn)
            .await
            .unwrap();
            return Edge { cutoff, ts: start };
        }
        sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *conn)
            .await
            .unwrap();
        let wait = end - cutoff + TimeDelta::seconds(1);
        tokio::time::sleep(wait.to_std().unwrap()).await;
    }
}

async fn retention_job(conn: &mut PgConnection, windowed: &Windowed) -> i32 {
    let (job, drop_after, chunk): (i32, String, String) = sqlx::query_as(
        "SELECT j.job_id, j.config->>'drop_after', d.time_interval::text \
         FROM timescaledb_information.jobs j \
         JOIN timescaledb_information.dimensions d USING (hypertable_name) \
         WHERE j.proc_name = 'policy_retention' AND j.hypertable_name = $1",
    )
    .bind(windowed.table)
    .fetch_one(conn)
    .await
    .unwrap();
    assert_eq!(drop_after, windowed.policy, "{}", windowed.table);
    assert_eq!(chunk, windowed.chunk, "{}", windowed.table);

    job
}

async fn insert(conn: &mut PgConnection, windowed: &Windowed, ts: DateTime<Utc>, block: i32) {
    sqlx::query(windowed.insert)
        .bind(ts)
        .bind(block)
        .execute(conn)
        .await
        .unwrap();
}

async fn interval(conn: &mut PgConnection, text: &str) -> TimeDelta {
    let micros: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM $1::text::interval) * 1e6)::bigint")
            .bind(text)
            .fetch_one(conn)
            .await
            .unwrap();

    TimeDelta::microseconds(micros)
}

#[tokio::test]
async fn retention_reads_the_policy_of_each_table_and_none_without_one() {
    let (store, url) = support::migrated().await;
    let days = |n: u64| Some(Duration::from_secs(n * 24 * 60 * 60));

    assert_eq!(store.retention("subnet_price").await.unwrap(), days(4));
    assert_eq!(store.retention("epoch_dividend").await.unwrap(), days(33));
    assert_eq!(store.retention("subnet_epoch").await.unwrap(), days(33));
    assert_eq!(store.retention("basket_snapshot").await.unwrap(), days(33));
    assert_eq!(store.retention("validator").await.unwrap(), None);

    let mut conn = PgConnection::connect(&url).await.unwrap();
    sqlx::query("SELECT remove_retention_policy('subnet_price')")
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(store.retention("subnet_price").await.unwrap(), None);
    assert_eq!(store.retention("epoch_dividend").await.unwrap(), days(33));
}
