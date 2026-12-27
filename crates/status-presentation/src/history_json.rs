use crate::models::HistoryJson;
use jiff::Timestamp;
use status_domain::derived::DerivedMetrics;

pub fn build_history_json(
    derived: &DerivedMetrics,
    now: Timestamp,
    bucket_window_days: u32,
) -> HistoryJson<'_> {
    HistoryJson {
        v: 1,
        generated_at: now.as_second(),
        bucket_window_days,
        servers: &derived.servers,
        repositories: &derived.repositories,
    }
}

/// The built-in page uses only bars and two uptime fields. Omit the generation
/// timestamp so an unchanged summary keeps its ETag across publications.
pub(super) fn summary(derived: &DerivedMetrics) -> serde_json::Result<Vec<u8>> {
    use serde::Serialize;
    use status_domain::models::HistoryBar;
    use std::collections::BTreeMap;

    #[derive(Serialize)]
    struct Summary<'a> {
        v: u8,
        servers: BTreeMap<&'a str, Server<'a>>,
    }
    #[derive(Serialize)]
    struct Server<'a> {
        uptime: Uptime,
        bars: &'a [HistoryBar],
    }
    #[derive(Serialize)]
    struct Uptime {
        pct_90d: f64,
        observed_samples_90d: usize,
    }
    let servers = derived
        .servers
        .iter()
        .map(|(host, server)| {
            (
                host.as_str(),
                Server {
                    uptime: Uptime {
                        pct_90d: server.uptime.pct_90d,
                        observed_samples_90d: server.uptime.observed_samples_90d,
                    },
                    bars: &server.bars,
                },
            )
        })
        .collect();
    serde_json::to_vec(&Summary { v: 1, servers })
}
