//! Public DTOs, templates, resources, JSON and Prometheus output. Internal API.
pub mod dependencies;
pub mod format;
mod history_json;
pub mod models;
pub mod prometheus;
pub mod templating;
use anyhow::{Context, Result};
use format::{
    apply_urls, build_trends_data, enrich_status_with_history, generate_prometheus_metrics,
    generate_status_page_data,
};
use include_dir::{include_dir, Dir};
use serde::Serialize;
use status_application::{config::ConfigManager, Evaluation, OutputPaths, Renderer};
use status_domain::history::HISTORY_SCHEMA_VERSION;
use status_storage::{digest, Artifact, HistoryResult, PublicBundle, PublicPath};
use std::{collections::BTreeMap, fs, path::Path};
use tera::{Tera, Value};
const RESOURCES: Dir = include_dir!("$CARGO_MANIFEST_DIR/resources");
const TEMPLATES: Dir = include_dir!("$CARGO_MANIFEST_DIR/templates");

pub struct Presentation {
    templates: Tera,
    resources: BTreeMap<PublicPath, Artifact>,
    paths: OutputPaths,
    identity: String,
    redact_metadata: bool,
}
impl Presentation {
    /// Build a renderer using bundled files and optional operator overrides.
    ///
    /// # Errors
    /// Returns an error on invalid paths, unreadable overrides or template errors.
    pub fn embedded(paths: OutputPaths, overrides: Option<&Path>) -> Result<Self> {
        let mut templates = bundled_files(&TEMPLATES, None)?;
        let mut resources = bundled_files(&RESOURCES, None)?;
        if let Some(root) = overrides {
            anyhow::ensure!(!root.is_symlink(), "override directory cannot be a symlink");
            anyhow::ensure!(root.is_dir(), "override directory is missing");
            read_overrides(
                &root.join("templates"),
                &root.join("templates"),
                &mut templates,
            )?;
            read_overrides(
                &root.join("resources"),
                &root.join("resources"),
                &mut resources,
            )?;
        }
        Self::from_files(paths, &templates, resources)
    }
    /// Create a static renderer with templates and resources in the same tree.
    ///
    /// # Errors
    /// Propagates errors from [`Self::destination_with_state`].
    pub fn destination(paths: OutputPaths, destination: &Path, force: bool) -> Result<Self> {
        Self::destination_with_state(paths, destination, destination, force)
    }
    /// Load operator templates from the state root, outside the public directory
    /// when the caller has configured a separate location.
    ///
    /// # Errors
    /// Returns an error if populating or loading the files fails, paths conflict,
    /// or a template cannot be parsed.
    pub fn destination_with_state(
        paths: OutputPaths,
        destination: &Path,
        state_root: &Path,
        force: bool,
    ) -> Result<Self> {
        let directory = state_root.join("templates");
        anyhow::ensure!(
            !directory.is_symlink(),
            "template directory cannot be a symlink"
        );
        dependencies::populate_with_state(destination, state_root, force)?;
        let mut templates = BTreeMap::new();
        read_overrides(&directory, &directory, &mut templates)?;
        let resources = bundled_files(&RESOURCES, Some(destination))?;
        Self::from_files(paths, &templates, resources)
    }
    fn from_files(
        paths: OutputPaths,
        templates: &BTreeMap<String, Vec<u8>>,
        resources: BTreeMap<String, Vec<u8>>,
    ) -> Result<Self> {
        let mut tera = Tera::new();
        tera.set_escape_fn(templating::escape_html);
        let mut identity = serde_json::to_vec(&paths)?;
        identity.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        identity.extend_from_slice(include_bytes!("format.rs"));
        identity.extend_from_slice(include_bytes!("models.rs"));
        identity.extend_from_slice(include_bytes!("prometheus.rs"));
        identity.extend_from_slice(include_bytes!("history_json.rs"));
        identity.extend_from_slice(include_bytes!("templating.rs"));
        identity.extend_from_slice(include_bytes!("lib.rs"));
        let template_text = templates
            .iter()
            .filter(|(name, _)| Path::new(name).extension().is_some_and(|ext| ext == "html"))
            .map(|(name, bytes)| Ok((name.as_str(), std::str::from_utf8(bytes)?)))
            .collect::<Result<Vec<_>>>()?;
        tera.add_raw_templates(template_text)?;
        // Hash content once instead of serializing binary fonts and scripts as
        // arrays of decimal bytes. Map order makes the identity reproducible.
        for (name, body) in templates {
            serde_json::to_writer(&mut identity, &(name, digest(body)))?;
        }
        identity.push(0);
        let mut artifacts = BTreeMap::new();
        for (name, body) in resources {
            anyhow::ensure!(
                ![
                    paths.html(),
                    paths.json(),
                    paths.trends_html(),
                    paths.trends_json(),
                    "history.json",
                    "history-summary.json",
                    "metrics"
                ]
                .iter()
                .any(|p| Path::new(&name).starts_with(p) || Path::new(p).starts_with(&name)),
                "resource conflicts with generated path {name}"
            );
            let artifact = Artifact::new(content_type(&name), body)?;
            serde_json::to_writer(&mut identity, &(&name, artifact.etag()))?;
            artifacts.insert(PublicPath::new(name)?, artifact);
        }
        Ok(Self {
            templates: tera,
            resources: artifacts,
            paths,
            identity: digest(&identity),
            redact_metadata: false,
        })
    }
    /// Limit the configuration and server metadata exposed to both status
    /// templates and JSON readers. The default retains the v1 fields.
    #[must_use]
    pub fn with_redacted_metadata(mut self, enabled: bool) -> Self {
        self.redact_metadata = enabled;
        self
    }

