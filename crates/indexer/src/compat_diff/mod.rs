//! The `compat diff` subcommand: our answer of each compat route against the squid's, aligned to
//! the block the squid served.
//!
//! The squid's URL is the operator's secret. No output and no error names it.

mod compare;
mod pools;

use crate::config;
use bt_domain::BlockNumber;
use bt_store::{PoolSettings, Store};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::builder::TypedValueParser;
use clap::error::ErrorKind;
use compare::{Diff, Reply};
use serde::Serialize;
use serde_json::Value;
use std::error::Error as _;
use std::ffi::OsStr;
use std::process::ExitCode;
use std::time::Duration;
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// A route `compat diff` compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Route {
    /// `GET /pools`.
    Pools,
}

impl Route {
    const ALL: [Route; 1] = [Route::Pools];
}

/// What one route's diff found.
#[derive(Debug, PartialEq)]
pub struct RouteReport {
    /// The route.
    pub route: &'static str,
    /// The block both sides were compared at. `None` when no block was found.
    pub aligned: Option<BlockNumber>,
    /// Every difference, in the order they are printed.
    pub diffs: Vec<Diff>,
}

impl RouteReport {
    fn unaligned(route: &'static str, diff: Diff) -> Self {
        RouteReport {
            route,
            aligned: None,
            diffs: vec![diff],
        }
    }
}

/// Parses `--squid` into a URL. Its error leaves the value out, unlike clap's own.
#[derive(Clone)]
pub struct SquidUrl;

impl TypedValueParser for SquidUrl {
    type Value = Url;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Url, clap::Error> {
        value
            .to_str()
            .and_then(|s| Url::parse(s).ok())
            .ok_or_else(|| {
                clap::Error::raw(
                    ErrorKind::ValueValidation,
                    "--squid is not a valid URL. The value is not shown, as it is a secret.\n",
                )
                .with_cmd(cmd)
            })
    }
}

/// The squid's API.
struct Squid {
    client: reqwest::Client,
    base: Url,
}

impl Squid {
    fn new(base: Url) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .map_err(reqwest::Error::without_url)?;

        Ok(Squid { client, base })
    }

    /// The JSON array the squid answers `GET <base>/<path>` with, or how it answered instead.
    async fn rows(&self, path: &str) -> Result<Vec<Value>, Reply> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| Reply::Failed("the squid URL cannot take a path".to_owned()))?
            .pop_if_empty()
            .extend(path.split('/'));

        let response = self.client.get(url).send().await.map_err(failed)?;
        let status = response.status();
        if status != reqwest::StatusCode::OK {
            return Err(Reply::Http(status.as_u16()));
        }

        response.json().await.map_err(failed)
    }
}

/// `err` and its sources, without the URL that reqwest keeps in it.
fn failed(err: reqwest::Error) -> Reply {
    let err = err.without_url();
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }

    Reply::Failed(text)
}

