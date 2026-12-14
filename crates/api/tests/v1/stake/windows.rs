use super::*;
use bt_domain::BlockNumber;

async fn commit_epochs_at(store: &Store, hours: i32) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "UPDATE checkpoint SET last_block = $1, last_block_ts = $2 WHERE worker = 'epochs'",
    )
    .bind(HEAD_BLOCK + hours)
    .bind(block_time(HEAD_BLOCK + hours))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    refresh(store).await;
}

#[tokio::test]
async fn stake_windows_end_at_the_checkpoints() {
    let store = seeded().await;
    let before = get(store.clone(), "/v1/subnets/7/stakes").await;
    assert_close(apy_of(&rows(&before.body), EARNER).0, EARNER_APY);

    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET last_block_ts = last_block_ts + INTERVAL '31 days'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let epochs = get(store.clone(), "/v1/subnets/7/stakes").await;
    let baskets = get(store.clone(), "/v1/subnets/0/stakes").await;
    for hotkey in [EARNER, IDLE] {
        assert_eq!(apy_of(&rows(&epochs.body), hotkey), (None, None));
    }
    assert_eq!(
        apy_of(&rows(&baskets.body), ROOT_FALLING_PRICE),
        (None, None)
    );
    for (hotkey, netuid) in [
        (EARNER, MEASURED_NETUID),
        (IDLE, MEASURED_NETUID),
        (ROOT_FALLING_PRICE, ROOT),
    ] {
        let answer = get(store.clone(), &stakes_of(hotkey)).await;
        assert_eq!(apy_at(&rows(&answer.body), &netuid), (None, None));
    }
}

#[tokio::test]
async fn stake_rows_newer_than_the_checkpoints_do_not_count() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    for h in 1..=7 {
        dividend(&mut tx, SPARSE, MEASURED_NETUID, h).await;
    }
    for h in 1..=5 {
        dividend(&mut tx, YOUNG_SUBNET_EARNER, YOUNG_NETUID, h).await;
    }
    snapshot(&mut tx, ROOT_FALLING_PRICE, 11, 0.45, SHARES).await;
    tx.commit().await.unwrap();
    refresh(&store).await;

    let measured = get(store.clone(), "/v1/subnets/7/stakes").await;
    let young = get(store.clone(), "/v1/subnets/8/stakes").await;
    let root = get(store.clone(), "/v1/subnets/0/stakes").await;
    let sparse = get(store.clone(), &stakes_of(SPARSE)).await;
    let idle = get(store.clone(), &stakes_of(IDLE)).await;
    let earner = get(store.clone(), &stakes_of(EARNER)).await;
    let falling = get(store, &stakes_of(ROOT_FALLING_PRICE)).await;

    assert_close(apy_of(&rows(&measured.body), EARNER).0, EARNER_APY);
    assert_close(apy_at(&rows(&earner.body), &MEASURED_NETUID).0, EARNER_APY);
    assert_eq!(apy_of(&rows(&measured.body), SPARSE), (None, None));
    assert_eq!(apy_of(&rows(&young.body), IDLE), (None, None));
    assert_ten_places(
        apy_of(&rows(&root.body), ROOT_FALLING_PRICE).0,
        falling_price_root_apr(),
    );
    assert_eq!(apy_at(&rows(&sparse.body), &MEASURED_NETUID), (None, None));
    assert_eq!(apy_at(&rows(&idle.body), &YOUNG_NETUID), (None, None));
    assert_ten_places(
        apy_at(&rows(&falling.body), &ROOT).0,
        falling_price_root_apr(),
    );
}