    #[must_use]
    pub fn compatibility(&self, config: &ConfigManager) -> String {
        // A service must never recover a full metadata bundle in redacted mode.
        digest(
            format!(
                "{}\n{}\n{}",
                self.identity,
                self.redact_metadata,
                config.as_json()
            )
            .as_bytes(),
        )
    }
    #[must_use]
    pub fn registered_paths(&self, history: bool) -> Vec<String> {
        let mut paths = self
            .resources
            .keys()
            .map(|p| p.as_str().to_owned())
            .collect::<Vec<_>>();
        paths.extend(
            [
                self.paths.html(),
                self.paths.json(),
                self.paths.trends_html(),
                self.paths.trends_json(),
            ]
            .map(str::to_owned),
        );
        if history {
            paths.push("history.json".into());
            paths.push("history-summary.json".into());
        }
        if self.paths.metrics() {
            paths.push("metrics".into());
        }
        paths
    }
    #[must_use]
    pub fn paths(&self) -> &OutputPaths {
        &self.paths
    }
    /// Render once at startup, so missing routes also work before collection completes.
    ///
    /// # Errors
    /// Returns an error when the 404 template is missing or invalid.
    pub fn not_found_page(&self) -> Result<String> {
        let mut context = tera::Context::new();
        let home =
            format::relative_url_from_file(Path::new("404.html"), Path::new(self.paths.html()));
        context.insert("home_url", &format!("/{home}"));
        self.templates
            .render("404.html", &context)
            .context("render 404 template")
    }

    fn render_page(&self, name: &str, data: &impl Serialize) -> Result<String> {
        let mut context = tera::Context::new();
        context.insert_value("data", Value::try_from_serializable(data)?);
        self.templates
            .render(name, &context)
            .with_context(|| format!("render {name}"))
    }

