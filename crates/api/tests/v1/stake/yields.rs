use super::*;
use bt_domain::{Yield, root_apr};
use bt_test_support::apy::{BasketPoint, root_window};

async fn seeded_with_a_reused_netuid() -> Store {
    let store = seed().await;
    let mut tx = store.begin().await.unwrap();
    subnet(&mut tx, REUSED_NETUID, TEN_DAYS_BEFORE_HEAD).await;
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        stake(&mut tx, hotkey, REUSED_NETUID, 1_000).await;
        for h in 241..=270 {
            epoch(&mut tx, hotkey, REUSED_NETUID, -h, 10, 1_000).await;
        }
    }
    for h in 1..=12 {
        dividend(&mut tx, REUSED_NETUID_EARNER, REUSED_NETUID, -h).await;
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    store
}

#[tokio::test]
async fn stake_yields_read_only_the_epochs_of_the_subnet_that_holds_the_netuid_now() {
    let store = seeded_with_a_reused_netuid().await;

    let on_subnet = get(store.clone(), "/v1/subnets/9/stakes").await;
    let of_earner = get(store.clone(), &stakes_of(REUSED_NETUID_EARNER)).await;
    let of_first_earner = get(store.clone(), &stakes_of(FIRST_SUBNET_EARNER)).await;

    let on_subnet = rows(&on_subnet.body);
    let of_earner = rows(&of_earner.body);
    let of_first_earner = rows(&of_first_earner.body);
    for (net, gross) in [
        apy_of(&on_subnet, REUSED_NETUID_EARNER),
        apy_at(&of_earner, &REUSED_NETUID),
    ] {
        assert_close(net, EARNER_APY_OVER_10_DAYS);
        assert_close(gross, EARNER_APY_OVER_10_DAYS);
    }
    for apy in [
        apy_of(&on_subnet, FIRST_SUBNET_EARNER),
        apy_at(&of_first_earner, &REUSED_NETUID),
    ] {
        assert_eq!(apy, (Some(0.0), Some(0.0)));
    }
    for (measured, points) in [
        (measured_over(&on_subnet, &ss58(REUSED_NETUID_EARNER)), 12),
        (measured_over(&of_earner, &REUSED_NETUID), 12),
        (measured_over(&on_subnet, &ss58(FIRST_SUBNET_EARNER)), 0),
        (measured_over(&of_first_earner, &REUSED_NETUID), 0),
    ] {
        assert_eq!(measured, apy_over(TEN_DAYS_SECS, points));
    }
}

#[tokio::test]
async fn stake_yields_are_0_on_a_subnet_whose_10_epochs_paid_no_hotkey() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    for (netuid, epochs) in [(UNPAID_NETUID, 10), (BARELY_RUN_NETUID, 9)] {
        subnet(&mut tx, netuid, 1).await;
        stake(&mut tx, IDLE, netuid, 1_000).await;
        for h in 1..=epochs {
            unpaid_epoch(&mut tx, netuid, -h).await;
        }
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    let on_unpaid = rows(&get(store.clone(), "/v1/subnets/10/stakes").await.body);
    let on_barely_run = rows(&get(store.clone(), "/v1/subnets/11/stakes").await.body);
    let of_idle = rows(&get(store, &stakes_of(IDLE)).await.body);

    assert_eq!(apy_of(&on_unpaid, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(apy_at(&of_idle, &UNPAID_NETUID), (Some(0.0), Some(0.0)));
    assert_eq!(apy_of(&on_barely_run, IDLE), (None, None));
    assert_eq!(apy_at(&of_idle, &BARELY_RUN_NETUID), (None, None));
    for measured in [
        measured_over(&on_unpaid, &ss58(IDLE)),
        measured_over(&on_barely_run, &ss58(IDLE)),
    ] {
        assert_eq!(measured, apy_over(THIRTY_DAYS_SECS, 0));
    }
}

#[tokio::test]
async fn stake_yields_of_a_removed_subnet_are_dropped_when_its_netuid_is_registered_again() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    subnet(&mut tx, REUSED_NETUID, 1).await;
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        stake(&mut tx, hotkey, REUSED_NETUID, 1_000).await;
        for h in 241..=270 {
            epoch(&mut tx, hotkey, REUSED_NETUID, -h, 10, 1_000).await;
        }
    }
    tx.commit().await.unwrap();
    refresh(&store).await;
    let on_first_subnet = rows(&get(store.clone(), "/v1/subnets/9/stakes").await.body);
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        assert_close(apy_of(&on_first_subnet, hotkey).0, 36.877_540_751_204_215);
        assert_eq!(
            measured_over(&on_first_subnet, &ss58(hotkey)),
            apy_over(THIRTY_DAYS_SECS, 30)
        );
    }

    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "UPDATE subnet SET registered_block = $1, seen_block = $1, seen_ts = $2 WHERE netuid = $3",
    )
    .bind(TEN_DAYS_BEFORE_HEAD)
    .bind(block_time(TEN_DAYS_BEFORE_HEAD))
    .bind(REUSED_NETUID)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let on_second_subnet = rows(&get(store.clone(), "/v1/subnets/9/stakes").await.body);
    let of_earner = rows(&get(store, &stakes_of(REUSED_NETUID_EARNER)).await.body);
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        assert_eq!(apy_of(&on_second_subnet, hotkey), (None, None));
        assert_eq!(
            measured_over(&on_second_subnet, &ss58(hotkey)),
            apy_over(TEN_DAYS_SECS, 0)
        );
    }
    assert_eq!(apy_at(&of_earner, &REUSED_NETUID), (None, None));
    assert_eq!(
        measured_over(&of_earner, &REUSED_NETUID),
        apy_over(TEN_DAYS_SECS, 0)
    );
}

