# Status Page Generator for EESSI

This repository contains an EESSI status page generator and an Actix service.
Both collect CVMFS status through the same pipeline. The generator writes a static
site; the service publishes complete durable generations over HTTP.

The service and workspace layout are available starting with **v0.0.3**. See the
[service deployment and migration guide](docs/service.md) and
[internal architecture](docs/architecture.md). The existing generator CLI remains
supported, with [upgrade requirements for existing cron
installations](#upgrading-existing-cron-installations).

An experimental [embeddable framework](docs/framework.md) also accepts results
from external collectors. Separate crates provide validated input, optional Rhai
evaluation, presentation, durable storage and alert delivery. Slack and Mattermost
webhooks support independent grace and retry policies. The `status-feed` example
shows how another project can use these packages without CVMFS dependencies.
These APIs remain unpublished; the CVMFS service keeps its existing behavior.

## Current release

[v0.0.4](https://github.com/EESSI/cvmfs-status-page-rust/releases/tag/v0.0.4)
was released on **2026-12-27**. It uses scraper 0.2.1, records availability at
collection time, preserves disk peaks through rotation and handles rule errors
conservatively. The browser requests a compact history summary and loads charts
locally. Static musl archives for x86_64 and aarch64 contain both binaries with
separate archive checksums. The service image supports both architectures.

**Before upgrading from v0.0.3**, back up state. Keep the existing repository
selection for the first run to [preserve historical uptime](docs/compatibility.md#upgrading-history-and-templates).
Run the static generator with your normal options and `--check-config` first.
The [metadata filter](docs/json-outputs.md#optional-metadata-filter) and
[separate static state directory](docs/compatibility.md#separating-static-state)
are opt-in. HTTP remains the default for CVMFS hostnames. See the
[changelog](CHANGELOG.md) for the complete release notes.

**Upgrading from v0.0.2:** use the installer or a manual installation to obtain
v0.0.4. Version 0.0.2 does not have `self-update`. Stop existing writers, back up the
complete destination and history, and review the [cron upgrade requirements](#upgrading-existing-cron-installations)
for path/configuration restrictions, collection deadlines, private state files,
and nullable publication timestamps. Adopting the HTTP service is optional.

**Upgrading from v0.0.1:** archive and checksum names now use
`unknown-linux-musl` instead of `unknown-linux-gnu`. Update direct download URLs
or use the v0.0.4 installer shown below. An installer pinned to v0.0.1 cannot
select the new asset names. The updated installer still supports installing
v0.0.1's original GNU assets. HTTPS continues to use the system CA certificates.

**Upgrading from earlier development builds:** custom templates must use Tera 2
syntax. Follow the [Tera 2 migration
guide](https://github.com/Keats/tera/blob/master/MIGRATION.md). The bundled
templates require no changes. Copy the updated GeoAPI cells from
`crates/status-presentation/templates/status.html` into custom templates to add tooltips and accessibility
labels. `--force-resource-creation` restores bundled templates and resources,
overwriting local customizations.

## Deployment options

| Deployment | How it runs | Output and state | Availability |
| --- | --- | --- | --- |
| Static generator with cron or a timer | Run `cvmfs-status-page-rust` once per scheduled update; an existing web server serves the files. | `--destination` holds public files, templates and persistent state. | Available in v0.0.4; existing CLI options remain supported. |
| Standalone HTTP service | Run `cvmfs-status-server` continuously under a process supervisor, behind a reverse proxy. | Serves generated artifacts directly; `--state-directory` holds private state. | Included in v0.0.4 release archives. |
| HTTP service in Docker/Compose | Run the same service in a minimal musl-based `scratch` image using `compose.yaml`. | A persistent volume holds private state; configuration and overrides are mounted read-only. | Published to GHCR for amd64/arm64 as `v0.0.4`, or build locally. |

The service is optional. Existing cron deployments can continue generating static
files. The v0.0.4 installer commands below install the generator. To install the
standalone service, extract `cvmfs-status-server` from the same release archive.
`cargo build --release --locked` builds both CVMFS binaries from this checkout.
See the [service guide](docs/service.md) for standalone startup, listener settings,
Docker/Compose, template overrides, operations, and cutover/rollback instructions.

The v0.0.4 release also publishes
`ghcr.io/eessi/cvmfs-status-page-rust:v0.0.4`, with the same static server binary
as the matching release archive. The image contains the server and HTTPS CA
certificates, runs as UID/GID `10001:10001`, and has no shell or package manager.
See [container deployment](docs/service.md#containers) for local builds and how
to select a published image in Compose, [configuration files and mounts](docs/service.md#configuration-files-and-mounts),
a complete [Docker run example](docs/service.md#docker-without-compose), and
[service endpoints](docs/service.md#endpoints-and-monitoring). The v0.0.2
release predates these images.

### Upgrading existing cron installations

The changes introduced in v0.0.3 also apply to upgrades from v0.0.2 directly
to v0.0.4, including installations that keep running the generator under cron.
Existing CLI option names and the public HTML, JSON and Prometheus formats are
retained. Frozen v0.0.2 output comparisons cover seven scenarios, with generated
timestamps and unordered collections normalized. This establishes compatibility
for those scenarios, not identical behavior for every existing deployment.

- Runs acquire exclusive destination/history writer locks; an overlapping run
  exits with an error. Schedule one writer and stop it before backups or upgrades.
- Each admitted server collection and the external metrics fetch have a fixed
  120-second deadline in the generator. Completed repositories survive timeouts;
  unfinished repositories become named failures. Only the service exposes a
  configurable collection deadline (1–3600 seconds).
- Output names must be canonical relative paths: use `index.html`, not
  `./index.html`. Reserved/conflicting paths and symlinked entries in the
  destination's template tree are rejected. Configuration limits are stricter.
- The state directory (by default the destination) also stores `generations/`, `committed.json`,
  `previous-committed.json` and `.writer.lock`. Generation commits must succeed
  before public files are exported, including with history and grace disabled.

Read [Compatibility and upgrading cron installations](docs/compatibility.md)
before replacing the binary. It lists the exact limits, filesystem requirements,
validation steps and rollback procedure. Moving to the service additionally
requires the [service cutover procedure](docs/service.md#cutover-and-rollback).

## Features

- Scrapes server statuses and generates a static HTML status page.
- Configurable via a JSON configuration file.
- Generates both HTML and JSON status reports.
- Keeps local JSONL history by default and renders history bars and derived
  reliability metrics.
- Generates a trends page with optional Grafana/Prometheus disk usage charts.
- Automatically populates required resources (images, fonts, CSS, JS, templates,
  etc.) into the destination directory.
- Supports local editing of resource files, and overwriting them back to the
  defaults with the `--force-resource-creation` option.
- Evaluates rules for status conditions using [Rhai](https://rhai.rs).
- Supports CVMFS, S3, and AutoDetect as backends for CVMFS servers.

## Installation

### Install or update from a prebuilt release

Prebuilt static musl Linux binaries are published on GitHub Releases for version
tags, starting with v0.0.2. The release workflow builds these targets:

- `x86_64-unknown-linux-musl`
- `aarch64-unknown-linux-musl`

These binaries no longer depend on glibc or shared libraries for compatibility.
HTTPS requests still use the system's CA certificates. CI tests both native
architectures and rejects binaries with a dynamic loader or shared-library
dependencies before packaging release and PR artifacts.

The older **v0.0.1** assets use `unknown-linux-gnu` and require **glibc 2.38
or newer**. The installer retains support for those original assets and checks
that a downloaded binary can run before replacing an existing installation.

Install or update a specific release with:

```sh
repo=EESSI/cvmfs-status-page-rust
curl -fsSL "https://raw.githubusercontent.com/$repo/v0.0.4/scripts/install.sh" \
  | sh -s -- --tag v0.0.4 --install-dir /path/to/bin
```

You can also install by version:

```sh
repo=EESSI/cvmfs-status-page-rust
curl -fsSL "https://raw.githubusercontent.com/$repo/v0.0.4/scripts/install.sh" \
  | sh -s -- --version 0.0.4 --install-dir /path/to/bin
```

The install directory is required and must be writable by the current user. The
script detects the Linux architecture, downloads the matching release asset and
`.sha256` file, verifies the checksum, installs the binary atomically, and
checks that `cvmfs-status-page-rust --version` reports the requested version.

To update an existing installation, use the same `--install-dir` and the desired
release tag or version. The installer checks the new binary before replacing the
old one; a download, checksum, or version-check failure preserves the installed
binary. Configuration, templates, resources, history, and generated output are
left in place. Running processes keep using the old binary until their next run
or restart.

### In-place updates

Starting with v0.0.3, both binaries can replace their own executable from GitHub
Releases. Running without `--tag` selects GitHub's latest stable release, including
major upgrades, and leaves the executable alone if that version is not newer:

```sh
cvmfs-status-page-rust self-update
cvmfs-status-page-rust self-update --tag v0.0.4
cvmfs-status-page-rust self-update --tag 0.0.4 --yes
```

`--tag` accepts a published semantic-version release with or without the leading
`v`, including prereleases. It installs that exact version even if it means a
downgrade or reinstall. Branches, commit hashes and unpublished tags are not
supported. Add `--yes` to skip confirmation; it is required for unattended use.
`GH_TOKEN` or `GITHUB_TOKEN` can supply GitHub API authentication, with `GH_TOKEN`
taking precedence.

Updates support Linux x86_64 and aarch64. They select the static musl archive,
except for v0.0.1's original GNU archive, require its `.sha256` checksum, and check
the downloaded executable's `--version` before replacing the installed file.
The version probe runs from a temporary copy beside the installed executable, so
`/tmp` or `TMPDIR` can be mounted `noexec`. The executable's directory must be
writable; the existing executable itself can be read-only. Staging files are
removed on success or failure. Configuration, custom templates,
resources, history and generated output remain in place. Review the release's
upgrade requirements before updating; selecting an older binary does not migrate
state back to its older format.

The service provides the same command:

```sh
cvmfs-status-server self-update
cvmfs-status-server self-update --tag v0.0.4 --yes
```

Each command replaces only the executable invoked. Restart a running service to
use its new version. The requested release must contain that executable; v0.0.2
and earlier contain only the generator. For container deployments, pull or build
the desired image and recreate the container.

Existing v0.0.2 installations need the installer or a manual installation to
obtain v0.0.3 or newer. Explicitly installing v0.0.2 or
an older release removes self-update support again.

### Manual prebuilt install

Download the release asset for your architecture from GitHub Releases:

```sh
version=0.0.4
target=x86_64-unknown-linux-musl
package="cvmfs-status-page-rust-${version}-${target}"

curl -fsSLO "https://github.com/EESSI/cvmfs-status-page-rust/releases/download/v${version}/${package}.tar.gz"
curl -fsSLO "https://github.com/EESSI/cvmfs-status-page-rust/releases/download/v${version}/${package}.tar.gz.sha256"
sha256sum -c "${package}.tar.gz.sha256"
tar -xzf "${package}.tar.gz"
install -m 0755 "${package}/cvmfs-status-page-rust" /path/to/bin/cvmfs-status-page-rust
```

To install the standalone HTTP service from the same extracted archive:

```sh
install -m 0755 "${package}/cvmfs-status-server" /path/to/bin/cvmfs-status-server
```

### Build from source

- Install [Rust](https://www.rust-lang.org/tools/install)
- `mkdir /tmp/build-dir && cd /tmp/build-dir`
- `git clone https://github.com/EESSI/cvmfs-status-page-rust`
- `cd cvmfs-status-page-rust && cargo build --release`

To reproduce a static release build on an Ubuntu/Debian host with the same CPU
architecture as the target:

```sh
sudo apt-get update
sudo apt-get install --yes musl-tools cmake
target="$(uname -m)-unknown-linux-musl"
rustup target add "$target"
env "CC_${target}=musl-gcc" cargo build --release --locked --target "$target"
sh scripts/check-static-binary.sh "target/${target}/release/cvmfs-status-page-rust"
```

Use `x86_64` or `aarch64` for the target architecture. The compiler supplied by
`musl-tools` builds for the host CPU; cross-compilation needs a matching musl
C toolchain. A plain `cargo build --release` continues to use Rust's host target.

## Configuration

Create a configuration file (e.g., config.json). See [config.json](config.json)
for an example. Server `backend_type` defaults to `AutoDetect` if omitted.
`limit_scraping_to_repositories`, `replication_grace_seconds`, `history` and
`external_metrics` also have defaults described below. Both binaries validate
configuration at startup; see the [configuration limits](docs/compatibility.md#configuration-and-upstream-validation)
when upgrading.

Note that `limit_scraping_to_repositories` controls how the scraper determines
which repositories to scrape from each server. If set to `true`, only the
repositories explicitly listed as `repositories` in the configuration will be
scraped (and `ignored_repositories` will have no meaning). If set to `false`,
the scraper will also consider repositories detected from the server itself (if
applicable), filtered by `ignored_repositories`. The default is `false`.

## Usage

Run the binary with the desired options:

```sh
./cvmfs-status-page-rust --destination /path/to/output \
  --configuration /path/to/config.json
```

### Command Line Options

```text
--destination, -d: Destination directory for the generated status page.
  Default is the current directory.
--configuration, -c: Path to the configuration file. Default is config.json.
--show-config, -s: Show the full configuration locally and exit.
--check-config: Validate configuration, rules and output paths without writing
  files or making network requests.
--state-directory: Keep editable templates, history and durable state here.
  Defaults to the destination directory.
--redact-metadata: Omit Grafana settings, the history directory and server
  contact details from status JSON and the status template.
--force-resource-creation, -f: Force overwrite of existing files.
--output-file, -o: Filename for the generated status page. Default is index.html.
--json-output-file, -j: Filename for the generated JSON status.
  Default is status.json.
--trends-output-file: Filename for the generated trends page.
  Default is trends.html.
--trends-json-output-file: Filename for the generated trends JSON.
  Default is trends.json.
--prometheus-metrics, -p: Enable Prometheus metrics generation.
```

### Example

```sh
./cvmfs-status-page-rust -d ./output -c ./config.json -o status.html -j status.json
```

For a new static site built from this checkout, use a private state directory
and serve only the public destination. Run the same command without
`--check-config` to generate the site.

```sh
./target/release/cvmfs-status-page-rust --configuration ./config.json \
  --destination ./public --state-directory ./private --redact-metadata --check-config
```

## Logging

Set the RUST_LOG environment variable to your desired log level for logging. For
example:

```sh
RUST_LOG=info ./cvmfs-status-page-rust -c config.json
```

## Resources

The generator installs missing images, fonts, CSS and scripts in the destination.
Editable templates live in the state directory under `templates/`. These resources can be
edited locally as their existence will prevent recreation. To reinstall the
shipped versions, use `--force-resource-creation`. This overwrites customizations.
Use regular files in the template tree; symlinked entries are
rejected. See [template compatibility](docs/compatibility.md#output-paths-and-custom-templates).

The stock trends page loads the bundled Chart.js only when it has samples to
plot. Existing sites keep their editable files. Remove the jsDelivr script tag
from older copies of `templates/trends.html` and keep the local `trends.js`.
Follow the [template upgrade guide](docs/compatibility.md#upgrading-history-and-templates)
for the history panel and Snapshot column.

## History and Trends

History is enabled by default and stored under `history/` inside the state
directory, which defaults to the destination for static exports. Add `"history": { "enabled": false }` to opt out. When enabled, the
generator writes `history/snapshots.jsonl`, compact daily rollups,
`history.json`, derived uptime/incident fields in `status.json`, and history
bars on the status page. Raw samples are retained for 90 days by default.

Generated public outputs include:

- `index.html` by default: the status page, configurable with `--output-file`.
- `status.json`: the current status payload, configurable with
  `--json-output-file`.
- `trends.html`: the trends page, configurable with `--trends-output-file`.
- `trends.json`: the trends page backing data, configurable with
  `--trends-json-output-file`.
- `history.json` provides full v1 history including incidents and revisions.
- `history-summary.json` supplies the built-in page with daily bars and 90-day
  uptime. Both history files require successful history processing.
- `metrics`: Prometheus-style metrics when `--prometheus-metrics` is enabled.

See [JSON outputs](docs/json-outputs.md) for the generated JSON file formats.
See [Prometheus metrics](docs/metrics.md) for the metrics file format.

### Grafana-backed disk usage metrics

Optional Grafana-backed disk usage metrics can be configured with
`external_metrics`. The token is read from the environment variable named by
`token_env`; tokens are not stored in the JSON config. If the source is
configured but unavailable, persisted history samples are used for the chart
when available.

Example `external_metrics` block (added at the top level of `config.json`):

<!-- markdownlint-disable MD013 -->

```json
"external_metrics": {
  "kind": "grafana",
  "url": "https://grafana.example.org",
  "datasource_uid": "prometheus-datasource-uid",
  "token_env": "GRAFANA_TOKEN",
  "timeout_seconds": 10,
  "stratum1_disk_usage": {
    "query": "avg(node_filesystem_size_bytes{mountpoint=\"/srv\",instance=~\"{instance_regex}\"}) - avg(node_filesystem_avail_bytes{mountpoint=\"/srv\",instance=~\"{instance_regex}\"})",
    "range_weeks": 52,
    "step": "1w",
    "instance_regex": ".*-s1\\.eessi\\.science(:[0-9]+)?"
  }
}
```

<!-- markdownlint-enable MD013 -->

Then export the token before running:

```sh
export GRAFANA_TOKEN='glsa_...'
./cvmfs-status-page-rust -d ./output -c ./config.json
```

Field reference:

- `kind`: must be `"grafana"` (currently the only supported source).
- `url`: HTTPS Grafana base URL with an optional reverse proxy path. Requests
  use a 4 MiB response limit and do not follow redirects. Plain HTTP only works
  for numeric loopback addresses, where the client bypasses proxies and never
  reads or sends the token. HTTPS requests go to
  `{url}/api/datasources/proxy/uid/{datasource_uid}/api/v1/query_range` with
  `Authorization: Bearer $token`.
- `datasource_uid`: Grafana datasource UID from the datasource URL. Use 1–40
  ASCII letters, digits, hyphens or underscores.
- `token_env`: name of the environment variable that holds the Grafana API
  token. Use a portable variable name with ASCII letters, digits or underscores.
  The first character must be a letter or underscore.
- `timeout_seconds`: per-request timeout. Defaults to `10`.
- `stratum1_disk_usage.query`: PromQL query returning bytes. The literal
  substring `{instance_regex}` is replaced with `instance_regex` before the
  query is sent.
- `stratum1_disk_usage.instance_regex`: regex matching the Stratum 1 `instance`
  label values to aggregate. Include an optional port suffix if Prometheus
  stores labels like `host:9100`.
- `stratum1_disk_usage.range_weeks`: how far back to query. Defaults to `52`.
- `stratum1_disk_usage.step`: PromQL step. Defaults to `"1w"`.

If the token env var is missing or empty, or Grafana is unreachable, the trends
page falls back to persisted history samples.

## Server Backend Types

- `CVMFS`: Requires `cvmfs/info/v1/repositories.json` to be present on the
  server. Scrape fails if it is missing.
- `S3`: Does not even attempt to fetch `cvmfs/info/v1/repositories.json`. Note
  that if any server has S3 as a backend the configuration entry repositories
  *must* be present and contain the list of repositories to be scraped (there is
  no other way to determine the list of repositories for S3 servers). Due to the
  async scraping of all servers, there is currently no support for falling back
  on repositories detected from other server types (including the Stratum0).
- `AutoDetect`: Attempts to fetch `cvmfs/info/v1/repositories.json`. An HTTP 404
  permits an S3 assumption; other errors and malformed indexes fail discovery.

For servers that are set to or detected as CVMFS, the scraper will scrape the
union of the detected and configured repositories, applying exclusions, unless
`limit_scraping_to_repositories` selects only the configured list.

Collection uses crates.io `cvmfs_server_scraper` 0.2.1. The standard
`hostname` form uses HTTP. Explicit `endpoint` values support both HTTP and HTTPS
origins with an optional port. CVMFS commonly runs over HTTP. The monitor checks
manifest structure without verifying repository signatures, so someone able to
alter HTTP traffic could change the displayed status and saved history. Use the
status page as an operational indicator. Keep client signature checks enabled.

For a site where every server supports HTTPS, set each `endpoint` to its final
`https://` origin and optionally set the top-level `require_cvmfs_https` to
`true`. The default is `false`. The offline `--check-config` command reports
the number of plain HTTP servers. This setting applies only to CVMFS collection.
Redirects are disabled. Partial repository failures remain visible alongside
successful observations, and missing publication times remain unknown. Review
the [validation, transport and output changes](docs/compatibility.md#configuration-and-upstream-validation)
when upgrading or adapting custom templates.

## Replication grace period

Stratum 1 replicas get a 10-minute grace period when their repository revision
is lower than Stratum 0's. Configure the duration in seconds at the top level of
`config.json`:

```json
"replication_grace_seconds": 600
```

Omitting the setting defaults to `600`; set it to `0` to restore immediate
revision checks. During grace, the repository counts as `OK` for server health,
status rules, and status metrics. The Stratum 1 table shows "Catching up", the
revision gap, and remaining grace time. JSON includes the same information in
`servers[].replication_details` and structured `replication_grace` fields under
`servers_enriched[].repositories[]`. Actual revisions and lag metrics are
retained.

Each S0 repository revision gets a deadline when the generator first observes
it, even when S1s are caught up or unreachable. An S1 uses the deadline of the
oldest revision it still lacks. New S0 publications never extend older
deadlines; S1 progress moves it to the next missing revision's existing
deadline.

For example, revision 101 observed at 12:00 has a 12:10 deadline, and revision
102 observed at 12:08 has a 12:18 deadline. At 12:10, an S1 still on 100 fails,
while an S1 on 101 remains within grace until 12:18. At expiry, the existing
revision-gap thresholds apply: one behind is `WARNING`; more than one is
`FAILED`.

Revisions skipped between scrapes share the first observation of the next
visible S0 revision. These times are observation times, not publication
timestamps. Scrape failures, S1s ahead of S0, sync servers, and peer comparisons
when S0 is unavailable continue to use the existing checks without grace.
Missing scrape results do not renew deadlines, and newly added S1s share the
known revision deadlines.

Revision observations are atomically saved to `replication-state.json` in the
state directory, independently of history collection. Preserve this file when
changing locations so existing deadlines carry over.
Run only one generator at a time per destination. If the state cannot be read or
saved, the generator logs a warning and uses immediate revision checks for that
run. Invalid state is preserved for inspection. Setting grace to `0` skips access
to `replication-state.json`; writer locks and generation persistence still apply.
Changes in status are visible on the next scrape.

Expired observations are compacted into a revision boundary so the state file
does not grow with the full publication history. Those revisions remain overdue
even if the grace duration is later increased. Version 1 state from earlier PR
builds migrates automatically: each repository's earliest recorded lag time is
assigned to its first S0 revision observed after migration, preserving old lag
conservatively until S1s catch up to that revision.

Custom templates using Tera 2 syntax support replication grace. To display
"Catching up" details in a copied template, apply the corresponding change from
`crates/status-presentation/templates/status.html`;
`--force-resource-creation` replaces copied templates
and resources with the bundled versions, including any local customizations.

## Condition Evaluation for Status

There are four supported status conditions that are evaluated:

- `eessi_status`: The overall status for EESSI.
- `stratum0_servers`: The status for stratum0 servers.
- `stratum1_servers`: The status for stratum1 servers.
- `sync_servers`: The status for sync servers.

Each group must occur once and contain at least one condition. Conditions pair a
`status` with a boolean [Rhai](https://rhai.rs) expression in `when`. The first
matching condition wins. A group with no match reports `FAILED`. A runtime
evaluation error logs the condition and immediately marks that group `FAILED`.

The supplied Stratum 1 policy reports `FAILED` at zero healthy replicas,
`WARNING` at one and `OK` at two or more. To flag partial loss above the
minimum, add a `DEGRADED` condition with
`stratum1_ok >= 2 && stratum1_ok < stratum1_total` before the final `OK` rule.

Both binaries compile the rules once at startup and check every condition
against an empty set of observations. Unknown names, non-boolean results and
errors such as division by zero fail startup. Guard ratios with a count check,
for example `stratum1_total > 0 && stratum1_ok * 2 >= stratum1_total`. Evaluation
has an operation budget and disables dynamic `eval`. All groups share the
variables below.

### Repository related

- `repos_out_of_sync`: The number of unique repositories out of sync across all
  servers scraped
- `repos_total`: The total number of unique repositories scraped across all
  servers

### Server counts, legacy variables

- `stratum0_servers`: The number of stratum0 servers successfully scraped with
  status OK
- `stratum1_servers`: The number of stratum1 servers successfully scraped with
  status OK
- `sync_servers`: The number of sync servers successfully scraped with status OK

### Server counts, detailed variables

- `stratum0_ok`: The number of stratum0 servers with status OK (legacy:
  `stratum0_servers`)
- `stratum0_degraded`: The number of stratum0 servers with status DEGRADED
- `stratum0_warning`: The number of stratum0 servers with status WARNING
- `stratum0_failed`: The number of stratum0 servers with status FAILED
- `stratum0_maintenance`: The number of stratum0 servers with status MAINTENANCE
- `stratum0_total`: The total number of stratum0 servers scraped (should equal
  stratum0_ok + stratum0_degraded + stratum0_warning + stratum0_failed +
  stratum0_maintenance)

- `stratum1_ok`: The number of stratum1 servers with status OK (legacy:
  `stratum1_servers`)
- `stratum1_degraded`: The number of stratum1 servers with status DEGRADED
- `stratum1_warning`: The number of stratum1 servers with status WARNING
- `stratum1_failed`: The number of stratum1 servers with status FAILED
- `stratum1_maintenance`: The number of stratum1 servers with status MAINTENANCE
- `stratum1_total`: The total number of stratum1 servers scraped (should equal
  stratum1_ok + stratum1_degraded + stratum1_warning + stratum1_failed +
  stratum1_maintenance)

- `syncserver_ok`: The number of sync servers with status OK (legacy:
  `sync_servers`)
- `syncserver_degraded`: The number of sync servers with status DEGRADED
- `syncserver_warning`: The number of sync servers with status WARNING
- `syncserver_failed`: The number of sync servers with status FAILED
- `syncserver_maintenance`: The number of sync servers with status MAINTENANCE
- `syncserver_total`: The total number of sync servers scraped (should equal
  syncserver_ok + syncserver_degraded + syncserver_warning + syncserver_failed +
  syncserver_maintenance)

Note: It's `syncserver` (no underscore and singular, like stratum0/1).

### Example of rules

Imagine these conditions for the overall status, `eessi_status`:

<!-- markdownlint-disable MD013 -->

```json
{
    "id": "eessi_status",
    "description": "EESSI status",
    "conditions": [
        {
            "status": "FAILED",
            "when": "stratum1_ok == 0"
        },
        {
            "status": "WARNING",
            "when": "stratum0_ok == 0 && stratum1_ok > 1"
        },
        {
            "status": "WARNING",
            "when": "syncserver_ok == 0 && stratum1_ok > 1"
        },
        {
            "status": "DEGRADED",
            "when": "stratum0_ok == 1 && ( stratum1_warning + stratum1_degraded + stratum1_failed ) > 0"
        },
        {
            "status": "DEGRADED",
            "when": "repos_out_of_sync > 1"
        },
        {
            "status": "OK",
            "when": "stratum0_ok > 0 && stratum1_ok > 1 && syncserver_ok > 0"
        }
    ]
}
```

<!-- markdownlint-enable MD013 -->

In this example, as the rules are applied in order, the engine will check, in
order:

1. If there are no stratum1 servers online, the status is set to `FAILED`.
2. If there are no stratum0 servers online and more than one stratum1 server,
   the status is set to `WARNING`.
3. If there are no sync servers online and more than one stratum1 server, the
   status is set to `WARNING`.
4. If the stratum0 server is online and any stratum1 server has the status
   degraded, warning, or failed, the status is set to `DEGRADED`.
5. If more than one repository is out of sync, the status is set to `DEGRADED`.
6. If there is at least one stratum0 server, more than one stratum1 server, and
   at least one sync server, the status is set to `OK`.

## Prometheus Metrics

Prometheus metrics can be enabled with the `--prometheus-metrics` option. The
metrics are exposed as the file `metrics` in the output directory and are
generated with the timestamp being the start of the application.

See [Prometheus metrics](docs/metrics.md) for the metric families, labels,
status code values, and examples.

## Release Process

Releases are created automatically by GitHub Actions when a version tag is
pushed. The release workflow verifies the tag, runs formatting, clippy, and
tests for the musl target, then builds static Linux release binaries for x86_64
and aarch64. It checks static linkage and runs each binary's `--version`, then
packages the server from each checked archive into a minimal `scratch` image.
After both native images pass the container smoke tests, the workflow publishes
their combined version tag to GHCR, followed by the GitHub Release.

1. Update `[workspace.package].version` in `Cargo.toml` and refresh `Cargo.lock`.
2. Move the relevant entries in `CHANGELOG.md` from `Unreleased` to a new
   `## [x.y.z] - YYYY-MM-DD` section.
3. Update the README with the version, date, release link, pinned installation
   examples, highlights, and any upgrade requirements.
4. Sign and commit the release changes, push them, and wait for CI to pass.
5. Create and push a matching signed tag:

   ```sh
   git tag -s vx.y.z -m "Release vx.y.z"
   git push origin vx.y.z
   ```

6. Confirm that the release contains these assets:
   - `cvmfs-status-page-rust-x.y.z-x86_64-unknown-linux-musl.tar.gz`
   - `cvmfs-status-page-rust-x.y.z-x86_64-unknown-linux-musl.tar.gz.sha256`
   - `cvmfs-status-page-rust-x.y.z-aarch64-unknown-linux-musl.tar.gz`
   - `cvmfs-status-page-rust-x.y.z-aarch64-unknown-linux-musl.tar.gz.sha256`
7. Confirm that `ghcr.io/eessi/cvmfs-status-page-rust:vx.y.z` contains both
   `linux/amd64` and `linux/arm64`. Architecture tags are `vx.y.z-amd64` and
   `vx.y.z-arm64`. On the first publication, ensure the GHCR package visibility
   is public so users can pull without authenticating.
