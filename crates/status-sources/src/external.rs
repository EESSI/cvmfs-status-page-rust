use cvmfs_server_scraper::ServerEndpoint;
use jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp};
use log::{info, warn};
use reqwest::{redirect, Client, StatusCode, Url};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::time::Duration;

use status_application::config::{ExternalMetricsConfig, GrafanaMetricsConfig};
use status_application::ExternalSnapshot;
use status_domain::models::DiskUsagePoint;

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(thiserror::Error, Debug)]
pub enum ExternalError {
    #[error("invalid external_metrics configuration: {0}")]
    Config(&'static str),
    #[error("missing Grafana token in configured environment variable")]
    MissingToken,
    #[error("Grafana HTTP status {0}")]
    Http(StatusCode),
    #[error("Grafana timeout after {0}s")]
    Timeout(u64),
    #[error("Grafana response exceeds {MAX_BODY_BYTES} bytes")]
    TooLarge,
    #[error("malformed Grafana response at line {line}, column {column}")]
    Decode { line: usize, column: usize },
    #[error("Prometheus query failed")]
    Query,
    #[error("Grafana request or response read failed")]
    Request,
}

impl ExternalError {
    // Neither the request URL (including PromQL) nor response text belongs in logs.
    fn transport(err: &reqwest::Error, timeout_seconds: u64) -> Self {
        if err.is_timeout() {
            Self::Timeout(timeout_seconds)
        } else {
            Self::Request
        }
    }

    fn retryable(&self) -> bool {
        match self {
            Self::Timeout(_) | Self::Request => true,
            Self::Http(status) => status.is_server_error(),
            _ => false,
        }
    }
}

/// Validate the external source before opening files or looking up credentials.
///
/// # Errors
/// Returns a configuration error for an unsafe origin, ambiguous proxy path,
/// invalid datasource UID, token variable, timeout, range or query settings.
pub fn validate(src: &ExternalMetricsConfig) -> Result<(), ExternalError> {
    let ExternalMetricsConfig::Grafana(cfg) = src;
    endpoint(cfg).map(drop)
}

fn endpoint(cfg: &GrafanaMetricsConfig) -> Result<Url, ExternalError> {
    use ExternalError::Config;

    let disk = &cfg.stratum1_disk_usage;
    if !(1..=86_400).contains(&cfg.timeout_seconds) {
        return Err(Config("timeout_seconds must be between 1 and 86400"));
    }
    if !(1..=5_200).contains(&disk.range_weeks) {
        return Err(Config(
            "stratum1_disk_usage.range_weeks must be between 1 and 5200",
        ));
    }
    if disk.query.trim().is_empty() {
        return Err(Config("stratum1_disk_usage.query cannot be empty"));
    }
    if !valid_step(&disk.step) {
        return Err(Config("stratum1_disk_usage.step must be a Prometheus duration or seconds, at least one second"));
    }
    if cfg.token_env.is_empty()
        || cfg.token_env.as_bytes()[0].is_ascii_digit()
        || !cfg
            .token_env
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Config(
            "token_env must be a portable environment variable name",
        ));
    }
    if !(1..=40).contains(&cfg.datasource_uid.len())
        || !cfg
            .datasource_uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Config(
            "datasource_uid must contain 1 to 40 ASCII letters, digits, hyphens or underscores",
        ));
    }

    grafana_url(&cfg.url, &cfg.datasource_uid)
}

