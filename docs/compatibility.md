# Compatibility and upgrading cron installations

This guide covers upgrading the static generator from **v0.0.2** or **v0.0.3** to
**v0.0.4**. The same configuration and output validation also applies to the
new HTTP service. Review these requirements before replacing either binary.

You can keep your cron job, the `cvmfs-status-page-rust` binary name and CLI option
names, and your existing static web server. Switching to `cvmfs-status-server` is
optional. Compare the [deployment options](../README.md#deployment-options), and
use the [service guide](service.md) if you want the HTTP service or Docker/Compose.

## Upgrading history and templates

Stop writers and back up the full state directory, templates, public resources
and external history before upgrading. Run the new writer with your existing
repository selection before adding or removing any repositories. Check
`history_meta` in `status.json` after this first successful publication.

- New observations record `serving_at_collection` for each server. A replica
  can still serve all required repositories while behind on revisions.
  Later changes to required names affect only future observations.
- Earlier raw rows lack that field. The first scan saves the effective required
  names in `legacy-repositories.json` beside `snapshots.jsonl`. Keep both files
  together. If different configurations produced those rows, their exact
  historical selections cannot be recovered. Existing daily counters stand.
  Finish any interrupted legacy rotation with the original selection before
  changing configuration. An inconsistent rollup stops compaction.
- New private generation directories contain `bundle.bin`, a checksummed index
  and binary bodies. Older `bundle.json` files remain readable. A change in
  renderer version requires a fresh compatible publication. Restore the
  pre-upgrade backup when rolling back.
- The generator preserves existing templates and assets. To adopt the bundled
  changes, merge `templates/status.html` and `resources/status.js` from
  `crates/status-presentation/` into your copies. Use the new Snapshot cell
  and the `data-history-summary-url` attribute. Remove the jsDelivr script
  from `templates/trends.html` and keep the local `trends.js` and
  `chart.umd.min.js`. Review service overrides the same way. If you have no
  customizations, `--force-resource-creation` reinstalls the bundled files.

## Separating static state

The static generator still defaults to
`--destination` for both public output and state. Existing commands keep their
locations. For a new static installation, store the templates and persistent
data beside the web root.

```sh
./target/release/cvmfs-status-page-rust --configuration /etc/cvmfs-status/config.json \
  --destination /srv/status/public --state-directory /srv/status/private \
  --redact-metadata --check-config
```

Run the same command without `--check-config` to publish. The offline check
validates the configuration, rule expressions and static output paths. It
does not scrape, create directories, acquire locks or render custom templates.

To separate an existing installation safely, follow these steps.

1. Stop all writers and back up the entire destination and any external history.
2. Move `templates/`, `replication-state.json`, `generations/`, `committed.json`
   and `previous-committed.json` into the private directory when present. Keep
   public resources and generated pages under the destination.
3. Move relative history stores to the same relative location under the private
   directory. This includes `history/snapshots.jsonl`, `history/daily/`,
   `legacy-repositories.json` when present, plus any `rejected-*.jsonl` files.
   Absolute paths keep their meaning. Replace
   paths such as `../archive` with an absolute path. A separate state directory
   must reside outside the public destination. Move the configuration file and
   enabled history store outside it too. Preflight checks resolved paths even
   with `--redact-metadata`. A relative `history` directory uses private state.
4. Check the proposed command offline. The generator flags leftover templates,
   replication state and relative history when their new counterparts are missing.
   It locks the destination, state and any distinct history store during a run.
5. Keep the old files out of web access, including dotfiles and backups. On
   Unix, generated public files use mode `0644`. A change in directory layout
   does not remove any copies already published or cached.

The [optional metadata filter](json-outputs.md#optional-metadata-filter) is
independent of state placement. Enable it only after checking clients and
templates for references to Grafana settings, server contacts and history paths.
Use `--show-config` for trusted local inspection of the complete configuration.

A failed history update leaves current status available without `history_meta`.
The static generator exits unsuccessfully after exporting that status. Check
`history_meta` before reading an older `history.json` file. The HTTP service
reports degraded storage and can keep publishing current observations.
Malformed JSONL rows move to private `rejected-*.jsonl` files during compaction.
Unsupported versions stop rotation. Keep the original store for diagnosis.

## What output compatibility means

The generator and HTTP service share collection, health evaluation, history and
presentation. Public HTML, `status.json`, `trends.json`, `history.json` and the
optional Prometheus `metrics` retain their normal-output formats. Partial failures,
missing publication times and wider unsigned values have the extensions described
below. Configuration stays
in `config.json`; service settings are separate and do not appear in public
`status.json.config`. Existing history JSONL/daily formats and replication state
version 2 remain readable. Version 1 replication state is migrated while
preserving the earliest observed lag.

`tests/test_service.py` compares both binaries with outputs frozen from the
original v0.0.2 binary at commit `a6dfd0ed365a5188f1458b446cd61bbf0c91d1ea`.
The seven scenarios cover healthy and unavailable servers, catching up,
lag with grace disabled, expired grace, Grafana history fallback and custom
templates. They also exercise history enabled/disabled and nested output paths.

Comparisons normalize generated timestamps, calendar dates relative to the
evaluation day and selected unordered collections. Health, revisions, upstream
timestamps, counts, values, configuration, URLs and HTML markup are still compared.
The tests account explicitly for the loopback Grafana address and a corrected
measurement timestamp. The fixture no longer expects a second, synthetic copy
of the same sample at publication time. The comparison also checks the exact
changes to the Snapshot indicator, local chart loading, summary URL and
unreachable sample rule.
See the [fixture provenance and normalization rules](../tests/fixtures/compatibility/README.md)
and [verification instructions](../tests/README.md#workspace-and-service-verification).
This is evidence for the covered output contract, not a guarantee of byte-for-byte
identity across live runs, every custom template, every stored history or every
deployment. The operational differences below can prevent a run or change its
reported data. Public format compatibility does not imply complete drop-in
compatibility.

## Changes affecting cron users

### One writer per destination and history directory

Both binaries acquire an exclusive `.writer.lock` for their state root. For the
static generator, that root is `--destination`. Enabled history acquires another
lock when its directory is distinct, including an absolute history directory
shared by different destinations.

A competing run exits with an error; it does not wait or queue. Avoid overlapping
cron/timer runs and never run the generator and service against shared state.
Older binaries do not acquire these locks, so stop old writers before upgrading.
Locks are released when the process exits. The lock file may remain; do not delete
it to bypass a running writer.

### Collection deadline

The static generator imposes a **120-second deadline on each admitted server
collection** and on the external metrics fetch. Collection uses one shared scraper
with at most eight servers, four repository jobs per server and 32 HTTP requests
active at once. A queued server's deadline starts when admitted. Completed
repositories survive the deadline; unfinished repositories are named failures.
A timeout during discovery fails the server. Optional contact/GeoAPI timeouts
preserve repository health. Unavailable external metrics use the existing history
fallback when available.

There is no generator CLI option to change this deadline. The HTTP service has
`--collection-deadline-seconds`, defaulting to 120 and accepting **1–3600 seconds**
(previously up to 86400 in earlier development builds). Reduce larger settings before
upgrading. Grafana's configured
`timeout_seconds` still applies within that outer deadline. Rendering, persistence
and export are additional work, and servers beyond the first eight queue for
admission, so 120 seconds is not a maximum process runtime;
a cron job scheduled every two minutes can still overlap.

### Output paths and custom templates

The four output filename options now use the same public-path validation as the
HTTP service. Nested paths such as `status/index.html` remain supported.

- Use `index.html` instead of `./index.html`, and `status/index.html` instead of
  `status//index.html`. Absolute paths, empty path components, `.`/`..` components
  and components beginning with `.` are rejected.
- Control characters and `\`, `?`, `#`, `%`, `:`, `{` and `}` are rejected.
- Private top-level names such as `templates`, `history`, `generations`,
  `config.json`, `service.json`, `replication-state.json` and `committed.json`
  are reserved. Generated paths must not duplicate or nest under one another,
  collide with bundled resources, or conflict with `history.json`, `history-summary.json` or `metrics`,
  even when history or metrics are disabled.

These restrictions concern public output names, not the filesystem paths passed
to `--destination` or `--configuration`; absolute paths for those remain useful
in cron jobs.

The generator still loads templates from `DESTINATION/templates/` and preserves
custom resources. Symlinked files or subdirectories inside that template tree
now cause startup to fail. Replace them with regular files/directories before
upgrading. HTML templates in nested directories are now loaded too; keep unused
template backups outside the tree. `--force-resource-creation` overwrites the
bundled template/resource names with defaults and can destroy customizations.
For the service, overrides use separate `templates/` and `resources/` directories
and are loaded at startup; restart to apply edits.

### Configuration and upstream validation

Both binaries validate the configuration before collecting data. These limits
apply even to configured history settings when history is disabled:

| Setting | Accepted value |
| --- | --- |
| `history.retention_days_raw` | Integer from 0 through 36500 |
| `history.retention_days_daily` | Integer from 0 through 36500 |
| `history.bucket_window_days` | Integer from 1 through 36500 |
| `external_metrics.timeout_seconds` | Integer from 1 through 86400, when Grafana is configured |
| `external_metrics.stratum1_disk_usage.range_weeks` | Integer from 1 through 5200, when Grafana is configured |

All four rule IDs must appear exactly once with nonempty conditions. The
required IDs are `eessi_status`, `stratum0_servers`, `stratum1_servers` and
`sync_servers`. Both binaries check [every expression](../README.md#condition-evaluation-for-status)
at startup. Authenticated Grafana requests require HTTPS. Explicit S3 servers require a nonempty
effective repository selection after exclusions. With
`limit_scraping_to_repositories: true`, exclusions do not affect selection.
Existing defaults satisfy these limits. Previously
accepted out-of-range settings now fail at startup, including with `--show-config`.

The crates.io `cvmfs_server_scraper` 0.1.0 migration adds these checks and transport
changes. Review configuration and upstream responses before upgrading:

- Legacy `hostname` entries remain supported and retain that shape in
  `--show-config` and public JSON. They use HTTP. HTTP is supported for CVMFS
  and `--check-config` reports the number of HTTP origins. Alternatively specify an
  `endpoint`, such as `https://stratum1.example.org:8443`, with no credentials,
  base path, query or fragment. Use exactly one address field. Endpoints support
  DNS names and IPv4; IPv6 cannot yet be represented in this application's
  history/public identity. Hostnames are canonicalized to lowercase and must be
  unique even across different schemes, ports or server types. Legacy hostnames
  now follow ASCII DNS limits (253 bytes total, 63 per label); use IDNA/punycode
  for international names or an endpoint that normalizes them. Update consumers
  that key on the old spelling. Existing history under a mixed-case or Unicode
  spelling stays under that old identity; new observations use the canonical
  name and start a separate history series.
- To require HTTPS throughout CVMFS collection, set `require_cvmfs_https` to
  `true` and give every server an explicit HTTPS endpoint. This setting
  defaults to `false`. The monitor does not authenticate manifest signatures.
  HTTP observations and derived history depend on the integrity of the network.
- Repository names must be 1–255 ASCII letters, digits, dots, underscores or
  hyphens, without empty dot-separated components. Configured names, including
  ignored names, are checked at startup; at most 10000 configured names are
  accepted. Discovery is also limited to 10000 repositories per server.
- Redirects are disabled. Point `endpoint` at the final HTTP(S) origin or fix the
  upstream configuration. AutoDetect assumes S3 only on an index **HTTP 404**;
  timeouts, other HTTP errors and malformed indexes fail discovery.
- HTTP connect/read/whole-request timeouts are 5/10/30 seconds, within the server
  deadline. Response caps are 2 MiB for indexes, 256 KiB for metadata/status,
  1 MiB for manifests and 16 KiB for GeoAPI. These limits and concurrency defaults
  are not exposed as application settings.
- Manifests use validated hashes, unsigned numbers and repository-name binding.
  Malformed data, mismatched names and unrepresentable publication timestamps
  fail the individual repository. Binary signature bytes are preserved by the
  parser, but signatures are not cryptographically verified. GeoAPI responses
  must be valid permutations; malformed responses show unavailable.

### Partial results and optional publication times

Successful repositories remain visible when another selected repository fails.
The server and affected repository overview report `FAILED`; availability history
counts the sample as an outage even when discovery has no configured expected
list. HTML shows named unavailable repositories. Public `servers` and
`servers_enriched` entries add a nonempty `failed_repositories` array of
`{name, error}` objects, and raw history adds the failed names. Prometheus adds
`repo_scrape_failed{type,server,repository} 1` only for failed repository scrapes.
Failures before repository selection still produce a failed server without named
repository results. Empty selections and all-failed selections remain failed.
Optional contact or GeoAPI failures do not fail successful repositories.

Revision and catalogue-size values now retain the full `u64` range throughout
evaluation, JSON and persistence; TTLs retain `u32`. Metrics remain floating point,
so very large integers have the usual Prometheus precision limits. Consumers of
JSON should likewise avoid narrowing these values to signed 32-bit integers.
An absent manifest `T` field is valid: enriched repository `timestamp` and raw
history `ts` become `null`, timestamp metrics are omitted, and lag calculations
use only known timestamp pairs. Revision comparisons and grace still operate.
Update custom templates and JSON consumers to accept nullable publication times
and optional failure arrays; no failures or zero timestamps are fabricated.

Existing history and replication state remain readable. Older binaries may not
read newly recorded null timestamps or revisions above their signed range, and
may ignore partial-failure information. Restore the complete pre-upgrade state
backup when rolling back, as described below.

### Destination storage and publication

The generator persists complete generations in its state directory before
exporting public files. In addition to existing templates, resources, history
and replication state, expect:

- `.writer.lock` in the destination, and in a distinct enabled history directory.
- `generations/` containing private generation bundles.
- `committed.json` and `previous-committed.json` identifying committed generations.

Two committed generations are retained; incomplete staging is cleaned up after
a successful commit. Bundles include public assets as well as generated output,
so allow additional disk space and writes. These files are required even with
history disabled and `replication_grace_seconds` set to `0`.

The destination must be writable by the generator account and support advisory
locks, atomic rename and directory `fsync`. Use local persistent storage; shared
network filesystems and multiple active writers are unsupported. Internal files
use owner-only permissions; exported public files use mode `0644` on Unix. Static
web-server access rules should expose public artifacts and resources while keeping
templates, raw history, replication state and the new internal files private.
The HTTP service instead uses a separate private state directory and serves only
registered public artifacts.

Failure to commit a generation aborts the run before public export. History and
replication observations may already have been saved. Export then replaces public
files individually: it is not an atomic replacement of the whole static site,
and an export failure can leave a mixture of old and new files. The HTTP service
publishes a complete in-memory bundle only after a successful commit.

## Upgrade while keeping cron

1. Stop the scheduled job and wait for active generators to exit. Save the old
   binary and back up the configuration, complete destination, custom templates
   and resources, plus any history directory outside the destination.
2. Extract the v0.0.4 release archive using the [manual installation steps](../README.md#manual-prebuilt-install),
   or build the candidate with `cargo build --release --locked`. Run the candidate with the
   usual destination, state and configuration options plus `--check-config`.
   This checks configuration and output paths offline. It does not exercise
   template rendering, writes or network access.
3. Review the cron command's output names, template symlinks, configuration limits,
   storage permissions/capacity and schedule against the changes above. Preserve
   the destination and history paths so replication grace and history continue.
4. Run the candidate once with your normal options against a copy of the backed-up
   destination. If history uses an absolute path, copy that history too and point
   a test configuration at the copy. Inspect exit status, logs, HTML, JSON,
   Prometheus metrics and custom resources. Live scrapes can differ; compare
   schemas, URLs and expected behavior rather than demanding identical timestamps
   or live values. Check whether collection completes within the deadline.
5. Install the candidate, run it once against the original destination with cron
   still stopped, and verify the generated site through the existing web server.
   Resume the schedule with one writer and enough time between runs.

To roll back, stop the new writer and restore the saved binary, configuration,
destination and any external history directory together before restarting cron.
Restoring the backup also restores the matching state formats and customizations;
it discards observations collected after the backup. Do not depend on an older
binary understanding every state change made by the new version.

Moving to the HTTP service additionally changes state paths, template/resource
override layout and traffic routing. Follow the [service cutover and rollback
procedure](service.md#cutover-and-rollback); replacing the binary alone does not
perform that migration.
