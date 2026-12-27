use anyhow::{Context, Result};
use log::info;
use serde::Serialize;
use status_domain::observations::{RepositoryFailure, ServerMetadata};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use tera::Tera;

use crate::dependencies::atomic_write_public;
use crate::models::{GeoapiStatus, Status};

pub fn init_templates(directory: &Path) -> Result<Tera> {
    let mut tera = Tera::new();
    tera.set_escape_fn(escape_html);
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("Failed to read template directory: {}", directory.display()))?
    {
        let path = entry?.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "html")
        {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .context("Invalid template filename")?
                .to_owned();
            files.push((path, Some(name)));
        }
    }
    tera.add_template_files(files)
        .context("Failed to initialize Tera templates")?;
    Ok(tera)
}

// Preserve Tera 1's HTML output, including hex entities for apostrophes and slashes.
pub(crate) fn escape_html(input: &str, output: &mut dyn Write) -> io::Result<()> {
    let mut start = 0;
    for (offset, character) in input.char_indices() {
        let escaped = match character {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&#x27;",
            '/' => "&#x2F;",
            _ => continue,
        };
        output.write_all(&input.as_bytes()[start..offset])?;
        output.write_all(escaped.as_bytes())?;
        start = offset + character.len_utf8();
    }
    output.write_all(&input.as_bytes()[start..])
}

pub fn render_template(
    directory: &Path,
    template_name: &str,
    context: &tera::Context,
) -> Result<String> {
    init_templates(directory)?
        .render(template_name, context)
        .context(format!("Failed to render template: {}", template_name))
}

pub fn render_template_to_file(
    template_name: &str,
    context: &tera::Context,
    destination: &str,
    filename: &str,
) -> Result<()> {
    let directory = Path::new(destination).join("templates");
    let rendered = render_template(&directory, template_name, context)?;
    let fqfn = Path::new(destination).join(filename);
    let parent = fqfn
        .parent()
        .context(format!("Invalid template output path: {:?}", fqfn))?;
    std::fs::create_dir_all(parent).context(format!(
        "Failed to create template output directory: {:?}",
        parent
    ))?;

    atomic_write_public(&fqfn, rendered.as_bytes())?;

    info!("Rendered template to file: {:?}", fqfn);
    Ok(())
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub status: Status,
    pub class: String,
    pub text: String,
    pub description: String,
}

impl StatusInfo {
    pub fn all() -> Vec<Self> {
        Status::all()
            .iter()
            .map(|&status| StatusInfo {
                status,
                class: status.class().to_string(),
                text: status.text().to_string(),
                description: status.description().to_string(),
            })
            .collect()
    }
}

#[derive(Serialize)]
pub struct ServerStatus {
    pub name: String,
    pub status: Status,
    pub metadata: Option<ServerMetadata>,
    pub update_class: String,
    pub geoapi_class: String,
    pub geoapi_status: GeoapiStatus,
    pub geoapi_description: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replication_details: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_repositories: Vec<RepositoryFailure>,
}

#[derive(Serialize)]
pub struct RepoStatus {
    pub name: String,
    pub status: Status,
    pub revision_class: String,
    /// Deprecated v1 display field. No independent snapshot probe is performed.
    pub snapshot_class: String,
}

impl RepoStatus {
    pub(crate) fn new(name: String, status: Status) -> Self {
        Self {
            name,
            status,
            revision_class: status.class().to_owned(),
            snapshot_class: "muted fas fa-question-circle".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use yare::parameterized;

    #[parameterized(
        ok = { Status::OK, "status-ok fas fa-check" },
        degraded = { Status::DEGRADED, "status-degraded fas fa-minus-square" },
        warning = { Status::WARNING, "status-warning fas fa-exclamation-triangle" },
        failed = { Status::FAILED, "status-failed fas fa-times-circle" },
        maintenance = { Status::MAINTENANCE, "status-maintenance fas fa-hammer" }
    )]
    fn test_status_class(status: Status, expected: &str) {
        assert_eq!(status.class(), expected);
    }