// Validate the original origin before URL parsing can normalize credentials,
// backslashes or an ambiguous host. Allow a reverse proxy's mount path.
fn grafana_url(base: &str, uid: &str) -> Result<Url, ExternalError> {
    const INVALID_URL: ExternalError = ExternalError::Config("url must be an HTTPS origin with an optional path prefix and no credentials, query or fragment");
    let (scheme, rest) = base.split_once("://").ok_or(INVALID_URL)?;
    let mut parts = rest.strip_suffix('/').unwrap_or(rest).split('/');
    let authority = parts.next().unwrap_or_default();
    let origin: ServerEndpoint = format!("{scheme}://{authority}")
        .parse()
        .map_err(|_| INVALID_URL)?;
    let mut url = origin.as_url().clone();
    if url.scheme() != "https" && !local_http(&url) {
        return Err(INVALID_URL);
    }
    {
        let mut path = url.path_segments_mut().map_err(|()| INVALID_URL)?;
        path.clear();
        for segment in parts {
            if matches!(segment, "" | "." | "..")
                || !segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
            {
                return Err(INVALID_URL);
            }
            path.push(segment);
        }
        path.extend([
            "api",
            "datasources",
            "proxy",
            "uid",
            uid,
            "api",
            "v1",
            "query_range",
        ]);
    }
    Ok(url)
}

fn valid_step(step: &str) -> bool {
    if let Ok(seconds) = step.parse::<f64>() {
        return seconds.is_finite() && seconds >= 1.0;
    }
    step.bytes()
        .all(|b| b.is_ascii_digit() || b"ywdhms".contains(&b))
        && step.parse::<Span>().is_ok_and(|span| {
            span.get_years() > 0
                || span
                    .to_duration(SpanRelativeTo::days_are_24_hours())
                    .is_ok_and(|d| d.as_secs() >= 1)
        })
}

// Plain HTTP is only for unauthenticated local fixtures. Never resolve a
// hostname for this exception, consult proxy settings or forward credentials.
fn local_http(url: &Url) -> bool {
    url.scheme() == "http"
        && url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        })
}

fn client_builder(timeout_seconds: u64, url: &Url) -> reqwest::ClientBuilder {
    let builder = Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(timeout_seconds));
    if local_http(url) {
        builder.no_proxy()
    } else {
        builder.https_only(true)
    }
}

fn request(
    client: &Client,
    url: &Url,
    token: Option<&str>,
) -> Result<reqwest::RequestBuilder, ExternalError> {
    let get = client.get(url.clone());
    if local_http(url) {
        return Ok(get);
    }
    if url.scheme() != "https" {
        return Err(ExternalError::Config("Grafana credentials require HTTPS"));
    }
    let token = token
        .filter(|s| !s.trim().is_empty())
        .ok_or(ExternalError::MissingToken)?;
    Ok(get.bearer_auth(token))
}

