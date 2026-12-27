use crate::RESOURCES as RESOURCES_DIR;
use anyhow::{bail, ensure, Context, Result};
use include_dir::Dir;
use log::{info, trace};
use status_application::{config::HistorySection, OutputPaths};
use std::fs;
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;

/// Check the whole export before creating locks, resources or templates.
/// Returns true when the public destination needs its own writer lock.
pub fn validate_export(
    paths: &OutputPaths,
    destination: &Path,
    state: &Path,
    configuration: &Path,
    history: &HistorySection,
) -> Result<bool> {
    let root = resolve_root(destination)?;
    let state = resolve_root(state)?;
    let config = configuration.canonicalize()?;
    let separate = state != root;
    if separate {
        // A symlink inside the web root could expose an external config too.
        let config_parent = std::path::absolute(configuration)?
            .parent()
            .context("missing configuration parent")?
            .canonicalize()?;
        ensure!(
            !key(&config).starts_with(key(&root)) && !key(&config_parent).starts_with(key(&root)),
            "move the configuration file outside the public destination"
        );
        ensure!(
            !key(&state).starts_with(key(&root)),
            "state directory must be outside the public destination"
        );
    }
    let private = [
        "templates",
        "generations",
        "replication-state.json",
        "committed.json",
        "previous-committed.json",
        ".writer.lock",
    ]
    .map(|name| state.join(name));
    for path in &private {
        distinct(path, &config)?;
    }
    let mut reserved = private.to_vec();
    if separate {
        distinct(&root.join(".writer.lock"), &config)?;
        // Changing an existing site's state directory must not silently reset
        // replication deadlines or serve newly generated stock templates.
        for name in ["replication-state.json", "templates"] {
            ensure!(
                !root.join(name).try_exists()? || state.join(name).try_exists()?,
                "move {} to {} before switching state directories",
                root.join(name).display(),
                state.display()
            );
        }
    }
    // Reserve even a disabled store so an export cannot overwrite old data.
    if history.enabled || !history.directory.as_os_str().is_empty() {
        let store = if history.directory.is_absolute() {
            resolve_root(&history.directory)?
        } else {
            let relative = relative(&history.directory)?;
            let store = state.join(&relative);
            if separate && history.enabled {
                let old = root.join(relative);
                for name in ["snapshots.jsonl", "daily", "legacy-repositories.json"] {
                    ensure!(
                        !old.join(name).try_exists()? || store.join(name).try_exists()?,
                        "move history from {} to {} or configure its absolute path",
                        old.display(),
                        store.display()
                    );
                }
            }
            check_path(&store, true)?;
            store
        };
        ensure!(
            !(separate && history.enabled && key(&store).starts_with(key(&root))),
            "move history outside the public destination or use a path relative to private state"
        );
        if store == state {
            // Legacy history.directory = "." shares the state's writer lock.
            for name in ["snapshots.jsonl", "daily", "legacy-repositories.json"] {
                let path = store.join(name);
                distinct(&config, &path)?;
                reserved.push(path);
            }
        } else {
            for path in &private {
                distinct(path, &store)?;
            }
            distinct(&config, &store)?;
            reserved.push(store);
        }
    }
    reserved.push(config);
    let mut files = vec![];
    collect_files(&RESOURCES_DIR, &root, &mut files);
    files.extend(
        [
            paths.html(),
            paths.json(),
            paths.trends_html(),
            paths.trends_json(),
            "history.json",
            "history-summary.json",
            "metrics",
        ]
        .map(|p| root.join(p)),
    );
    for (index, file) in files.iter().enumerate() {
        for other in reserved.iter().chain(&files[..index]) {
            distinct(file, other)?;
        }
        check_path(file, false)?;
    }
    let mut templates = Vec::new();
    collect_files(&crate::TEMPLATES, &state.join("templates"), &mut templates);
    for template in templates {
        check_path(&template, false)?;
    }
    Ok(separate)
}

fn collect_files(dir: &Dir, root: &Path, files: &mut Vec<PathBuf>) {
    files.extend(dir.files().map(|file| root.join(file.path())));
    for child in dir.dirs() {
        collect_files(child, root, files);
    }
}

fn relative(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            _ => bail!(
                "expected a relative path without '..', got {}",
                path.display()
            ),
        }
    }
    ensure!(!path.as_os_str().is_empty(), "empty directory path");
    Ok(clean)
}

// Canonicalize the longest existing prefix, including system aliases such as
// /tmp. Reject dangling symlinks or '..' in a missing suffix.
fn resolve_root(path: &Path) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "empty directory path");
    let absolute = std::path::absolute(path)?;
    for ancestor in absolute.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(_) => {
                let root = ancestor.canonicalize()?;
                ensure!(root.is_dir(), "{} is not a directory", root.display());
                let suffix = absolute.strip_prefix(ancestor)?;
                return if suffix.as_os_str().is_empty() {
                    Ok(root)
                } else {
                    Ok(root.join(relative(suffix)?))
                };
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    bail!("cannot resolve {}", path.display())
}

