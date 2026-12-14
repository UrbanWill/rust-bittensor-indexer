use super::*;

#[tokio::test]
async fn validator_stakes_serves_0_for_no_dividend_and_the_root_apr_at_netuid_0() {
    let store = seeded().await;

    let idle = get(store.clone(), &stakes_of(IDLE)).await;
    let falling = get(store.clone(), &stakes_of(ROOT_FALLING_PRICE)).await;

    assert_eq!(idle.status, StatusCode::OK);
    assert_eq!(idle.header("content-type"), Some("application/json"));
    assert_eq!(idle.header("cache-control"), Some("public, max-age=12"));
    let on = rows(&idle.body);
    assert_eq!(apy_at(&on, &MEASURED_NETUID), (Some(0.0), Some(0.0)));
    assert_eq!(apy_at(&on, &YOUNG_NETUID), (None, None));
    let (net, gross) = apy_at(&rows(&falling.body), &ROOT);
    assert_ten_places(net, falling_price_root_apr());
    assert_eq!(gross, None);
    for fund in [
        ROOT_DUST_REDEMPTION,
        ROOT_EMPTIED_MID_WINDOW,
        ROOT_ZERO_NAV_MID_WINDOW,
    ] {
        let answer = get(store.clone(), &stakes_of(fund)).await;
        assert_eq!(apy_at(&rows(&answer.body), &ROOT), (None, None), "{fund:?}");
    }
    insta::assert_snapshot!(to_eight_digits(&idle.body));
    insta::assert_snapshot!(to_eight_digits(&falling.body));
}

#[tokio::test]
async fn validator_stakes_measures_a_young_subnet_from_its_registration() {
    let store = seed().await;
    let mut tx = store.begin().await.unwrap();
    let a_fifth = FULL_TAKE_RAW / 5;
    validator(&mut tx, EARNER, a_fifth).await;
    stake(&mut tx, EARNER, YOUNG_NETUID, 1_000).await;
    for h in 1..=12 {
        dividend(&mut tx, EARNER, YOUNG_NETUID, -h).await;
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    let earner = get(store.clone(), &stakes_of(EARNER)).await;
    let full_take = get(store.clone(), &stakes_of(FULL_TAKE)).await;
    let sparse = get(store, &stakes_of(SPARSE)).await;

    let on = rows(&earner.body);
    let (net, gross) = apy_at(&on, &MEASURED_NETUID);
    assert_close(net, EARNER_APY);
    assert_close(gross, EARNER_GROSS_APY);
    assert_eq!(
        measured_over(&on, &MEASURED_NETUID),
        apy_over(THIRTY_DAYS_SECS, 12)
    );
    let (net, gross) = apy_at(&on, &YOUNG_NETUID);
    assert_close(net, EARNER_APY_OVER_10_DAYS);
    assert_close(gross, EARNER_GROSS_APY_OVER_10_DAYS);
    assert_eq!(
        measured_over(&on, &YOUNG_NETUID),
        apy_over(TEN_DAYS_SECS, 12)
    );
    assert_eq!(
        apy_at(&rows(&full_take.body), &MEASURED_NETUID),
        (Some(0.0), None)
    );
    assert_eq!(apy_at(&rows(&sparse.body), &MEASURED_NETUID), (None, None));
}

#[tokio::test]
async fn validator_stakes_orders_by_value_then_by_netuid_with_an_unpriced_stake_last() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    let above_2_pow_53 = i64::MAX;
    for (netuid, alpha_stake) in [(6, 100), (5, 7), (2, 7), (ROOT, 9), (1, above_2_pow_53)] {
        stake(&mut tx, ALICE, netuid, alpha_stake).await;
    }
    stake(&mut tx, EARNER, 3, 8).await;
    for (netuid, blocks_before_tip, rao_per_alpha) in [
        (1, 0, 1),
        (2, 0, 3_000_000_000),
        (5, 0, 3_000_000_000),
        (6, 1, 5_000_000_000),
    ] {
        price(&mut tx, netuid, blocks_before_tip, rao_per_alpha).await;
    }
    tx.commit().await.unwrap();

    let answer = get(store, &format!("/v1/validators/{ALICE_SS58}/stakes")).await;

    let row = |netuid: i32, stake: &str, value: Option<&str>| {
        (netuid, stake.to_owned(), value.map(str::to_owned))
    };
    assert_eq!(
        amounts::<i32>(&answer.body),
        [
            row(1, "9223372036854775807", Some("9223372036")),
            row(2, "7", Some("21")),
            row(5, "7", Some("21")),
            row(ROOT, "9", Some("9")),
            row(6, "100", None),
        ]
    );
}

#[tokio::test]
async fn validator_stakes_answers_400_for_a_malformed_hotkey_and_404_for_an_unknown_one() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    stake(&mut tx, ALICE, MEASURED_NETUID, 1_000).await;
    validator(&mut tx, IDLE, 0).await;
    tx.commit().await.unwrap();
    let alice_on_polkadot = "15oF4uVJwmo4TdGW7VfQxNLavjCXviqxT9S1MgbjMNHr6Sp5";
    let alice_with_a_bad_checksum = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQZ";
    let alice_in_hex = "0xd43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d";
    let without_stake = ss58(IDLE);

    let alice = get(
        store.clone(),
        &format!("/v1/validators/{ALICE_SS58}/stakes"),
    )
    .await;
    assert_eq!(
        alice.body,
        concat!(
            r#"{"data":[{"netuid":7,"stake_alpha_raw":"1000","stake_value_rao":null,"yield":{"kind":"apy","net":null,"gross":null,"window_seconds":0,"points":0}}],"#,
            r#""as_of":{"block":null,"time":null,"sources":{"baskets":null,"epochs":null,"prices":null,"validators":null}},"#,
            r#""next_cursor":null}"#
        )
    );

    for hotkey in [
        alice_on_polkadot,
        alice_with_a_bad_checksum,
        alice_in_hex,
        "hotkey-idle",
    ] {
        let answer = get(store.clone(), &format!("/v1/validators/{hotkey}/stakes")).await;

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{hotkey}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/problem+json"),
            "{hotkey}"
        );
        assert_eq!(
            answer.body,
            r#"{"detail":"the hotkey is not an SS58 address with prefix 42","invalid_params":[{"name":"hotkey","reason":"the hotkey is not an SS58 address with prefix 42"}],"status":400,"title":"Bad Request","type":"/problems/invalid-parameter"}"#,
            "{hotkey}"
        );
        assert_eq!(answer.header("cache-control"), None, "{hotkey}");
        assert_eq!(answer.header("etag"), None, "{hotkey}");
    }

    let answer = get(
        store.clone(),
        &format!("/v1/validators/{without_stake}/stakes"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert!(support::data(&answer.body).is_empty(), "{}", answer.body);
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    assert!(answer.header("etag").is_some());

    let unknown = ss58(SPARSE);
    let answer = get(store, &format!("/v1/validators/{unknown}/stakes")).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(
        answer.body,
        r#"{"detail":"validator not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#
    );
    assert_eq!(answer.header("etag"), None);
}