    #[parameterized(
        ok = { Status::OK, "Normal service" },
        degraded = { Status::DEGRADED, "Degraded" },
        warning = { Status::WARNING, "Warning" },
        failed = { Status::FAILED, "Failed" },
        maintenance = { Status::MAINTENANCE, "Maintenance" }
    )]
    fn test_status_text(status: Status, expected: &str) {
        assert_eq!(status.text(), expected);
    }

    #[parameterized(
        ok = { Status::OK, "EESSI services operating without issues." },
        degraded = { Status::DEGRADED, "EESSI services are operational and may be used as expected, but performance may be affected." },
        warning = { Status::WARNING, "EESSI services are operational, but some systems may be unavailable or out of sync." },
        failed = { Status::FAILED, "EESSI services have failed." },
        maintenance = { Status::MAINTENANCE, "EESSI services are unavailable due to scheduled maintenance." }
    )]
    fn test_status_description(status: Status, expected: &str) {
        assert_eq!(status.description(), expected);
    }

    #[parameterized(
        ok = { "Normal service", "status-ok fas fa-check", "Normal service", "EESSI services operating without issues." },
        degraded = { "Degraded", "status-degraded fas fa-minus-square", "Degraded", "EESSI services are operational and may be used as expected, but performance may be affected." },
        warning = { "Warning", "status-warning fas fa-exclamation-triangle", "Warning", "EESSI services are operational, but some systems may be unavailable or out of sync." },
        failed = { "Failed", "status-failed fas fa-times-circle", "Failed", "EESSI services have failed." },
        maintenance = { "Maintenance", "status-maintenance fas fa-hammer", "Maintenance", "EESSI services are unavailable due to scheduled maintenance." }
    )]
    fn test_get_legends(
        key: &str,
        expected_class: &str,
        expected_text: &str,
        expected_description: &str,
    ) {
        let legends = StatusInfo::all();
        let info = legends
            .iter()
            .find(|info| info.text == key)
            .expect("Legend not found");

        assert_eq!(info.class, expected_class);
        assert_eq!(info.text, expected_text);
        assert_eq!(info.description, expected_description);
    }

    #[parameterized(
        server1 = { "test_server", "status-ok", "status-warning" },
        server2 = { "another_server", "status-failed", "status-degraded" }
    )]
    fn test_server_status_serialization(
        name: &str,
        update_class: &str,
        geoapi_class: &str,
    ) -> Result<()> {
        let status = ServerStatus {
            name: name.to_string(),
            status: Status::OK,
            metadata: None,
            update_class: update_class.to_string(),
            geoapi_class: geoapi_class.to_string(),
            geoapi_status: GeoapiStatus::Unavailable,
            geoapi_description: GeoapiStatus::Unavailable.description().to_string(),
            replication_details: Vec::new(),
            failed_repositories: Vec::new(),
        };

        let serialized = serde_json::to_string(&status)?;
        assert!(serialized.contains(name));
        assert!(serialized.contains(update_class));
        assert!(serialized.contains(geoapi_class));
        Ok(())
    }

    #[parameterized(
        repo1 = { "test_repo", "status-ok", "status-degraded" },
        repo2 = { "another_repo", "status-warning", "status-failed" }
    )]
    fn test_repo_status_serialization(
        name: &str,
        revision_class: &str,
        snapshot_class: &str,
    ) -> Result<()> {
        let status = RepoStatus {
            name: name.to_string(),
            status: Status::OK,
            revision_class: revision_class.to_string(),
            snapshot_class: snapshot_class.to_string(),
        };

        let serialized = serde_json::to_string(&status)?;
        assert!(serialized.contains(name));
        assert!(serialized.contains(revision_class));
        assert!(serialized.contains(snapshot_class));
        Ok(())
    }

    #[test]
    fn test_templates_parse() -> Result<()> {
        init_templates(Path::new("templates"))?;
        Ok(())
    }

    #[parameterized(
        script = { "<script>alert(1)</script>", "&lt;script&gt;alert(1)&lt;&#x2F;script&gt;" },
        entities = { "&<>\"'/", "&amp;&lt;&gt;&quot;&#x27;&#x2F;" },
        unicode = { "Å/雪", "Å&#x2F;雪" },
        literal_entity = { "&lt;", "&amp;lt;" }
    )]
    fn test_html_templates_escape_context_values(input: &str, expected: &str) -> Result<()> {
        let mut context = tera::Context::new();
        context.insert("title", input);
        context.insert("asset_base_url", "");

        let html = render_template(Path::new("templates"), "_header.html", &context)?;

        assert!(html.contains(&format!("<h1 class=\"content-left\">{expected}</h1>")));
        Ok(())
    }

    #[test]
    fn test_status_and_trends_templates_render_with_minimal_context() -> Result<()> {
        let mut status_context = tera::Context::new();
        status_context.insert(
            "data",
            &serde_json::json!({
                "title": "Test",
                "asset_base_url": "",
                "history_url": "history.json",
                "trends_url": "trends.html",
                "eessi_status": {"class": "status-ok", "text": "OK", "description": "OK"},
                "legend": [],
                "stratum0": {"status_class": "status-ok", "details": []},
                "stratum1": {"status_class": "status-ok", "servers": []},
                "syncservers": {"status_class": "status-ok", "servers": []},
                "repositories_status": {"revision_class": "status-ok"},
                "repositories": [],
                "history_meta": null,
                "last_update": "2026-06-11T00:00:00Z",
                "contact_email": "test@example.com"
            }),
        );
        render_template(Path::new("templates"), "status.html", &status_context)?;

        let mut trends_context = tera::Context::new();
        trends_context.insert(
            "data",
            &serde_json::json!({
                "title": "Test trends",
                "asset_base_url": "",
                "back_url": "index.html",
                "trends_json_url": "trends.json",
                "external_metrics_configured": false,
                "external_metrics": null,
                "generated_at": 0,
                "contact_email": "test@example.com"
            }),
        );
        render_template(Path::new("templates"), "trends.html", &trends_context)?;
        Ok(())
    }
}