#[tokio::test]
async fn stake_sums_count_only_the_epochs_from_the_registration_block_on() {
    let store = seeded_with_a_reused_netuid().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE subnet SET seen_ts = $1 WHERE netuid = $2")
        .bind(block_time(JOB_START_BLOCK))
        .bind(REUSED_NETUID)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let on_subnet = rows(&get(store.clone(), "/v1/subnets/9/stakes").await.body);
    let of_earner = rows(&get(store, &stakes_of(REUSED_NETUID_EARNER)).await.body);

    assert_close(apy_of(&on_subnet, REUSED_NETUID_EARNER).0, EARNER_APY);
    assert_eq!(
        apy_of(&on_subnet, FIRST_SUBNET_EARNER),
        (Some(0.0), Some(0.0))
    );
    for (measured, points) in [
        (measured_over(&on_subnet, &ss58(REUSED_NETUID_EARNER)), 12),
        (measured_over(&of_earner, &REUSED_NETUID), 12),
        (measured_over(&on_subnet, &ss58(FIRST_SUBNET_EARNER)), 0),
    ] {
        assert_eq!(measured, apy_over(THIRTY_DAYS_SECS, points));
    }
}

#[tokio::test]
async fn stake_yields_are_null_on_a_netuid_whose_registration_is_not_stored() {
    let store = seeded().await;
    let before = get(store.clone(), "/v1/subnets/7/stakes").await;
    assert_close(apy_of(&rows(&before.body), EARNER).0, EARNER_APY);
    let mut tx = store.begin().await.unwrap();
    sqlx::query("DELETE FROM subnet WHERE netuid = $1")
        .bind(MEASURED_NETUID)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let on_subnet = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_earner = rows(&get(store, &stakes_of(EARNER)).await.body);

    for hotkey in [EARNER, IDLE] {
        assert_eq!(apy_of(&on_subnet, hotkey), (None, None));
        assert_eq!(measured_over(&on_subnet, &ss58(hotkey)), apy_over(0, 0));
    }
    assert_eq!(apy_at(&of_earner, &MEASURED_NETUID), (None, None));
    assert_eq!(measured_over(&of_earner, &MEASURED_NETUID), apy_over(0, 0));
}

#[tokio::test]
async fn stake_yields_are_null_while_the_start_time_of_the_job_is_unknown() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET start_block_ts = NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let on_subnet = get(store.clone(), "/v1/subnets/7/stakes").await;
    let on_root = get(store, "/v1/subnets/0/stakes").await;

    assert_eq!(on_subnet.status, StatusCode::OK);
    assert_eq!(on_root.status, StatusCode::OK);
    let (on_subnet, on_root) = (rows(&on_subnet.body), rows(&on_root.body));
    assert_eq!(apy_of(&on_subnet, EARNER), (None, None));
    assert_eq!(measured_over(&on_subnet, &ss58(EARNER)), apy_over(0, 0));
    assert_eq!(apy_of(&on_root, ROOT_FALLING_PRICE), (None, None));
    assert_eq!(
        measured_over(&on_root, &ss58(ROOT_FALLING_PRICE)),
        apr_over(0, 0)
    );
}

