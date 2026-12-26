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
