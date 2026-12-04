#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]
//! A migrated database of its own for each test, and helpers that read and move a job's tables.

// The container, the template, and the clone lock are the store's, so both crates' tests run
// against one definition of them.
#[path = "../../../store/tests/support/mod.rs"]
mod db;

use bt_domain::BlockNumber;
use bt_store::Store;
use sqlx::Row;
use std::collections::BTreeMap;

/// The columns a correct rerun changes, left out of `dump_tables`.
const VOLATILE: [(&str, &str); 3] = [
    ("checkpoint", "updated_at"),
    ("checkpoint", "blocks_per_sec"),
    ("runtime_version", "fetched_at"),
];

pub async fn test_db() -> Store {
    db::migrated().await.0
}

/// Every table in `public`, each as its rows in primary key order, a row as the JSON text of
/// its columns without the `VOLATILE` ones. A table the migrations add later is in the dump with
/// no change here, and a table without a primary key fails the dump.
pub async fn dump_tables(store: &Store) -> BTreeMap<String, Vec<String>> {
    let mut tx = store.begin().await.unwrap();
    let tables = sqlx::query(
        "SELECT c.relname::text AS name, quote_ident(c.relname) AS ident, \
             string_agg(quote_ident(a.attname), ', ' ORDER BY array_position(i.indkey::int2[], a.attnum)) AS key \
         FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
         LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = ANY(i.indkey) \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') \
         GROUP BY c.relname",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    let mut dump = BTreeMap::new();
    for table in tables {
        let name: String = table.get("name");
        let ident: String = table.get("ident");
        let key: Option<String> = table.get("key");
        let key = key
            .ok_or_else(|| format!("{name} has no primary key to order its rows by"))
            .unwrap();
        let volatile: Vec<&str> = VOLATILE
            .iter()
            .filter(|(t, _)| *t == name)
            .map(|(_, column)| *column)
            .collect();
        let rows = sqlx::query_scalar(&format!(
            "SELECT (to_jsonb(t) - $1::text[])::text FROM {ident} t ORDER BY {key}"
        ))
        .bind(volatile)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        dump.insert(name, rows);
    }

    dump
}

/// Moves `worker`'s checkpoint back so that its next block is the one after `to`.
pub async fn rewind(store: &Store, worker: &str, to: BlockNumber) {
    let mut tx = store.begin().await.unwrap();
    let moved = sqlx::query("UPDATE checkpoint SET last_block = $2 WHERE worker = $1")
        .bind(worker)
        .bind(i32::try_from(to.get()).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(moved.rows_affected(), 1, "{worker} has no checkpoint");
    tx.commit().await.unwrap();
}