async fn start_jobs_at(store: &Store, block: i32) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET start_block = $1, start_block_ts = $2")
        .bind(block)
        .bind(block_time(block))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(store).await;
}

#[tokio::test]
async fn stake_yields_are_null_over_the_12_hours_of_a_start_at_the_head() {
    let store = seeded().await;
    start_jobs_at(&store, HEAD_BLOCK - 12).await;

    let on_subnet = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_earner = rows(&get(store.clone(), &stakes_of(EARNER)).await.body);
    let on_root = rows(&get(store.clone(), "/v1/subnets/0/stakes").await.body);
    let of_fund = rows(&get(store, &stakes_of(ROOT_FALLING_PRICE)).await.body);

    for hotkey in [EARNER, IDLE, FULL_TAKE, SPARSE] {
        assert_eq!(apy_of(&on_subnet, hotkey), (None, None), "{hotkey:?}");
    }
    assert_eq!(
        measured_over(&on_subnet, &ss58(EARNER)),
        apy_over(43_200, 11)
    );
    assert_eq!(measured_over(&on_subnet, &ss58(IDLE)), apy_over(43_200, 0));
    assert_eq!(apy_at(&of_earner, &MEASURED_NETUID), (None, None));
    assert_eq!(
        measured_over(&of_earner, &MEASURED_NETUID),
        apy_over(43_200, 11)
    );
    assert_eq!(apy_of(&on_root, ROOT_FALLING_PRICE), (None, None));
    assert_eq!(
        measured_over(&on_root, &ss58(ROOT_FALLING_PRICE)),
        apr_over(43_200, 1)
    );
    assert_eq!(apy_at(&of_fund, &ROOT), (None, None));
    assert_eq!(measured_over(&of_fund, &ROOT), apr_over(43_200, 1));
}

