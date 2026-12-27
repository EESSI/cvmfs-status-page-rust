//! Embedding example: caller-supplied JSON, optional rules, optional alert delivery.
use anyhow::{Context, Result};
use clap::Parser;
use serde::Deserialize;
use status_alert_webhook::{Format, Webhook};
use status_alerting::{AlertSink, Alerting, Policy, Route};
use status_evaluation::{Rule, RuleSet};
use status_framework::{deliver, Engine};
use status_model::{Component, Fact, Facts, Health, Id, StatusDocument, Timestamp};
use status_publication::digest;
use status_theme::Theme;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Parser)]
struct Args {
    #[arg(
        long,
        required_unless_present = "drain_only",
        conflicts_with = "drain_only"
    )]
    input: Option<PathBuf>,
    /// Deliver due alerts from the existing checkpoint without publishing a document.
    #[arg(long, requires_all = ["deliver_alerts", "alerts"])]
    drain_only: bool,
    #[arg(long)]
    rules: Option<PathBuf>,
    #[arg(long)]
    alerts: Option<PathBuf>,
    #[arg(long)]
    template: Option<PathBuf>,
    #[arg(long, default_value = "feed-state")]
    state_directory: PathBuf,
    #[arg(long, default_value = "feed-public")]
    output_directory: PathBuf,
    /// Explicitly send configured alerts; otherwise only persist pending intents.
    #[arg(long)]
    deliver_alerts: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    title: String,
    components: Vec<InputComponent>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputComponent {
    id: Id,
    label: String,
    #[serde(default)]
    group: String,
    #[serde(default)]
    message: String,
    observed_at: Option<Timestamp>,
    health: Option<Health>,
    facts: Option<BTreeMap<Id, Fact>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    fallback: Health,
    conditions: Vec<Condition>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    when: String,
    health: Health,
    message: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alerts {
    namespace: Id,
    destinations: Vec<Destination>,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Slack,
    Mattermost,
    Json,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    id: Id,
    kind: Kind,
    endpoint_env: String,
    trigger: Vec<Health>,
    firing_grace_seconds: u64,
    recovery_grace_seconds: u64,
    repeat_seconds: Option<u64>,
    #[serde(default = "timeout")]
    timeout_seconds: u64,
    #[serde(default = "retry")]
    retry_seconds: u64,
    #[serde(default = "attempts")]
    max_attempts: u32,
}
fn timeout() -> u64 {
    10
}
fn retry() -> u64 {
    30
}
fn attempts() -> u32 {
    5
}
fn read(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut data)?;
    anyhow::ensure!(data.len() <= 1024 * 1024, "input exceeds one MiB");
    Ok(data)
}
fn now() -> Result<Timestamp> {
    Ok(Timestamp::new(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?)
}
fn main() -> Result<()> {
    let args = Args::parse();
    let rule_bytes = args.rules.as_deref().map(read).transpose()?;
    let rules = rule_bytes
        .as_deref()
        .map(|bytes| -> Result<RuleSet> {
            let raw: Rules = serde_json::from_slice(bytes)?;
            let rules = raw
                .conditions
                .into_iter()
                .map(|c| Rule::new(c.when, c.health, c.message))
                .collect::<std::result::Result<_, _>>()?;
            Ok(RuleSet::compile(rules, raw.fallback)?)
        })
        .transpose()?;
    let mut routes = vec![];
    let mut sinks = BTreeMap::new();
    let mut namespace = Id::new("status-feed")?;
    if let Some(path) = args.alerts.as_deref() {
        let alerts: Alerts = serde_json::from_slice(&read(path)?)?;
        namespace = alerts.namespace;
        for destination in alerts.destinations {
            let mut policy = Policy::new(
                destination.firing_grace_seconds,
                destination.recovery_grace_seconds,
            )?
            .with_delivery(
                destination.timeout_seconds,
                destination.retry_seconds,
                destination.max_attempts,
            )?;
            if let Some(seconds) = destination.repeat_seconds {
                policy = policy.with_repeat(seconds)?;
            }
            routes.push(Route::new(
                destination.id.clone(),
                policy,
                destination.trigger,
            )?);
            if args.deliver_alerts {
                let endpoint = std::env::var(&destination.endpoint_env)
                    .context("missing webhook environment variable")?;
                let format = match destination.kind {
                    Kind::Slack => Format::Slack,
                    Kind::Mattermost => Format::Mattermost,
                    Kind::Json => Format::Json,
                };
                sinks.insert(destination.id, Webhook::new(&endpoint, format)?);
            }
        }
    }
    let template = args.template.as_deref().map(read).transpose()?;
    let template = template.as_deref().map(std::str::from_utf8).transpose()?;
    let theme = Theme::new(template)?;
    let identity = digest(rule_bytes.as_deref().unwrap_or(b"pre-evaluated-v1"));
    let document = if let Some(path) = args.input.as_deref() {
        let input: Input = serde_json::from_slice(&read(path)?)?;
        let document = build_document(input, rules.as_ref())?;
        fs::create_dir_all(&args.output_directory)?;
        fs::create_dir_all(&args.state_directory)?;
        let output_directory = args.output_directory.canonicalize()?;
        let state_directory = args.state_directory.canonicalize()?;
        anyhow::ensure!(
            !output_directory.starts_with(&state_directory)
                && !state_directory.starts_with(&output_directory),
            "state and public output directories must be separate and must not contain each other"
        );
        Some(document)
    } else {
        anyhow::ensure!(
            args.state_directory.is_dir(),
            "draining requires an existing state directory"
        );
        None
    };
    let mut engine = Engine::open(
        &identity,
        status_framework_fs::open(&args.state_directory)?,
        theme,
        Alerting::new(namespace, routes)?,
    )?;
    if let Some(document) = document {
        engine.update(document)?;
        let bundle = engine
            .site()
            .current()
            .context("no committed publication")?;
        export(&bundle, &args.output_directory)?;
        println!(
            "Published {} components",
            engine
                .document()
                .context("missing document")?
                .components()
                .len()
        );
    } else {
        anyhow::ensure!(
            engine.document().is_some(),
            "no committed document to drain"
        );
    }
    if args.deliver_alerts {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        // Bound a drain by the initial backlog. Never wait for a retry or
        // spin on a route with an active lease. Normal updates send one batch.
        let mut remaining = engine.alert_state().pending_count();
        while remaining > 0 {
            let count = runtime.block_on(deliver_batch(&mut engine, &sinks, remaining.min(32)))?;
            if count == 0 || !args.drain_only {
                break;
            }
            remaining -= count;
        }
    }
    println!(
        "{} pending alerts ({} dead letters)",
        engine.alert_state().pending_count(),
        engine.alert_state().dead_letters().count()
    );
    Ok(())
}

fn build_document(input: Input, rules: Option<&RuleSet>) -> Result<StatusDocument> {
    let at = now()?;
    let components = input
        .components
        .into_iter()
        .map(|raw| -> Result<Component> {
            let (health, message) = match (raw.health, raw.facts) {
                (Some(health), None) => (health, raw.message),
                (None, Some(facts)) => {
                    let decision = rules
                        .context("facts require --rules")?
                        .evaluate(&Facts::new(facts)?)?;
                    (decision.health(), decision.message().to_owned())
                }
                _ => anyhow::bail!("each component requires exactly one of health or facts"),
            };
            Ok(
                Component::new(raw.id, raw.label, health, raw.observed_at.unwrap_or(at))?
                    .with_group(raw.group)?
                    .with_message(message)?,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(StatusDocument::new(input.title, at, components)?)
}

fn export(bundle: &status_publication::PublicBundle, output_directory: &Path) -> Result<()> {
    for (path, artifact) in bundle.artifacts() {
        let destination = output_directory.join(path.as_str());
        let parent = destination.parent().context("output has no parent")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(artifact.body())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        file.persist(destination)?;
    }
    Ok(())
}

async fn deliver_batch(
    engine: &mut Engine<Theme>,
    sinks: &BTreeMap<Id, impl AlertSink>,
    limit: usize,
) -> Result<usize> {
    let deliveries = engine.claim_deliveries(now()?, limit)?;
    if deliveries.is_empty() {
        return Ok(0);
    }
    let jobs = deliveries
        .iter()
        .map(|delivery| {
            let sink = sinks
                .get(delivery.event().route())
                .context("missing delivery adapter")?;
            Ok(deliver(sink, delivery))
        })
        .collect::<Result<Vec<_>>>()?;
    let outcomes = futures::future::join_all(jobs).await;
    for (delivery, result) in deliveries.iter().zip(outcomes) {
        if let Err(error) = &result {
            eprintln!("alert {}: {error}", delivery.event().id());
        }
        engine.complete_delivery(delivery, result, now()?)?;
    }
    Ok(deliveries.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use status_alerting::{AlertEvent, DeliveryError, EventKind};

    #[test]
    fn drain_requires_explicit_delivery_and_excludes_input() {
        let args = ["feed", "--drain-only", "--alerts", "routes"];
        assert!(Args::try_parse_from(args).is_err());
        assert!(Args::try_parse_from(["feed", "--drain-only", "--deliver-alerts"]).is_err());
        assert!(Args::try_parse_from(["feed"]).is_err());
        assert!(Args::try_parse_from(args.into_iter().chain(["--deliver-alerts"])).is_ok());
        assert!(Args::try_parse_from(args.into_iter().chain([
            "--deliver-alerts",
            "--input",
            "page"
        ]))
        .is_err());
    }

    struct Success;
    impl AlertSink for Success {
        fn deliver<'a>(
            &'a self,
            event: &'a AlertEvent,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), DeliveryError>> {
            assert_eq!(event.kind(), EventKind::Firing);
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn committed_alerts_can_be_drained_at_capacity_before_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let route = Id::new("test")?;
        let open = || -> Result<Engine<Theme>> {
            Ok(Engine::open(
                "test",
                status_framework_fs::open(dir.path())?,
                Theme::new(None)?,
                Alerting::new(
                    Id::new("feed")?,
                    vec![Route::new(
                        route.clone(),
                        Policy::new(0, 0)?,
                        [Health::Failed],
                    )?],
                )?,
            )?)
        };
        let at = now()?;
        let document = |first| -> Result<StatusDocument> {
            let components = (0..1024)
                .map(|i| {
                    let health = if i == 0 { first } else { Health::Failed };
                    Component::new(Id::new(format!("job-{i}"))?, "Job", health, at)
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(StatusDocument::new("Jobs", at, components)?)
        };
        let mut engine = open()?;
        engine.update(document(Health::Failed)?)?;
        assert_eq!(engine.alert_state().pending_count(), 1024);
        assert!(engine.update(document(Health::Healthy)?).is_err());
        drop(engine);
        let mut engine = open()?;
        let previous = engine.site().current().unwrap();
        let sinks = BTreeMap::from([(route.clone(), Success)]);
        assert_eq!(deliver_batch(&mut engine, &sinks, 32).await?, 1);
        assert_eq!(engine.alert_state().pending_count(), 1023);
        assert!(std::sync::Arc::ptr_eq(
            &previous,
            &engine.site().current().unwrap()
        ));
        drop(engine);
        let mut engine = open()?;
        engine.update(document(Health::Healthy)?)?;
        assert_eq!(engine.alert_state().pending_count(), 1024);
        Ok(())
    }
}
