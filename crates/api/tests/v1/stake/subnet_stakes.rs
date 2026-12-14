use super::*;

#[tokio::test]
async fn subnet_stakes_serves_null_below_10_epochs_and_for_the_gross_at_a_full_take() {
    let store = seeded().await;

    let answer = get(store, "/v1/subnets/7/stakes").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    let rows = rows(&answer.body);
    let (net, gross) = apy_of(&rows, EARNER);
    assert_close(net, EARNER_APY);
    assert_close(gross, EARNER_APY);
    assert_eq!(apy_of(&rows, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(apy_of(&rows, FULL_TAKE), (Some(0.0), None));
    assert_eq!(apy_of(&rows, SPARSE), (None, None));
    for (hotkey, points) in [(EARNER, 12), (IDLE, 0), (FULL_TAKE, 0), (SPARSE, 3)] {
        assert_eq!(
            measured_over(&rows, &ss58(hotkey)),
            apy_over(THIRTY_DAYS_SECS, points),
            "{hotkey:?}"
        );
    }
    insta::assert_snapshot!(to_eight_digits(&answer.body));
}

#[tokio::test]
async fn subnet_stakes_serves_the_root_apr_with_a_null_gross_at_netuid_0() {
    let store = seeded().await;

    let answer = get(store, "/v1/subnets/0/stakes").await;

    assert_eq!(answer.status, StatusCode::OK);
    let rows = rows(&answer.body);
    let (net, gross) = apy_of(&rows, ROOT_FALLING_PRICE);
    assert_ten_places(net, falling_price_root_apr());
    assert_eq!(gross, None);
    for fund in [
        ROOT_DUST_REDEMPTION,
        ROOT_EMPTIED_MID_WINDOW,
        ROOT_ZERO_NAV_MID_WINDOW,
    ] {
        assert_eq!(apy_of(&rows, fund), (None, None), "{fund:?}");
    }
    for row in &rows {
        assert_eq!(
            measured_over(&rows, &row.key),
            apr_over(THIRTY_DAYS_SECS, 11)
        );
    }
    assert_eq!(rows.len(), 4);
}

#[tokio::test]
async fn subnet_stakes_orders_by_stake_then_by_hotkey() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    let above_2_pow_53 = i64::MAX;
    for (hotkey, alpha_stake) in [
        (SPARSE, 5),
        (ALICE, 5),
        (EARNER, 5),
        (FULL_TAKE, above_2_pow_53),
    ] {
        stake(&mut tx, hotkey, 3, alpha_stake).await;
    }
    stake(&mut tx, YOUNG_SUBNET_EARNER, 4, 9).await;
    price(&mut tx, 3, 0, 2_500_000_000).await;
    price(&mut tx, 3, 1, 9_000_000_000).await;
    price(&mut tx, 4, 0, 7_000_000_000).await;
    tx.commit().await.unwrap();

    let answer = get(store, "/v1/subnets/3/stakes").await;

    let row = |hotkey: String, stake: &str, value: &str| {
        (hotkey, stake.to_owned(), Some(value.to_owned()))
    };
    assert_eq!(
        amounts::<String>(&answer.body),
        [
            row(
                ss58(FULL_TAKE),
                "9223372036854775807",
                "23058430092136939517"
            ),
            row(ss58(EARNER), "5", "12"),
            row(ss58(SPARSE), "5", "12"),
            row(ALICE_SS58.to_owned(), "5", "12"),
        ]
    );
}

#[tokio::test]
async fn subnet_stakes_pages_follow_the_cursor_through_equal_stakes() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    for (hotkey, alpha_stake) in [
        (SPARSE, 5),
        (ALICE, 5),
        (EARNER, 5),
        (YOUNG_SUBNET_EARNER, 2),
        (FULL_TAKE, i64::MAX),
    ] {
        stake(&mut tx, hotkey, 3, alpha_stake).await;
    }
    stake(&mut tx, IDLE, 4, 5).await;
    tx.commit().await.unwrap();
    let app = bt_api::router(support::state(store, bt_api::ApiConfig::default()));

    let pages = support::pages(app.clone(), "/v1/subnets/3/stakes?limit=2").await;
    let whole = support::pages(app.clone(), "/v1/subnets/3/stakes").await;
    let of_validators = support::get(app, "/v1/subnets/3/stakes?cursor=0200000001").await;

    let hotkeys: Vec<Vec<String>> = pages
        .iter()
        .map(|page| {
            let hotkeys = page
                .iter()
                .map(|row| row.get("hotkey").unwrap().as_str().unwrap());
            hotkeys.map(str::to_owned).collect()
        })
        .collect();
    assert_eq!(
        hotkeys,
        [
            vec![ss58(FULL_TAKE), ss58(EARNER)],
            vec![ss58(SPARSE), ALICE_SS58.to_owned()],
            vec![ss58(YOUNG_SUBNET_EARNER)],
        ]
    );
    assert_eq!(whole.len(), 1);
    assert_eq!(whole.concat(), pages.concat());
    assert_eq!(of_validators.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn subnet_stakes_answers_404_for_a_netuid_with_no_stake_and_no_pool() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    price(&mut tx, 12, 0, 1_000).await;
    price(&mut tx, 13, 5, 1_000).await;
    tx.commit().await.unwrap();
    let past_every_stake = format!("030000000000000001{}", "01".repeat(32));

    for path in [
        "/v1/subnets/12/stakes".to_owned(),
        "/v1/subnets/0/stakes".to_owned(),
        format!("/v1/subnets/12/stakes?cursor={past_every_stake}"),
    ] {
        let answer = get(store.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert!(support::data(&answer.body).is_empty(), "{}", answer.body);
        assert!(answer.header("etag").is_some(), "{path}");
    }
    for path in [
        "/v1/subnets/13/stakes".to_owned(),
        "/v1/subnets/65535/stakes".to_owned(),
        format!("/v1/subnets/13/stakes?cursor={past_every_stake}"),
    ] {
        let answer = get(store.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            answer.body,
            r#"{"detail":"subnet not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#,
            "{path}"
        );
        assert_eq!(answer.header("etag"), None, "{path}");
    }
}

#[tokio::test]
async fn subnet_stakes_serves_the_stakes_of_a_subnet_with_no_pool() {
    let store = seeded().await;

    let answer = get(store, "/v1/subnets/7/stakes").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(support::data(&answer.body).len(), 4, "{}", answer.body);
}