/// Diffs `route`, or every route, against the squid at `squid`, and prints the result as text,
/// or as one JSON line with `json`. Exits with failure when any difference is found.
///
/// With `json`, an error is printed in the JSON line too, counted as a difference.
pub async fn run(squid: Url, route: Option<Route>, json: bool) -> anyhow::Result<ExitCode> {
    let at = Utc::now();
    let routes = route.map_or(Route::ALL.to_vec(), |route| vec![route]);
    let reports = connect_and_diff(squid, &routes).await;

    let differences = if json {
        println!("{}", render_json(at, &reports));
        reports.as_deref().map_or(1, total)
    } else {
        let reports = reports?;
        print!("{}", render_text(&reports));
        total(&reports)
    };

    Ok(if differences == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

async fn connect_and_diff(squid: Url, routes: &[Route]) -> anyhow::Result<Vec<RouteReport>> {
    let db = config::load::<config::Db>()?;
    let settings = PoolSettings {
        max_connections: 1,
        ..PoolSettings::ingest()
    };
    let store = Store::connect(db.database.exposed_url(), settings).await?;
    store.check_version().await?;

    diff(&store, &Squid::new(squid)?, routes).await
}

async fn diff(store: &Store, squid: &Squid, routes: &[Route]) -> anyhow::Result<Vec<RouteReport>> {
    let mut reports = Vec::with_capacity(routes.len());
    for route in routes {
        reports.push(match route {
            Route::Pools => pools::diff(store, squid).await?,
        });
    }

    Ok(reports)
}

fn total(reports: &[RouteReport]) -> usize {
    reports.iter().map(|r| r.diffs.len()).sum()
}

fn render_text(reports: &[RouteReport]) -> String {
    let mut out = String::new();
    for report in reports {
        let count = match report.diffs.len() {
            1 => "1 difference".to_owned(),
            n => format!("{n} differences"),
        };
        match report.aligned {
            Some(block) => out.push_str(&format!(
                "{}: aligned at block {block}, {count}\n",
                report.route
            )),
            None => out.push_str(&format!("{}: no aligned block, {count}\n", report.route)),
        }
        for diff in &report.diffs {
            out.push_str(&format!("  {diff}\n"));
        }
    }

    out
}

/// One run as one line of JSON. An error counts as one difference, so that a failed run never
/// reads as a clean one.
fn render_json(at: DateTime<Utc>, reports: &anyhow::Result<Vec<RouteReport>>) -> String {
    #[derive(Serialize)]
    struct Line<'a> {
        at: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        routes: Vec<RouteLine>,
        differences: usize,
        diffs: Vec<&'a Diff>,
    }
    #[derive(Serialize)]
    struct RouteLine {
        route: &'static str,
        aligned: Option<BlockNumber>,
        differences: usize,
    }

    let at = at.to_rfc3339_opts(SecondsFormat::Secs, true);
    let line = match reports {
        Ok(reports) => Line {
            at: at.clone(),
            error: None,
            routes: reports
                .iter()
                .map(|r| RouteLine {
                    route: r.route,
                    aligned: r.aligned,
                    differences: r.diffs.len(),
                })
                .collect(),
            differences: total(reports),
            diffs: reports.iter().flat_map(|r| &r.diffs).collect(),
        },
        Err(err) => Line {
            at: at.clone(),
            error: Some(format!("{err:#}")),
            routes: Vec::new(),
            differences: 1,
            diffs: Vec::new(),
        },
    };

    serde_json::to_string(&line).unwrap_or_else(|err| {
        serde_json::json!({
            "at": at,
            "error": format!("cannot write the report: {err}"),
            "differences": 1,
        })
        .to_string()
    })
}

#[cfg(test)]
#[path = "../../../store/tests/support/mod.rs"]
mod db;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::StatusCode;
    use axum::http::header::CONTENT_TYPE;
    use chrono::{TimeDelta, TimeZone};

    /// The time of block 12, the tip.
    fn tip() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
    }

    /// `(block, netuid, tao_reserve, alpha_reserve, alpha_out)` at a price of 1 TAO. Subnet 1's
    /// TAO reserve tells the three blocks apart.
    const ROWS: &[(i32, i32, i64, i64, i64)] = &[
        (10, 1, 100, 150, 50),
        (10, 2, 7, 5, 3),
        (11, 1, 101, 150, 50),
        (11, 2, 7, 5, 3),
        (12, 1, 102, 150, 50),
        (12, 2, 7, 5, 3),
    ];

    /// Our body of `/pools` at block 11.
    const BLOCK_11: &str = concat!(
        r#"[{"netuid":1,"total_tao":"101","total_alpha":"200","price":"1","price_change_1_day":"0","market_cap":"200","tao_volume_24_hr":"0"},"#,
        r#"{"netuid":2,"total_tao":"7","total_alpha":"8","price":"1","price_change_1_day":"0","market_cap":"8","tao_volume_24_hr":"0"}]"#,
    );

    async fn seeded() -> Store {
        let (store, _) = db::migrated().await;
        let mut tx = store.begin().await.unwrap();
        for &(block, netuid, tao, alpha, out) in ROWS {
            sqlx::query(
                "INSERT INTO subnet_price \
                     (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, \
                      lifetime_volume) \
                 VALUES ($1, $2, $3, 1000000000, $4, $5, $6, 0)",
            )
            .bind(tip() - TimeDelta::seconds(i64::from(12 - block) * 12))
            .bind(block)
            .bind(netuid)
            .bind(tao)
            .bind(alpha)
            .bind(out)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();

        store
    }

    /// A stand-in squid that answers `/pools` with `status` and `body`.
    async fn squid(status: StatusCode, body: String) -> Squid {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/pools",
            axum::routing::get(move || async move {
                (status, [(CONTENT_TYPE, "application/json")], body)
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Squid::new(Url::parse(&format!("http://{addr}/")).unwrap()).unwrap()
    }

    async fn diff_pools(store: &Store, squid: &Squid) -> RouteReport {
        let mut reports = diff(store, squid, &[Route::Pools]).await.unwrap();
        assert_eq!(reports.len(), 1);
        reports.remove(0)
    }

    #[tokio::test]
    async fn aligns_at_the_older_block_the_squid_serves() {
        let store = seeded().await;
        let squid = squid(StatusCode::OK, BLOCK_11.to_owned()).await;

        let report = diff_pools(&store, &squid).await;

        assert_eq!(report.aligned, Some(BlockNumber::new(11)));
        assert_eq!(report.diffs, []);
        assert_eq!(
            render_text(&[report]),
            "pools: aligned at block 11, 0 differences\n"
        );
    }

    #[tokio::test]
    async fn reports_the_one_field_that_differs() {
        let store = seeded().await;
        let body = BLOCK_11.replace(r#""market_cap":"8""#, r#""market_cap":8"#);
        let squid = squid(StatusCode::OK, body).await;

        let report = diff_pools(&store, &squid).await;

        assert_eq!(
            report.diffs,
            [Diff::Field {
                route: "pools",
                key: "netuid=2".to_owned(),
                field: "market_cap",
                ours: Value::from("8"),
                theirs: Value::from(8),
            }]
        );
        assert_eq!(
            render_text(&[report]),
            "pools: aligned at block 11, 1 difference\n  netuid=2 market_cap: ours \"8\", theirs 8\n"
        );
    }

    #[tokio::test]
    async fn totals_no_block_holds_are_unaligned() {
        let store = seeded().await;
        let body = BLOCK_11.replace(r#""total_tao":"101""#, r#""total_tao":"999""#);
        let squid = squid(StatusCode::OK, body).await;

        let report = diff_pools(&store, &squid).await;

        assert_eq!(
            report,
            RouteReport {
                route: "pools",
                aligned: None,
                diffs: vec![Diff::Unaligned { route: "pools" }],
            }
        );
        assert_eq!(
            render_text(&[report]),
            "pools: no aligned block, 1 difference\n  no block of our last 100 holds the squid's pools\n"
        );
    }

    #[tokio::test]
    async fn a_squid_error_is_a_status_difference() {
        let store = seeded().await;
        let squid = squid(StatusCode::INTERNAL_SERVER_ERROR, "{}".to_owned()).await;

        let report = diff_pools(&store, &squid).await;

        assert_eq!(
            report.diffs,
            [Diff::Status {
                route: "pools",
                key: String::new(),
                ours: Reply::Rows,
                theirs: Reply::Http(500),
            }]
        );
    }

    #[tokio::test]
    async fn a_body_that_is_not_an_array_is_a_status_difference() {
        let store = seeded().await;
        let squid = squid(StatusCode::OK, r#"{"pools":[]}"#.to_owned()).await;

        let report = diff_pools(&store, &squid).await;

        assert!(
            matches!(
                report.diffs.as_slice(),
                [Diff::Status {
                    theirs: Reply::Failed(_),
                    ..
                }]
            ),
            "{:?}",
            report.diffs
        );
    }

    #[tokio::test]
    async fn no_output_names_the_squid_url() {
        let store = seeded().await;
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let squid = Squid::new(Url::parse(&format!("http://{closed}/")).unwrap()).unwrap();

        let reports = diff(&store, &squid, &[Route::Pools]).await;
        let text = render_text(reports.as_deref().unwrap());
        let json = render_json(tip(), &reports);

        assert!(
            matches!(
                reports.as_deref().unwrap()[0].diffs.as_slice(),
                [Diff::Status {
                    theirs: Reply::Failed(_),
                    ..
                }]
            ),
            "{text}"
        );
        for output in [&text, &json] {
            assert!(!output.contains("127.0.0.1"), "{output}");
            assert!(!output.contains(&closed.port().to_string()), "{output}");
        }
    }

    #[test]
    fn renders_a_clean_run_as_one_json_line() {
        let reports = Ok(vec![RouteReport {
            route: "pools",
            aligned: Some(BlockNumber::new(11)),
            diffs: Vec::new(),
        }]);

        assert_eq!(
            render_json(tip(), &reports),
            r#"{"at":"2025-11-12T16:00:00Z","routes":[{"route":"pools","aligned":11,"differences":0}],"differences":0,"diffs":[]}"#
        );
    }

    #[test]
    fn renders_each_kind_of_difference_in_json() {
        let reports = Ok(vec![RouteReport {
            route: "pools",
            aligned: None,
            diffs: vec![
                Diff::Status {
                    route: "pools",
                    key: String::new(),
                    ours: Reply::Rows,
                    theirs: Reply::Http(500),
                },
                Diff::Unaligned { route: "pools" },
            ],
        }]);

        assert_eq!(
            render_json(tip(), &reports),
            concat!(
                r#"{"at":"2025-11-12T16:00:00Z","routes":[{"route":"pools","aligned":null,"differences":2}],"differences":2,"#,
                r#""diffs":[{"kind":"status","route":"pools","key":"","ours":"rows","theirs":{"http":500}},"#,
                r#"{"kind":"unaligned","route":"pools"}]}"#,
            )
        );
    }

    #[test]
    fn a_failed_run_counts_as_a_difference_in_json() {
        let reports = Err(anyhow::anyhow!("database error"));

        assert_eq!(
            render_json(tip(), &reports),
            r#"{"at":"2025-11-12T16:00:00Z","error":"database error","routes":[],"differences":1,"diffs":[]}"#
        );
    }
}
