# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.4] - 2026-12-27

Before upgrading, back up state and run once with your existing repository
selection to preserve the interpretation of older observations. See the
[history and template migration guide](https://github.com/EESSI/cvmfs-status-page-rust/blob/v0.0.4/docs/compatibility.md#upgrading-history-and-templates).
CVMFS hostnames continue to use HTTP. Existing custom templates and scripts
are preserved on disk.

### Added

- Serve `history-summary.json` for daily bars and uptime. The full v1
  `history.json` remains available with compact JSON formatting.
- Support optional `require_cvmfs_https` for deployments that use explicit HTTPS
  endpoints throughout. Offline preflight identifies HTTP observations.
- Let the experimental `status-feed` example drain due alerts independently
  with `--drain-only --deliver-alerts --alerts FILE`.
- Offline `--check-config` and optional `--state-directory` for static exports.
- Opt-in `--redact-metadata` for the generator and HTTP service. The default
  preserves v1 configuration, server metadata and custom template inputs.

### Changed

- Share immutable response bodies and write checksummed binary generations.
  The reader still accepts older JSON bundles. Back up state before rollout.
- Use bundled Chart.js on demand. Separate static state now requires configuration
  and enabled history outside the public destination.
- Upgrade to `cvmfs_server_scraper` 0.2.1 and Jiff, refresh workspace dependencies
  and browser assets, pin CI actions and isolate release write permissions.
- Compile and validate Rhai conditions once. Require HTTPS for authenticated
  Grafana requests, disable redirects and bound responses.
- Reject unsafe output and storage paths before publication. Relative history
  paths must stay within state. Use absolute paths for external stores.
- Read history once per run. Preserve malformed rows for inspection, protect
  unrecognized rollups and report failed history updates to cron.

### Deprecated

- The v1 `snapshot_class` field now indicates an unchecked snapshot. Use
  repository `status` for revision health.

### Fixed

- Preserve observed serving status across repository selection changes and retries
  of interrupted rotations. Keep normal daily rotation out of storage alarms.
- Stop the affected rule group on runtime errors and report `FAILED`. Drop the
  unreachable example Stratum 1 condition without changing thresholds.
- Keep a valid backup generation when the primary manifest is missing or damaged.
- Preserve timestamped disk peaks and apply corrections at their source time.
- Separate uptime windows from chart length, count only recovered incidents in
  MTTR and avoid counting stationary replica lag as publication activity.
- Preserve Grafana observation times across rotation and fallback. Remove
  synthetic points without changing the v1 peak keys.
- Keep all distinct chart revisions and select the first successful configured
  origin for each repository when calculating grace, lag and publication rates.

## [0.0.3] - 2026-11-05

### Added

- `self-update` for the generator and service, using GitHub's latest stable
  release or an explicit `--tag`, with `--yes` for unattended updates. Verify the
  published SHA-256 checksum and executable version before replacing the invoked
  binary; explicit tags also support reinstalls and downgrades. Probe candidates
  beside the installed binary to support read-only executables in writable
  directories and systems with a `noexec` temporary directory.
- Experimental source-independent framework crates for validated status documents,
  optional bounded Rhai evaluation, swappable presentation, checkpoint persistence
  and caller-owned update/delivery execution. A `status-feed` example accepts JSON
  without collecting or probing, with an editable standalone template.
- Generic alert delivery API with independent destination policies, firing and
  recovery grace, reminders, durable leases, retries and inspectable dead letters.
  Initial Slack and Mattermost webhook adapters use HTTPS and redact delivery errors.
  The example sends only with explicit `--deliver-alerts`; CVMFS service alert
  configuration is not yet integrated.
- `cvmfs-status-server`, an Actix service with separate public and operational
  listeners, immediate collection, configurable intervals/deadlines, immutable
  publication, compatible cache restoration and graceful shutdown.
- Backend-neutral storage contracts and a complete filesystem adapter with
  exclusive writer locks, durable generation manifests, previous-generation
  recovery, and interrupted history maintenance recovery.
- Non-root amd64/arm64 production images, read-only Compose deployment,
  compatibility fixtures, container smoke tests and migration guidance.
- Deployment comparison and a [cron compatibility and upgrade guide](https://github.com/EESSI/cvmfs-status-page-rust/blob/v0.0.3/docs/compatibility.md)
  covering the v0.0.2 output comparison scope, operational differences, validation
  and rollback while retaining static generation.

### Changed

- Update `cvmfs_server_scraper` to 0.1.1, adopting its security dependency refresh
  and Tokio 1.54.1 minimum while preserving collection behavior and configuration.
- Refresh workspace dependencies to their latest compatible releases, including
  SHA-2 0.11 for publication digests, alert identities and update verification.
- GHCR production images now use `scratch` with only the static musl server and
  HTTPS CA bundle. Releases reuse the verified amd64/arm64 archive binaries;
  local builds also target musl. Compose can select a published version through
  `CVMFS_STATUS_IMAGE`. The image retains its non-root user and storage paths,
  but no longer includes a shell or package manager.
- Migrate to crates.io `cvmfs_server_scraper` 0.1.0 with a reusable client and
  bounded collection (eight servers, four repository jobs per server, 32 requests
  globally). Preserve completed repositories on partial failures and deadlines;
  failed names appear in HTML, JSON, metrics and outage history. Optional contact
  and GeoAPI failures preserve repository health. `lazy_static` is no longer in
  the dependency graph; existing lazy initialization uses `once_cell`.
- **Breaking for scraper configurations/upstreams:** redirects are disabled and
  AutoDetect assumes S3 only on index HTTP 404. Use the final origin via the new
  HTTP(S) `endpoint` field when needed; legacy `hostname` configuration and output
  remain supported. Hostnames now use lowercase ASCII DNS/IPv4 identities; use
  IDNA/punycode for international names and update consumers keyed on old spellings.
  Existing history with another spelling remains a separate series. Duplicate
  host identities, invalid repository names and empty
  effective S3 selections are rejected. Response-size caps, request timeouts,
  stricter manifests and GeoAPI validation can reject formerly accepted responses.
  Review the [migration limits](https://github.com/EESSI/cvmfs-status-page-rust/blob/v0.0.3/docs/compatibility.md#configuration-and-upstream-validation).
- **Breaking for consumers of publication times:** absent manifest timestamps now
  appear as `null` in enriched JSON/raw history and have no timestamp metric or
  computed lag. Accept nullable times and optional `failed_repositories` arrays
  in custom consumers/templates. Revisions/catalogue sizes now retain `u64` and
  TTLs `u32`; preserve a complete state backup for rollback to older binaries.
- **Breaking for service deadline settings in earlier development builds:** collection
  deadlines accept 1–3600 seconds instead of 1–86400; reduce larger values before
  upgrading. Server deadlines start on admission, so more than eight servers may
  require multiple batches; allow enough time between cron runs.
- Converted to an unpublished Rust workspace with libraries under `crates/` and
  both binaries under `apps/cvmfs-status-page-rust`. Source templates and assets
  now live under `crates/status-presentation/`; destination customization and
  existing generator CLI options remain supported.
- **Breaking for overlapping jobs:** both binaries acquire exclusive state/history
  writer locks; a competing run exits with an error. Stop old writers before
  upgrading, deploy one writer and retain state backups for rollback.
- The static generator now limits each admitted server collection and external
  metrics fetch to 120 seconds. Unfinished repositories become failed observations;
  only the service exposes a configurable collection deadline.
- **Breaking for some existing paths/templates:** both binaries require canonical
  relative output names and reject reserved/conflicting paths. Use `index.html`
  instead of `./index.html`; replace symlinked entries in the generator's template
  tree with regular files/directories. Nested HTML templates are now loaded too.
- **Breaking for out-of-range configurations:** both binaries validate history
  retention/window and Grafana timeout/range limits at startup. Adjust values to
  the [documented limits](docs/compatibility.md#configuration-and-upstream-validation).
  Invalid upstream repository observations now fail the affected repository and
  server while retaining successful observations.
- Static generation now requires durable generation commits in the destination
  before public export, even with history and grace disabled. Allow space for
  `generations/`, commit manifests and writer locks on writable local storage.
  Keep internal state private when serving or copying the static site.
- Static archives include the service binary; the installer continues installing
  the static generator. Service operational settings are separate from status
  configuration and public JSON.

### Fixed

- Use the first successful Stratum0 observation for each repository when tracking
  replication grace, including when an earlier Stratum0 has a collection failure.
- Keep collected Stratum0 revisions and named repository failures visible in the
  status panel when Stratum0 health is failed.
- Preserve complete history samples appended after an interrupted JSONL write.
- Unknown public URLs display a styled 404 page instead of a blank page, with
  a customizable `templates/404.html` override and a link back to the status page.

### Security

- Update rustls to 0.23.46 to fix session secrets in debug output
  ([GHSA-c8m5-c952-6cm4](https://github.com/advisories/GHSA-c8m5-c952-6cm4)),
  excessive Brotli certificate decompression allocations
  ([GHSA-h2v8-394m-p7vv](https://github.com/advisories/GHSA-h2v8-394m-p7vv)),
  unauthenticated key-exchange hint poisoning
  ([GHSA-w44r-93j7-qv28](https://github.com/advisories/GHSA-w44r-93j7-qv28)),
  and buffered application data exposure after ECH rejection
  ([GHSA-vp88-798v-h67f](https://github.com/advisories/GHSA-vp88-798v-h67f)).

## [0.0.2] - 2026-09-20

### Changed

- Linux release and PR binaries are statically linked with musl for x86_64 and
  aarch64, removing the dependency on glibc for compatibility.
  **Breaking for direct asset downloads:** starting with v0.0.2, archive and
  checksum names use `unknown-linux-musl` instead of `unknown-linux-gnu`.
  Update download URLs or use the installer from the new release. The updated
  installer still selects the original GNU assets when installing v0.0.1.

## [0.0.1] - 2026-09-20

### Added

- Initial EESSI status page generator with HTML and JSON output.
- Configurable CVMFS, S3, and AutoDetect server scraping.
- Rhai-based status condition evaluation.
- Optional Prometheus metrics output.
- Local history, reliability summaries, and trends page output.
- Optional Grafana-backed external disk usage metrics.
- Bundled static resources and templates for generated status pages.
- Prebuilt Linux binaries for x86_64 and aarch64, with SHA-256 checksums and
  an installer for installing or updating a specific release.

### Security

- Updated `quinn-proto` to 0.11.18, addressing remote memory exhaustion from
  unbounded out-of-order stream reassembly (fixed upstream in 0.11.15).

### Changed

- Updated Rust dependencies, including Tera 2.4 for HTML rendering.
  Preserved Tera 1's HTML escaping, including apostrophes and forward slashes.
  **Breaking for custom templates:** migrate Tera 1 macros, renamed or removed
  filters/tests, and changed syntax using the
  [Tera 2 migration guide](https://github.com/Keats/tera/blob/master/MIGRATION.md).
  The bundled templates require no changes.
- Configurable Stratum 1 replication grace period, defaulting to 600 seconds,
  with persisted deadlines per S0 repository revision. Each S1 uses its oldest
  missing revision's deadline, allowing progress during continuous publishing
  without extending grace for stalled replicas. Includes "Catching up" details
  in HTML and JSON. Set `replication_grace_seconds` to `0` for immediate checks.

### Fixed

- Servers with no successfully scraped repositories now report `FAILED`, including
  unreachable AutoDetect servers with an empty configured repository list.
- Load templates from the destination directory so installed binaries work from
  any working directory and honor locally customized output templates.
- Public HTML, JSON, metrics, and static resources now use Unix mode `0644` so a
  separate web-server account can read them. Existing copied resources have their
  permissions repaired without overwriting customizations; internal atomic writes
  retain owner-only permissions.
- Repository overview health and its Prometheus gauges now reflect the worst
  scraped repository status, including replication grace. No scraped repositories
  report `FAILED` instead of an unconditional `OK`.
- GeoAPI indicators now reflect available scrape results instead of always showing
  green. Missing results show an unavailable indicator, and known S3 backends and
  Stratum 0 show not applicable. JSON includes the result and description.
  Existing custom templates retain the corrected icon classes; copy the updated
  GeoAPI cells from `templates/status.html` to add tooltips and accessibility labels.
- Bundled fonts are now populated under `webfonts/`, matching the stylesheet URLs,
  instead of the incorrect `webfonts/webfonts/` directory.