fn check_path(path: &Path, directory: bool) -> Result<()> {
    for part in path.ancestors() {
        match part.symlink_metadata() {
            Ok(meta) => {
                let valid = if directory || part != path {
                    meta.is_dir()
                } else {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        ensure!(
                            meta.nlink() == 1,
                            "refusing hard-linked output {}",
                            part.display()
                        );
                    }
                    meta.is_file()
                };
                ensure!(
                    valid,
                    "unexpected file type or symlink at {}",
                    part.display()
                );
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot inspect {}", part.display())),
        }
    }
    Ok(())
}

fn key(path: &Path) -> PathBuf {
    // Treat case-only aliases conservatively, including on a new web root.
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

fn distinct(a: &Path, b: &Path) -> Result<()> {
    let (left, right) = (key(a), key(b));
    ensure!(
        !left.starts_with(&right) && !right.starts_with(&left),
        "conflicting paths {} and {}",
        a.display(),
        b.display()
    );
    Ok(())
}

pub fn populate_with_state(output_dir: &Path, state_root: &Path, force: bool) -> Result<()> {
    info!("Ensuring resources exist under: {:?}", output_dir);
    install(&RESOURCES_DIR, output_dir, force, Visibility::Public)?;
    install(
        &crate::TEMPLATES,
        &state_root.join("templates"),
        force,
        Visibility::Private,
    )
}

fn install(dir: &Dir, root: &Path, force: bool, visibility: Visibility) -> Result<()> {
    fs::create_dir_all(root.join(dir.path()))?;
    for file in dir.files() {
        let path = root.join(file.path());
        if !force && path.try_exists()? {
            if matches!(visibility, Visibility::Public) {
                // Repair public files written with private permissions by older versions.
                set_public_permissions(&path)?;
            }
            continue;
        }
        atomic_write_with_visibility(&path, file.contents(), visibility)
            .with_context(|| format!("installing {}", path.display()))?;
    }
    for subdir in dir.dirs() {
        install(subdir, root, force, visibility)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Visibility {
    Private,
    Public,
}

pub fn atomic_write_public(path: &Path, contents: &[u8]) -> Result<()> {
    atomic_write_with_visibility(path, contents, Visibility::Public)
}

fn set_public_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o644))
        .with_context(|| format!("Failed to set public permissions on {}", path.display()))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn atomic_write_with_visibility(
    path: &Path,
    contents: &[u8],
    visibility: Visibility,
) -> Result<()> {
    let dir = path.parent().context("Invalid path: no parent directory")?;
    let mut temp_file = NamedTempFile::new_in(dir)
        .context(format!("Failed to create temporary file in {:?}", dir))?;
    trace!("Writing to temporary file {:?}", temp_file.path());
    temp_file
        .write_all(contents)
        .context("Failed to write contents to temporary file")?;
    temp_file
        .flush()
        .context("Failed to flush temporary file")?;
    if matches!(visibility, Visibility::Public) {
        set_public_permissions(temp_file.path())?;
    }
    trace!("Renaming temporary file to {:?}", path);
    temp_file
        .persist(path)
        .context(format!("Failed to persist file to {:?}", path))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stylesheet_font_url_resolves_to_a_populated_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        populate_with_state(dir.path(), dir.path(), false)?;
        let css = fs::read_to_string(dir.path().join("fa.all.min.css"))?;
        let mut checked = 0;
        for url in css.split("url(").skip(1) {
            let path = url.split(')').next().unwrap();
            let path = path.split(['?', '#']).next().unwrap();
            let embedded = RESOURCES_DIR.get_file(path).unwrap();
            assert_eq!(fs::read(dir.path().join(path))?, embedded.contents());
            checked += 1;
        }
        assert!(checked > 0);
        assert!(!dir.path().join("webfonts/webfonts").exists());
        Ok(())
    }

    #[test]
    fn existing_fonts_are_preserved_unless_forced() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let name = "webfonts/fa-solid-900.woff2";
        fs::create_dir(dir.path().join("webfonts"))?;
        fs::write(dir.path().join(name), b"custom font")?;

        populate_with_state(dir.path(), dir.path(), false)?;
        assert_eq!(fs::read(dir.path().join(name))?, b"custom font");

        populate_with_state(dir.path(), dir.path(), true)?;
        assert_eq!(
            fs::read(dir.path().join(name))?,
            RESOURCES_DIR.get_file(name).unwrap().contents()
        );
        Ok(())
    }
}