async fn seeded_with_40_epochs() -> Store {
    let store = seed().await;
    uneven_epochs(&store).await;
    let mut tx = store.begin().await.unwrap();
    for (nth, hotkey) in [PARTIAL_TAKE_EARNER, ZERO_TAKE_EARNER]
        .into_iter()
        .enumerate()
    {
        let nth = i64::try_from(nth).unwrap() + 1;
        for h in 13..=40 {
            let dividend = 1_000_000 + 91_000 * h * nth;
            let stake_at_epoch = 7_000_000_000 + 1_000_000 * h;
            epoch(
                &mut tx,
                hotkey,
                MEASURED_NETUID,
                -h,
                dividend,
                stake_at_epoch,
            )
            .await;
        }
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    store
}

#[tokio::test]
async fn stake_yields_follow_the_window_as_old_epochs_leave_it() {
    let store = seeded_with_40_epochs().await;
    let take = Take::new(u16::try_from(PARTIAL_TAKE_RAW).unwrap());

    for (hours, epochs_left) in [
        (0, 40),
        (679, 40),
        (680, 39),
        (695, 24),
        (709, 10),
        (710, 9),
    ] {
        commit_epochs_at(&store, hours).await;

        let epochs = epochs_in_the_30_days_to(&store, PARTIAL_TAKE_EARNER, hours).await;
        assert_eq!(epochs.len(), epochs_left, "hour {hours}");
        let want = epoch_apy(&EpochWindow {
            earned: epoch_sums(&epochs, take),
            take,
            subnet_epochs: u64::try_from(epochs_left).unwrap(),
            window_secs: THIRTY_DAYS_SECS,
        });
        assert_eq!(want.net.is_some(), epochs_left >= 10, "hour {hours}");
        let on_subnet = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
        let of_hotkey = rows::<i32>(
            &get(store.clone(), &stakes_of(PARTIAL_TAKE_EARNER))
                .await
                .body,
        );
        for got in [
            yield_at(&on_subnet, &ss58(PARTIAL_TAKE_EARNER)),
            yield_at(&of_hotkey, &MEASURED_NETUID),
        ] {
            assert_same(got.net, want.net);
            assert_same(got.gross, want.gross);
            assert_eq!(
                (got.window_seconds, got.points),
                (THIRTY_DAYS_SECS, u64::try_from(epochs_left).unwrap()),
                "hour {hours}"
            );
        }
        let idle = (epochs_left >= 10).then_some(0.0);
        assert_eq!(apy_of(&on_subnet, IDLE), (idle, idle), "hour {hours}");
    }
}

#[tokio::test]
async fn stake_yields_count_only_the_epochs_up_to_a_checkpoint_that_was_moved_back() {
    let store = seeded().await;
    let two_hours_back = BlockNumber::new(u32::try_from(HEAD_BLOCK - 2).unwrap());

    assert!(
        store
            .rewind_checkpoint("epochs", two_hours_back)
            .await
            .unwrap()
    );
    let moved_back = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    assert_eq!(apy_of(&moved_back, EARNER), (None, None));
    assert_eq!(yield_at(&moved_back, &ss58(EARNER)).window_seconds, 0);

    commit_epochs_at(&store, -2).await;
    let on_subnet = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_sparse = rows(&get(store, &stakes_of(SPARSE)).await.body);

    assert_close(apy_of(&on_subnet, EARNER).0, 0.143_230_563_259_995_06);
    assert_eq!(
        measured_over(&on_subnet, &ss58(EARNER)),
        apy_over(THIRTY_DAYS_SECS, 11)
    );
    assert_eq!(apy_of(&on_subnet, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(
        measured_over(&of_sparse, &MEASURED_NETUID),
        apy_over(THIRTY_DAYS_SECS, 2)
    );
}

#[tokio::test]
async fn a_stopped_ingest_keeps_the_rows_of_the_windows_it_serves() {
    let store = seeded().await;
    let paths = [
        "/v1/subnets/7/stakes".to_owned(),
        stakes_of(ROOT_FALLING_PRICE),
    ];
    let mut before = Vec::new();
    for path in &paths {
        before.push(get(store.clone(), path).await.body);
    }

    for (worker, tables) in [
        ("epochs", &["epoch_dividend", "subnet_epoch"][..]),
        ("baskets", &["basket_snapshot"][..]),
    ] {
        let anchor = store
            .checkpoint(worker)
            .await
            .unwrap()
            .last_block_ts
            .unwrap();
        store.drop_expired(tables, anchor).await.unwrap();
    }
    refresh(&store).await;
    let mut after = Vec::new();
    for path in &paths {
        after.push(get(store.clone(), path).await.body);
    }
    let mut conn = store.begin().await.unwrap();
    let scheduled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.jobs \
         WHERE proc_name = 'policy_retention' AND scheduled",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();

    assert_eq!(after, before);
    assert!(before[1].contains(r#""points":"#), "{}", before[1]);
    assert_eq!(scheduled, 0, "a retention policy runs on the wall clock");
}
