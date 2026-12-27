use jiff::Timestamp;
use std::collections::BTreeMap;
use std::fmt::{Display, Write as _};

use crate::models::{Status, StatusManager, StatusPageData, ToEESSILabel};
use status_domain::derived::DerivedMetrics;

/// Render samples as they arrive, grouped by metric in deterministic name order.
struct MetricsBuilder<'a> {
    timestamp_ms: i64,
    gauges: BTreeMap<&'a str, String>,
}

impl<'a> MetricsBuilder<'a> {
    #[must_use]
    fn new(timestamp_ms: i64) -> Self {
        Self {
            timestamp_ms,
            gauges: BTreeMap::new(),
        }
    }

    fn add_gauge(
        &mut self,
        name: &'a str,
        help: &str,
        value: impl Display,
        labels: &[(&str, &str)],
    ) -> &mut Self {
        let out = self.gauges.entry(name).or_insert_with(|| {
            let mut header = format!("# HELP {name} ");
            push_escaped(&mut header, help, false);
            let _ = writeln!(header, "\n# TYPE {name} gauge");
            header
        });

        out.push_str(name);
        if !labels.is_empty() {
            out.push('{');
            for (i, (key, text)) in labels.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{key}=\"");
                push_escaped(out, text, true);
                out.push('"');
            }
            out.push('}');
        }
        // Preserve all digits of u64 revisions in the exposition text.
        out.push(' ');
        out.push_str(match value.to_string().as_str() {
            "inf" => "+Inf",
            "-inf" => "-Inf",
            value => value,
        });
        let _ = writeln!(out, " {}", self.timestamp_ms);
        self
    }

    #[must_use]
    fn build(self) -> String {
        self.gauges.into_values().collect()
    }
}

fn push_escaped(out: &mut String, text: &str, quoted: bool) {
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '"' if quoted => out.push_str(r#"\""#),
            _ => out.push(ch),
        }
    }
}

/// Emit one timestamped gauge per observation in deterministic family order.
#[must_use]
pub fn generate_prometheus_metrics(
    status_page_data: &StatusPageData,
    status_manager: &StatusManager,
    timestamp: &Timestamp,
    derived: Option<&DerivedMetrics>,
) -> String {
    let mut b = MetricsBuilder::new(timestamp.as_millisecond());
    for (category, name, help, status) in [
        (
            "overall",
            "eessi_status",
            "EESSI status",
            status_page_data.eessi_status.status,
        ),
        (
            "stratum0",
            "stratum0_status",
            "Stratum0 status",
            status_page_data.stratum0.status,
        ),
        (
            "stratum1",
            "stratum1_status",
            "Stratum1 status",
            status_page_data.stratum1.status,
        ),
        (
            "syncservers",
            "syncservers_status",
            "SyncServers status",
            status_page_data.syncservers.status,
        ),
        (
            "repositories",
            "repositories_status",
            "Repositories status",
            status_page_data.repositories_status.status,
        ),
    ] {
        let level = match status {
            Status::OK => 0,
            Status::DEGRADED => 1,
            Status::WARNING => 2,
            Status::FAILED => 3,
            Status::MAINTENANCE => 9,
        };
        b.add_gauge(name, help, level, &[]);
        b.add_gauge(
            "status_overview",
            "Status overview",
            level,
            &[("category", category)],
        );
    }

    for server in &status_manager.servers {
        for failure in &server.failed_repositories {
            b.add_gauge(
                "repo_scrape_failed",
                "Repository collection failed",
                1,
                &[
                    ("type", server.server_type.to_label()),
                    ("server", server.hostname.to_str()),
                    ("repository", failure.name()),
                ],
            );
        }
        for repo in &server.repositories {
            let labels = [
                ("type", server.server_type.to_label()),
                ("server", server.hostname.to_str()),
                ("repository", repo.name.as_str()),
            ];
            if let Some(published) = repo.manifest.timestamp() {
                b.add_gauge("repo_timestamp", "Repository timestamp", published, &labels);
            }
            b.add_gauge(
                "repo_revision",
                "Repository revision",
                repo.revision,
                &labels,
            )
            .add_gauge("repo_ttl", "Repository TTL", repo.manifest.ttl(), &labels)
            .add_gauge(
                "repo_catalogue_size",
                "Repository catalogue size",
                repo.manifest.catalogue_bytes(),
                &labels,
            );
        }
    }
    if let Some(metrics) = derived {
        add_history(&mut b, metrics);
    }
    b.build()
}

fn add_history(b: &mut MetricsBuilder, metrics: &DerivedMetrics) {
    for (server, data) in &metrics.servers {
        let labels = [
            ("type", data.server_type.as_str()),
            ("server", server.as_str()),
        ];
        let uptime = &data.uptime;
        b.add_gauge(
            "server_uptime_pct_30d",
            "Server uptime percentage over observed samples in 30 days",
            uptime.pct_30d,
            &labels,
        )
        .add_gauge(
            "server_uptime_pct_90d",
            "Server uptime percentage over observed samples in 90 days",
            uptime.pct_90d,
            &labels,
        )
        .add_gauge(
            "server_longest_outage_seconds_90d",
            "Server longest outage seconds in 90 days",
            uptime.longest_outage_seconds_90d,
            &labels,
        );
        if let Some(mttr) = uptime.mttr_seconds_90d {
            b.add_gauge(
                "server_mttr_seconds_90d",
                "Server mean time to recovery seconds in 90 days",
                mttr,
                &labels,
            );
        }
    }
    for (repo, data) in &metrics.repositories {
        let labels = [("repository", repo.as_str())];
        for (name, help, lag) in [
            (
                "repo_sync_lag_seconds_p50_30d",
                "Repository sync lag p50 seconds in 30 days",
                data.sync_lag_p50_30d,
            ),
            (
                "repo_sync_lag_seconds_p95_30d",
                "Repository sync lag p95 seconds in 30 days",
                data.sync_lag_p95_30d,
            ),
            (
                "repo_sync_lag_seconds_max_30d",
                "Repository sync lag max seconds in 30 days",
                data.sync_lag_max_30d,
            ),
        ] {
            if let Some(seconds) = lag {
                b.add_gauge(name, help, seconds, &labels);
            }
        }
        if let Some(rate) = data.revisions_per_week_30d {
            b.add_gauge(
                "repo_revisions_per_week_30d",
                "Repository revisions per week in 30 days",
                rate,
                &labels,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gauges_group_samples_and_escape_help_and_labels() {
        let mut metrics = MetricsBuilder::new(123);
        let help = "First\\second\n\"quoted\"";
        metrics
            .add_gauge("z", "Last", f64::NAN, &[])
            .add_gauge(
                "a",
                help,
                0.25,
                &[("server", "a\\b\"c\nd"), ("repo", "example.org")],
            )
            .add_gauge("z", "Last", f64::INFINITY, &[])
            .add_gauge("z", "Last", u64::MAX, &[])
            .add_gauge("a", help, f64::NEG_INFINITY, &[]);
        assert_eq!(
            metrics.build(),
            r#"# HELP a First\\second\n"quoted"
# TYPE a gauge
a{server="a\\b\"c\nd",repo="example.org"} 0.25 123
a -Inf 123
# HELP z Last
# TYPE z gauge
z NaN 123
z +Inf 123
z 18446744073709551615 123
"#
        );
    }
}