pub async fn fetch(src: &ExternalMetricsConfig) -> Result<ExternalSnapshot, ExternalError> {
    let ExternalMetricsConfig::Grafana(cfg) = src;
    let mut url = endpoint(cfg)?;
    let token = if local_http(&url) {
        None
    } else {
        std::env::var(&cfg.token_env).ok()
    };
    let client = client_builder(cfg.timeout_seconds, &url)
        .build()
        .map_err(|_| ExternalError::Request)?;
    let disk = &cfg.stratum1_disk_usage;
    let fetched_at = Timestamp::now();
    let window = disk.sample_window(fetched_at);
    url.query_pairs_mut()
        .append_pair("query", &build_query(&disk.query, &disk.instance_regex))
        .append_pair("start", &window.start().to_string())
        .append_pair("end", &window.end().to_string())
        .append_pair("step", &disk.step);

    let mut retries = 0;
    loop {
        match query_range(
            &client,
            &url,
            token.as_deref(),
            &window,
            cfg.timeout_seconds,
        )
        .await
        {
            Ok(series) => {
                if series.is_empty() {
                    warn!("Grafana returned no usable disk samples in the requested interval");
                } else {
                    info!("Grafana returned {} disk samples", series.len());
                }
                return Ok(ExternalSnapshot {
                    source: "grafana".to_owned(),
                    fetched_at,
                    stratum1_disk_usage: series,
                });
            }
            Err(err) if retries < 2 && err.retryable() => {
                retries += 1;
                tokio::time::sleep(Duration::from_millis(250 * retries)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn query_range(
    client: &Client,
    url: &Url,
    token: Option<&str>,
    window: &RangeInclusive<i64>,
    timeout_seconds: u64,
) -> Result<Vec<DiskUsagePoint>, ExternalError> {
    let transport = |err| ExternalError::transport(&err, timeout_seconds);
    let mut response = request(client, url, token)?
        .send()
        .await
        .map_err(transport)?;
    if !response.status().is_success() {
        // Never buffer an error body or include untrusted error text in diagnostics.
        return Err(ExternalError::Http(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BODY_BYTES as u64)
    {
        return Err(ExternalError::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(ExternalError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    parse_series(&body, window)
}

fn build_query(template: &str, instance_regex: &str) -> String {
    template.replace(
        "{instance_regex}",
        &escape_promql_string_literal(instance_regex),
    )
}

fn escape_promql_string_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            _ => escaped.push(c),
        }
    }
    escaped
}

#[derive(Deserialize)]
struct PrometheusResponse {
    status: String,
    data: Option<PrometheusData>,
}

#[derive(Deserialize)]
struct PrometheusData {
    result: Vec<PrometheusSeries>,
}

#[derive(Deserialize)]
struct PrometheusSeries {
    values: Vec<(f64, SampleValue)>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SampleValue {
    Text(String),
    Number(f64),
}

fn parse_series(
    body: &[u8],
    window: &RangeInclusive<i64>,
) -> Result<Vec<DiskUsagePoint>, ExternalError> {
    let parsed: PrometheusResponse =
        serde_json::from_slice(body).map_err(|err| ExternalError::Decode {
            line: err.line(),
            column: err.column(),
        })?;
    let data = parsed
        .data
        .filter(|_| parsed.status == "success")
        .ok_or(ExternalError::Query)?;
    let mut by_ts = BTreeMap::<i64, f64>::new();
    for result in data.result {
        for (ts, value) in result.values {
            let Ok(ts) = SignedDuration::try_from_secs_f64(ts) else {
                continue;
            };
            let t = ts.as_secs();
            if !window.contains(&t) {
                continue;
            }
            let bytes = match value {
                SampleValue::Text(s) => s.parse::<f64>().ok(),
                SampleValue::Number(n) => Some(n),
            };
            if let Some(bytes) = bytes.filter(|n| n.is_finite() && *n >= 0.0) {
                *by_ts.entry(t).or_default() += bytes;
            }
        }
    }
    Ok(by_ts
        .into_iter()
        .filter_map(|(t, bytes)| {
            let rounded = bytes.round();
            // Each summand is nonnegative. Reject overflow instead of saturating.
            if rounded >= 2_f64.powi(64) {
                return None;
            }
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "rounded sums of nonnegative finite samples are checked against 2^64"
            )]
            let bytes = rounded as u64;
            Some(DiskUsagePoint { t, bytes })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    fn grafana() -> GrafanaMetricsConfig {
        serde_json::from_str(
            r#"{
            "url":"https://grafana.example.org:8443/monitoring/",
            "datasource_uid":"prom-01_main",
            "token_env":"GRAFANA_TOKEN_FOR_TESTS",
            "stratum1_disk_usage":{"query":"metric","instance_regex":".*"}
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn validates_origin_uid_and_optional_reverse_proxy_path() {
        let mut cfg = grafana();
        assert_eq!(endpoint(&cfg).unwrap().as_str(),
            "https://grafana.example.org:8443/monitoring/api/datasources/proxy/uid/prom-01_main/api/v1/query_range");
        for url in [
            "http://example.org",
            "http://localhost:3000",
            "http://127.1",
            "http://0.0.0.0",
            "http://[2001:db8::1]",
            "https:///example.org",
            "https://user:pw@example.org",
            "https://@example.org",
            "https://example.org?x",
            "https://example.org#fragment",
            "https://example.org/../other",
            "https://example.org/test%2fpath",
            "https://example.org\\@other",
            "https://host\nname.example.org",
        ] {
            cfg.url = url.into();
            assert!(endpoint(&cfg).is_err(), "{url}");
        }
        cfg.url = "https://example.org".into();
        for uid in ["", "..", "bad/item", "url?", "%2f", "a.b", &"a".repeat(41)] {
            cfg.datasource_uid = uid.into();
            assert!(endpoint(&cfg).is_err(), "{uid}");
        }
    }

    #[test]
    fn rejects_unsafe_settings_during_preflight() {
        let mut cfg = grafana();
        for n in [0, 86_401, u64::MAX] {
            cfg.timeout_seconds = n;
            assert!(endpoint(&cfg).is_err());
        }
        cfg.timeout_seconds = 86_400;
        for n in [0, 5_201, u32::MAX] {
            cfg.stratum1_disk_usage.range_weeks = n;
            assert!(endpoint(&cfg).is_err());
        }
        cfg.stratum1_disk_usage.range_weeks = 5_200;
        assert!(endpoint(&cfg).is_ok());
        for name in ["", "a=b", "1var", "a\0b"] {
            cfg.token_env = name.to_owned();
            assert!(endpoint(&cfg).is_err());
        }
        for step in ["", "0", "-1", "0w", "500ms", "NaN", "inf", "weeks"] {
            assert!(!valid_step(step), "{step}");
        }
        for step in ["1w", "1h30m", "5.5", "1000ms"] {
            assert!(valid_step(step), "{step}");
        }
    }

    #[tokio::test]
    async fn remote_http_is_rejected_before_lookup_and_by_the_transport() {
        let mut cfg = grafana();
        cfg.url = "http://example.invalid".into();
        let source = ExternalMetricsConfig::Grafana(cfg);
        assert!(validate(&source).is_err());
        assert!(matches!(
            fetch(&source).await,
            Err(ExternalError::Config(_))
        ));
        let client = client_builder(1, &endpoint(&grafana()).unwrap())
            .no_proxy()
            .build()
            .unwrap();
        let err = client.get("http://127.0.0.1").send().await.unwrap_err();
        assert!(err.is_builder());
    }

    #[test]
    fn bearer_auth_is_only_attached_to_https_requests() {
        let secure = endpoint(&grafana()).unwrap();
        let client = client_builder(1, &secure).build().unwrap();
        let remote = Url::parse("http://example.org").unwrap();
        assert!(request(&client, &remote, Some("dummy")).is_err());
        assert!(matches!(
            request(&client, &secure, None),
            Err(ExternalError::MissingToken)
        ));
        let get = request(&client, &secure, Some("dummy"))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            get.headers()[reqwest::header::AUTHORIZATION],
            "Bearer dummy"
        );
        for base in ["http://127.0.0.1:3000", "http://[::1]:3000"] {
            let url = grafana_url(base, "test").unwrap();
            let get = request(&client, &url, Some("dummy"))
                .unwrap()
                .build()
                .unwrap();
            assert!(!get.headers().contains_key(reqwest::header::AUTHORIZATION));
        }
    }

    #[test]
    fn escapes_regex_for_promql_string_literal() {
        let template = r#"metric{instance=~"{instance_regex}",mountpoint="/srv/cvmfs"}"#;
        let query = build_query(template, r"stratum1-.*\.eessi\.io");
        assert_eq!(
            query,
            r#"metric{instance=~"stratum1-.*\\.eessi\\.io",mountpoint="/srv/cvmfs"}"#
        );
        assert_eq!(
            escape_promql_string_literal("host\\name\"x\n"),
            "host\\\\name\\\"x\\n"
        );
    }

    #[test]
    fn aggregation_filters_out_of_window_and_invalid_values_without_saturation() {
        let body = br#"{"status":"success","data":{"result":[
            {"values":[[9,"100"],[10.5,"2"],[11,5],[12,"-4"],[13,"NaN"],[14,"+Inf"],[15,"1e80"],[21,"7"]]},
            {"values":[[10,"3"],[20,"8.7"]]}
        ]}}"#;
        assert_eq!(
            parse_series(body, &(10..=20)).unwrap(),
            [
                DiskUsagePoint { t: 10, bytes: 5 },
                DiskUsagePoint { t: 11, bytes: 5 },
                DiskUsagePoint { t: 20, bytes: 9 }
            ]
        );
        for body in [
            r#"{"status":"error","error":"secret"}"#,
            r#"{"status":"success","data":{"result":"secret"}}"#,
        ] {
            let err = parse_series(body.as_bytes(), &(10..=20)).unwrap_err();
            assert!(!err.to_string().contains("secret"));
            assert!(!err.retryable());
        }
    }

    // Exercise malformed framing that a normal HTTP server rejects.
    async fn mock_response(
        response: String,
        delay_close: Duration,
    ) -> Result<Vec<DiskUsagePoint>, ExternalError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url: Url = format!("http://{}/?query=private", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let headers = BufReader::new(&socket)
                .lines()
                .map(Result::unwrap)
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>();
            assert!(!headers
                .iter()
                .any(|s| s.to_ascii_lowercase().starts_with("authorization:")));
            socket.write_all(response.as_bytes()).unwrap();
            thread::sleep(delay_close);
        });
        let timeout = if delay_close.is_zero() { 5 } else { 1 };
        let client = client_builder(timeout, &url).build().unwrap();
        let result = query_range(&client, &url, Some("dummy"), &(0..=42), timeout).await;
        server.join().unwrap();
        if let Err(err) = &result {
            assert!(!err.to_string().contains("private"));
            assert!(!err.to_string().contains("dummy"));
        }
        result
    }

    #[tokio::test]
    async fn rejects_redirects_and_discards_http_error_bodies() {
        for code in [302, 403, 503] {
            let response = format!("HTTP/1.1 {code} Test\r\nLocation: /redirect\r\nContent-Length: 13\r\n\r\nprivate dummy");
            let err = mock_response(response, Duration::ZERO).await.unwrap_err();
            assert!(matches!(err, ExternalError::Http(status) if status == code));
            assert_eq!(err.retryable(), code == 503);
        }
    }

    #[tokio::test]
    async fn caps_advertised_and_chunked_response_sizes() {
        let valid = r#"{"status":"success","data":{"result":[{"values":[[42,"123"]]}]}}"#;
        let at_limit = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {MAX_BODY_BYTES}\r\n\r\n{valid}{}",
            " ".repeat(MAX_BODY_BYTES - valid.len())
        );
        let points = mock_response(at_limit, Duration::ZERO).await.unwrap();
        assert_eq!(points, [DiskUsagePoint { t: 42, bytes: 123 }]);
        let too_large = MAX_BODY_BYTES + 1;
        let advertised = format!("HTTP/1.1 200 OK\r\nContent-Length: {too_large}\r\n\r\n");
        let chunked = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{MAX_BODY_BYTES:x}\r\n{}\r\n1\r\nx\r\n0\r\n\r\n", " ".repeat(MAX_BODY_BYTES));
        for response in [advertised, chunked] {
            let err = mock_response(response, Duration::ZERO).await.unwrap_err();
            assert!(matches!(err, ExternalError::TooLarge));
            assert!(!err.retryable());
        }
    }

    #[tokio::test]
    async fn interrupted_or_timed_out_body_remains_retryable() {
        let response = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{";
        let err = mock_response(response.into(), Duration::ZERO)
            .await
            .unwrap_err();
        assert!(matches!(err, ExternalError::Request));
        assert!(err.retryable());
        let err = mock_response(response.into(), Duration::from_millis(1200))
            .await
            .unwrap_err();
        assert!(matches!(err, ExternalError::Timeout(1)));
        assert!(err.retryable());
    }
}