    fn render_status(&self, data: &impl Serialize) -> Result<(String, Vec<u8>)> {
        // The exact same projection feeds custom templates and the public JSON.
        fn outputs(renderer: &Presentation, data: &impl Serialize) -> Result<(String, Vec<u8>)> {
            Ok((
                renderer.render_page("status.html", data)?,
                serde_json::to_vec_pretty(data)?,
            ))
        }
        if self.redact_metadata {
            let public = models::redacted_status(data)?;
            outputs(self, &public)
        } else {
            outputs(self, data)
        }
    }
}
impl Renderer for Presentation {
    fn render(&self, evaluation: &Evaluation, compatibility: &str) -> Result<PublicBundle> {
        let now = evaluation.evaluated_at();
        let mut data = generate_status_page_data(
            evaluation.config(),
            evaluation.manager(),
            evaluation.health(),
            now,
        )?;
        apply_urls(&self.paths, &mut data);
        let mut artifacts = self.resources.clone();
        if let (Some(history), Some(derived)) = (evaluation.history(), evaluation.derived()) {
            enrich_status_with_history(&mut data, derived);
            let days = data.config.history.bucket_window_days;
            let history_json = history_json::build_history_json(derived, now, days);
            insert(
                &mut artifacts,
                "history.json",
                "application/json",
                serde_json::to_vec(&history_json)?,
            )?;
            insert(
                &mut artifacts,
                "history-summary.json",
                "application/json",
                history_json::summary(derived)?,
            )?;
            let view = history.view();
            let (raw, daily) = history.counts();
            data.history_meta = Some(models::HistoryMeta {
                url: data.history_url.clone(),
                bucket_window_days: days,
                snapshots_raw: raw,
                snapshots_daily: daily,
                earliest_snapshot: view.earliest_snapshot,
                latest_snapshot: view.latest_snapshot,
                schema_version: HISTORY_SCHEMA_VERSION,
            });
        }
        let trends = build_trends_data(
            &self.paths,
            &data,
            evaluation.history().map(HistoryResult::view),
            evaluation.external(),
            now,
        );
        let (html, json) = self.render_status(&data)?;
        insert(
            &mut artifacts,
            self.paths.html(),
            "text/html; charset=utf-8",
            html.into_bytes(),
        )?;
        insert(&mut artifacts, self.paths.json(), "application/json", json)?;
        let html = self.render_page("trends.html", &trends).unwrap_or_else(|err| {
            log::warn!("trends render failed: {err:#}");
            format!("<!doctype html><html><head><meta charset=\"utf-8\"><title>Trends unavailable</title></head><body><h1>Trends temporarily unavailable</h1><p>{now:.0}</p><p><a href=\"{}\">Back</a></p></body></html>", escape(&trends.back_url))
        });
        insert(
            &mut artifacts,
            self.paths.trends_html(),
            "text/html; charset=utf-8",
            html.into_bytes(),
        )?;
        insert(
            &mut artifacts,
            self.paths.trends_json(),
            "application/json",
            serde_json::to_vec_pretty(&trends)?,
        )?;
        if self.paths.metrics() {
            insert(
                &mut artifacts,
                "metrics",
                "text/plain; version=0.0.4; charset=utf-8",
                generate_prometheus_metrics(
                    &data,
                    evaluation.manager(),
                    &evaluation.run_start(),
                    evaluation.derived(),
                )
                .into_bytes(),
            )?;
        }
        Ok(PublicBundle::new(
            compatibility.to_owned(),
            now.as_second(),
            artifacts,
        )?)
    }
}
/// Output adapter, deliberately separate from authoritative persistence.
///
/// # Errors
/// Returns the first error creating a directory or publishing an artifact.
pub fn export(bundle: &PublicBundle, destination: &Path) -> Result<()> {
    // Publish the data before any page that links to it, even when custom
    // page names sort ahead of history.json.
    let history_files = ["history.json", "history-summary.json"];
    for name in history_files {
        if let Some(history) = bundle.get(name) {
            dependencies::atomic_write_public(&destination.join(name), history.body())?;
        }
    }
    for (name, artifact) in bundle.artifacts() {
        let path = destination.join(name.as_str());
        // Static rendering has already installed or read these exact resources.
        // Keep the operator's files, permissions and modification times intact.
        if history_files.contains(&name.as_str())
            || (RESOURCES.get_file(name.as_str()).is_some() && path.is_file())
        {
            continue;
        }
        fs::create_dir_all(path.parent().context("missing public output parent")?)?;
        dependencies::atomic_write_public(&path, artifact.body())?;
    }
    Ok(())
}
fn insert(
    artifacts: &mut BTreeMap<PublicPath, Artifact>,
    name: &str,
    content_type: &str,
    body: Vec<u8>,
) -> Result<()> {
    anyhow::ensure!(
        artifacts
            .insert(PublicPath::new(name)?, Artifact::new(content_type, body)?)
            .is_none(),
        "duplicate artifact {name}"
    );
    Ok(())
}
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
// Only read names from the bundled manifest. A static export may have local
// edits, so read those bytes directly without first copying the embedded data.
fn bundled_files(dir: &Dir, destination: Option<&Path>) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    for file in dir.files() {
        let bytes = match destination {
            Some(root) => fs::read(root.join(file.path()))?,
            None => file.contents().to_vec(),
        };
        files.insert(file.path().to_string_lossy().replace('\\', "/"), bytes);
    }
    for subdir in dir.dirs() {
        files.extend(bundled_files(subdir, destination)?);
    }
    Ok(files)
}
fn read_overrides(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    anyhow::ensure!(
        !directory.is_symlink(),
        "override symlinks are unsupported: {}",
        directory.display()
    );
    if !directory.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        anyhow::ensure!(
            !kind.is_symlink(),
            "override symlinks are unsupported: {}",
            entry.path().display()
        );
        if kind.is_dir() {
            read_overrides(root, &entry.path(), files)?;
        } else if kind.is_file() {
            files.insert(
                entry
                    .path()
                    .strip_prefix(root)?
                    .to_str()
                    .context("invalid override filename")?
                    .replace('\\', "/"),
                fs::read(entry.path())?,
            );
        }
    }
    Ok(())
}
fn content_type(name: &str) -> &'static str {
    match Path::new(name).extension().and_then(|s| s.to_str()) {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("eot") => "application/vnd.ms-fontobject",
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_redaction_filters_json_and_custom_templates_and_isolates_recovery() -> Result<()> {
        let config = ConfigManager::try_from_config(serde_json::from_str(include_str!(
            "../../../config.json"
        ))?)?;
        let mut settings = serde_json::to_value(config.config())?;
        settings["external_metrics"] = json!({"token_env":"INTERNAL_TOKEN"});
        settings["history"]["directory"] = json!("internal-history");
        settings["future_private_field"] = json!("private");
        let public = json!({
            "schema_version": 1, "os_id": "linux", "os_version_id": "9", "os_pretty_name": "Linux 9",
            "cvmfs_version": "2.14.2", "last_geodb_update": null, "organisation": "Public"
        });
        let mut metadata = public.clone();
        metadata["email"] = json!("private@example.test");
        metadata["administrator"] = json!("private");
        metadata["custom"] = json!({"secret":"private"});
        metadata["unknown"] = json!("private");
        let servers = json!([
            {"metadata":metadata}, {"metadata":["private"]}, {"metadata":"private"},
            {"metadata":{"organisation":{"secret":"private"}}}
        ]);
        let status = json!({
            "config":settings, "servers":servers, "stratum0":{"servers":servers},
            "stratum1":{"servers":servers}, "syncservers":{"servers":servers}
        });
        let template = br"{{ data.servers[0].metadata.organisation }}
            {% if data.config.history.directory %}{{ data.config.history.directory }}{% endif %}
            {% if data.config.external_metrics %}{{ data.config.external_metrics.token_env }}{% endif %}
            {% if data.servers[0].metadata.email %}{{ data.servers[0].metadata.email }}{% endif %}";
        let renderer = Presentation::from_files(
            OutputPaths::default(),
            &BTreeMap::from([("status.html".into(), template.to_vec())]),
            BTreeMap::new(),
        )?;
        let full_identity = renderer.compatibility(&config);
        let (html, json) = renderer.render_status(&status)?;
        assert!(
            html.contains("INTERNAL_TOKEN")
                && html.contains("internal-history")
                && html.contains("private@example.test")
        );
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&json)?, status);

        let renderer = renderer.with_redacted_metadata(true);
        assert_ne!(full_identity, renderer.compatibility(&config));
        assert!(renderer.render_status(&json!({"config":settings})).is_err());
        let (html, json) = renderer.render_status(&status)?;
        assert_eq!(html.trim(), "Public");
        let data: serde_json::Value = serde_json::from_slice(&json)?;
        let mut expected = serde_json::to_value(config.config())?;
        expected.as_object_mut().unwrap().remove("external_metrics");
        expected["history"]
            .as_object_mut()
            .unwrap()
            .remove("directory");
        assert_eq!(data["config"], expected);
        for path in [
            "/servers",
            "/stratum0/servers",
            "/stratum1/servers",
            "/syncservers/servers",
        ] {
            assert_eq!(
                data.pointer(path).unwrap(),
                &json!([
                    {"metadata":public}, {"metadata":null}, {"metadata":null}, {"metadata":{}}
                ])
            );
        }
        assert_eq!(
            full_identity,
            renderer
                .with_redacted_metadata(false)
                .compatibility(&config)
        );
        Ok(())
    }

    #[test]
    fn templates_can_be_maintained_outside_the_public_destination() -> Result<()> {
        let root = tempfile::tempdir()?;
        let public = root.path().join("public");
        let private = root.path().join("state");
        let load = |force| {
            Presentation::destination_with_state(OutputPaths::default(), &public, &private, force)
        };
        let original = load(false)?;
        assert!(public.join("status.css").is_file());
        assert!(!public.join("templates").exists());
        assert!(private.join("templates/status.html").is_file());
        assert!(!private.join("status.css").exists());

        fs::write(private.join("templates/_header.html"), "Custom header")?;
        let customized = load(false)?;
        assert_eq!(
            customized
                .templates
                .render("_header.html", &tera::Context::new())?,
            "Custom header"
        );
        assert_ne!(original.identity, customized.identity);
        assert_eq!(original.identity, load(true)?.identity);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn override_directory_links_do_not_expose_unrelated_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let overrides = root.path().join("overrides");
        let private = root.path().join("private");
        fs::create_dir(&overrides)?;
        fs::create_dir(&private)?;
        fs::write(private.join("config.txt"), "private")?;
        std::os::unix::fs::symlink(&private, overrides.join("resources"))?;
        assert!(Presentation::embedded(OutputPaths::default(), Some(&overrides)).is_err());
        std::os::unix::fs::symlink(&private, overrides.join("templates"))?;
        let destination = root.path().join("public");
        assert!(Presentation::destination_with_state(
            OutputPaths::default(),
            &destination,
            &overrides,
            true,
        )
        .is_err());
        assert!(!private.join("status.html").exists());
        assert!(!destination.exists());
        Ok(())
    }
}