#[tokio::test]
async fn stake_yields_have_a_value_from_a_span_of_7_days() {
    let store = seeded().await;

    start_jobs_at(&store, HEAD_BLOCK - 7 * 24).await;
    let a_week = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    start_jobs_at(&store, HEAD_BLOCK - 7 * 24 + 1).await;
    let an_hour_short = rows(&get(store, "/v1/subnets/7/stakes").await.body);

    assert_close(apy_of(&a_week, EARNER).0, 0.869_797_234_562_390_1);
    assert_eq!(apy_of(&a_week, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(measured_over(&a_week, &ss58(EARNER)), apy_over(604_800, 12));
    assert_eq!(apy_of(&an_hour_short, EARNER), (None, None));
    assert_eq!(apy_of(&an_hour_short, IDLE), (None, None));
    assert_eq!(
        measured_over(&an_hour_short, &ss58(EARNER)),
        apy_over(601_200, 12)
    );
}

async fn seeded_with_uneven_epochs() -> Store {
    let store = seed().await;
    uneven_epochs(&store).await;
    refresh(&store).await;

    store
}

async fn epochs_in_the_window(store: &Store, hotkey: Hotkey) -> Vec<EpochYield> {
    epochs_in_the_30_days_to(store, hotkey, 0).await
}

/// The snapshots of `fund` in the 30 days up to the head, as rows, oldest first.
async fn snapshots_in_the_window(store: &Store, fund: Hotkey) -> Vec<BasketPoint> {
    let mut tx = store.begin().await.unwrap();
    let rows: Vec<(DateTime<Utc>, i64, String, String)> = sqlx::query_as(
        "SELECT ts, nav_tao, shares::text, rate_bits::text FROM basket_snapshot \
         WHERE hotkey = $1 AND ts > $2 AND block_number <= 100000 ORDER BY ts",
    )
    .bind(fund.bytes().as_slice())
    .bind(head() - TimeDelta::days(30))
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    rows.into_iter()
        .map(|(ts, nav_tao, shares, rate_bits)| BasketPoint {
            ts: Timestamp(ts),
            nav_tao: Rao::new(nav_tao.try_into().unwrap()),
            shares: shares.parse().unwrap(),
            rate_bits: rate_bits.parse().unwrap(),
        })
        .collect()
}

type Case = fn(Yield) -> bool;

#[tokio::test]
async fn stake_apys_equal_the_domain_values_of_the_same_rows() {
    let store = seeded_with_uneven_epochs().await;
    let earned_at_no_take: Case = |apy| apy.net > Some(0.0) && apy.gross == apy.net;
    let cases: [(Hotkey, i32, Case); 7] = [
        (EARNER, 0, earned_at_no_take),
        (ZERO_TAKE_EARNER, 0, earned_at_no_take),
        (PARTIAL_TAKE_EARNER, PARTIAL_TAKE_RAW, |apy| {
            apy.net > Some(0.0) && apy.gross > apy.net
        }),
        (FULL_TAKE_EARNER, FULL_TAKE_RAW, |apy| {
            apy.net > Some(0.0) && apy.gross.is_none()
        }),
        (IDLE, 0, |apy| {
            apy.net == Some(0.0) && apy.gross == Some(0.0)
        }),
        (FULL_TAKE, FULL_TAKE_RAW, |apy| {
            apy.net == Some(0.0) && apy.gross.is_none()
        }),
        (SPARSE, 0, |apy| apy.net.is_none() && apy.gross.is_none()),
    ];
    let (subnet_epochs, window_secs) = (12, THIRTY_DAYS_SECS);

    let on_subnet = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    for (hotkey, take, is_the_case) in cases {
        let take = Take::new(u16::try_from(take).unwrap());
        let epochs = epochs_in_the_window(&store, hotkey).await;
        let want = epoch_apy(&EpochWindow {
            earned: epoch_sums(&epochs, take),
            take,
            subnet_epochs,
            window_secs,
        });
        assert!(is_the_case(want), "{hotkey:?}: {want:?}");

        let of_hotkey = rows::<i32>(&get(store.clone(), &stakes_of(hotkey)).await.body);
        for (net, gross) in [
            apy_of(&on_subnet, hotkey),
            apy_at(&of_hotkey, &MEASURED_NETUID),
        ] {
            assert_same(net, want.net);
            assert_same(gross, want.gross);
        }
    }
    let stakeless_epoch = epochs_in_the_window(&store, ZERO_TAKE_EARNER).await;
    assert!(
        stakeless_epoch
            .iter()
            .any(|epoch| epoch.stake_at_epoch == Alpha::ZERO)
    );

    let on_root = rows::<String>(&get(store.clone(), "/v1/subnets/0/stakes").await.body);
    for (fund, has_an_apr) in [
        (ROOT_FALLING_PRICE, true),
        (ROOT_DUST_REDEMPTION, false),
        (ROOT_EMPTIED_MID_WINDOW, false),
        (ROOT_ZERO_NAV_MID_WINDOW, false),
    ] {
        let snapshots = snapshots_in_the_window(&store, fund).await;
        assert_eq!(snapshots.len(), 11, "{fund:?}");
        let want =
            root_window(&snapshots).and_then(|window| root_apr(&window, THIRTY_DAYS_SECS).net);
        assert_eq!(want.is_some(), has_an_apr, "{fund:?}: {want:?}");

        let of_fund = rows::<i32>(&get(store.clone(), &stakes_of(fund)).await.body);
        for (net, gross) in [apy_of(&on_root, fund), apy_at(&of_fund, &ROOT)] {
            assert_same(net, want);
            assert_eq!(gross, None);
        }
    }
}

#[tokio::test]
async fn stake_gross_yields_follow_a_take_that_changed() {
    let store = seeded_with_uneven_epochs().await;
    let before = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE validator SET take = $1 WHERE hotkey = $2")
        .bind(2 * PARTIAL_TAKE_RAW)
        .bind(PARTIAL_TAKE_EARNER.bytes().as_slice())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let take = Take::new(u16::try_from(2 * PARTIAL_TAKE_RAW).unwrap());
    let epochs = epochs_in_the_window(&store, PARTIAL_TAKE_EARNER).await;
    let want = epoch_apy(&EpochWindow {
        earned: epoch_sums(&epochs, take),
        take,
        subnet_epochs: 12,
        window_secs: THIRTY_DAYS_SECS,
    });
    let after = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_hotkey = rows::<i32>(&get(store, &stakes_of(PARTIAL_TAKE_EARNER)).await.body);
    let (net_before, gross_before) = apy_of(&before, PARTIAL_TAKE_EARNER);
    for (net, gross) in [
        apy_of(&after, PARTIAL_TAKE_EARNER),
        apy_at(&of_hotkey, &MEASURED_NETUID),
    ] {
        assert_eq!(net, net_before);
        assert_same(gross, want.gross);
        assert!(
            gross > gross_before,
            "{gross:?} is not above {gross_before:?}"
        );
    }
}
