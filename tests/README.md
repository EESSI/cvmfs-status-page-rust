# HTML migration comparison

`test_html_output.py` runs two real generator binaries against the same loopback
HTTP fixtures and compares their status and trends HTML byte for byte. It replaces
only each generated footer timestamp, checked against that run's JSON output.
Whitespace, entity spelling, URLs, markup, and all other content must match.

The pinned reference always shows a healthy repository overview. The comparison
explicitly corrects that one indicator to failed for the unavailable and
behind-without-grace fixtures, and requires exactly one matching reference block.
All other output remains subject to the byte-for-byte comparison.

The four scenarios cover healthy servers, replicas catching up, lag with grace
disabled, and unavailable servers. Fixtures include unsorted servers and
repositories, HTML special characters, Unicode, history enabled and disabled,
Grafana capacity data, and nested output paths. Requests use a local fixture proxy;
no live CVMFS or Grafana services are contacted. Fixture assertions ensure that
equal error pages cannot pass as successful renders.

CI builds the reference from `main` commit
`bc44664b95cd2a2a9d25fa9670b6cfdfbc3dd20a`, before the dependency migration,
with its original lockfile and templates. This commit stays pinned so the comparison
continues to test Tera 1 against Tera 2 after the PR merges. Deliberate future HTML
changes must review the output differences and explicitly update the reference in
`.github/workflows/ci.yml`.

To run locally, use Python 3.11 or newer and build both checkouts with
`cargo build --locked` from their respective roots, then run from this checkout:

```sh
python3 tests/test_html_output.py \
  --reference-root /path/to/reference \
  --reference-binary /path/to/reference/target/debug/cvmfs-status-page-rust \
  --candidate-binary target/debug/cvmfs-status-page-rust
```

The test requires only Python's standard library and permission to bind a loopback
socket. Compiler checks and the existing unit tests still run separately in CI.

The comparison explicitly corrects the pinned reference's four GeoAPI indicators:
successful CVMFS scrapes keep green checks, failed scrapes show an unavailable
indicator, and both have descriptive titles and accessibility labels. It requires
exactly four matching reference cells; all other HTML remains compared verbatim.

## Opt-in live scrape comparison

Add the `live-scrape` label to a PR to compare its merged result with the exact
main/base commit recorded in the PR event. The **Live scrape comparison** workflow
captures the reference binary's public CVMFS HTTP responses once, then replays
those responses to the candidate. The candidate never refreshes a recorded
response. GeoAPI's random request nonce is normalized; the host, repository, host
ordering, and other URL components must still match.
Redirect status codes and `Location` headers are preserved, so each binary follows
the redirect chain itself. Redirect targets must use HTTP and a configured host;
HTTPS and redirects outside the configured hosts fail the comparison.

The comparison uses the base commit's `config.json` with history and external
Grafana metrics disabled. Each binary starts with fresh replication state. It
compares `status.json`, `trends.json`, and Prometheus `metrics`, normalizing only
generated timestamps and unordered collections. Manifest timestamps, revisions,
health states, metric values, and grace durations remain compared. This check
complements the deterministic HTML fixtures; it does not exercise persisted
history or authenticated Grafana sources.

Download the `live-scrape-<head-sha>-<base-sha>` artifact to inspect `diff.txt`,
the normalized reference/candidate outputs, logs, effective configuration, and
`cassette.json`. An all-failed reference scrape is an infrastructure failure,
not evidence of matching healthy output. Artifacts expire after 14 days.

For an intentional difference, inspect the artifact, then apply
`approve-output-divergence`. That event reuses the saved capture for the same head
and base commits, so it approves the reviewed data without another live scrape.
Crashes, malformed outputs, missing replay requests, and configuration changes
still fail. A new commit invalidates approval even if the label remains attached:
review the new artifact, then remove and reapply the approval label. Other label
events also require fresh approval when differences remain. To rerun a fresh live
capture, remove and reapply `live-scrape`. Removing that label disables the check.
Approval restoration skips incomplete artifacts from failed or cancelled runs,
using the newest complete comparison for the same commits. Each artifact is
checked separately so files from failed runs cannot contaminate the saved capture.

The workflow uses read-only repository permissions and the ordinary
`pull_request` event, explicitly checking out the event's merge and base SHAs.
Testing the merged result includes current main changes and makes the tooling
available to PR branches created before this workflow was added. Approval remains
bound to the exact head/base pair defining that merge.
See GitHub's [pull request event documentation][pr-events] for checkout semantics.
It needs no CVMFS or Grafana credentials. Repository maintainers should create the
two labels before using this workflow.

Run against two locally built binaries with Python 3.11 or newer:

```sh
python3 tests/live_scrape_compare.py \
  --reference-root /path/to/main \
  --reference-binary /path/to/main/target/debug/cvmfs-status-page-rust \
  --candidate-root . \
  --candidate-binary target/debug/cvmfs-status-page-rust \
  --configuration /path/to/main/config.json \
  --report-dir /tmp/live-comparison
```

To replay a saved capture, add `--cassette-in /path/to/artifact/cassette.json`.
Keep the artifact's `config.json` alongside it. `--allow-divergence` permits output
differences during an explicitly reviewed local replay. Exit codes are `0` for
equal or approved output, `2` for unapproved differences, and `1` for errors.
Captures use format version 2 to preserve redirect chains. Version 1 captures
flattened redirects and cannot be upgraded reliably; record a fresh capture
without `--cassette-in` before replaying with this version.

The deterministic tooling tests run on every PR, without public network access:

```sh
python3 tests/test_live_scrape_compare.py
```

[pr-events]: https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request

## Workspace and service verification

Use Python 3.11 or newer, with only the standard library. Run from the repository
root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
cargo build --locked
python3 tests/test_service.py
python3 tests/test_build_context.py
python3 tests/test_live_scrape_compare.py
python3 tests/test_install.py
npx --yes markdownlint-cli2@0.25.0 '**/*.md' '#target'
docker build --target production -t cvmfs-status-server:test .
python3 tests/test_container.py cvmfs-status-server:test
docker build --target musl-check -t cvmfs-status-musl-check .
```

Container smoke tests inspect the filesystem for the static server, CA bundle,
state ownership and temporary-directory permissions before exercising the service.
CI also rebuilds the production image with `--build-arg BINARY_SOURCE=prebuilt`
using a `dist/cvmfs-status-server` input with restrictive permissions to verify
that packaging makes it executable by the non-root user.
Passing `--binary dist/cvmfs-status-server` to
`test_container.py` verifies that the image contains that exact binary. Release
jobs use this path with the checksum-verified musl archive for each architecture.

The service suite runs loopback fixture servers and exercises the actual installed
binaries outside the checkout. Frozen reference provenance and exact normalization
rules are in [the fixture README](fixtures/compatibility/README.md). It also tests
GET/HEAD, ETags, private-path exclusion, failed publication and forced termination
with recovery, partial/all-failed/empty collections, repository and optional-probe
deadlines, invalid/absent timestamps, and full unsigned manifest values across
service restarts. Partial discovery must produce outage history even without an
expected repository list. Scraper 0.2 fixtures use correctly sized manifest hashes.
The suite checks opt-in redaction, ordered rule precedence, path collisions,
migration guards and writer contention across separate roots. The frozen
expected files remain unchanged. Rust tests cover cold startup, concurrent snapshots, worker
supervision and skipped slots, plus shared storage contracts and file-specific
migration, locking, permissions, corruption and interruption recovery.

Production-image builds and smoke tests run for every CI change on native amd64
and arm64 runners. Musl checks in PR and release jobs retain static binary coverage.
Release metadata selects the composition package by name rather than workspace
package order.

The workspace suite also tests self-updates against local GitHub release fixtures:
latest and explicit-tag selection, major upgrades, reinstalls, downgrades,
prereleases, archive selection, checksum verification and binary version checks.
Coverage includes read-only executables in writable directories, probing from
the installation directory, and staging-file cleanup on success and failure.
The updater fixtures keep installation paths on the test executable's filesystem,
so the updater tests can also run with `TMPDIR` on a `noexec` mount.
Failure cases assert that the installed file survives unchanged. CLI tests run
both binaries without configuration and verify maintenance help and argument
errors without contacting GitHub.

The same workspace suite covers the [generic framework](../docs/framework.md):
validated input and Rhai isolation, per-destination grace, durable outbox leases,
retry ordering, renderer/storage failures, private checkpoints and recovery.
Webhook tests exercise Slack and Mattermost payloads against loopback fixtures;
they never contact configured external destinations. `status-feed` integration
tests run outside the checkout. Build-context tests also reject dependencies from
generic crates to CVMFS collection and from storage contracts to orchestration.

## Offline history benchmark

Run `cargo build --release --locked` and `python3 -B scripts/benchmark-history.py`
from the repository root on macOS or Linux. The benchmark seeds four synthetic
hosts and three repositories in a temporary store for each sample count. It
disables network collection and includes startup, history processing, rendering,
durable commit and static export. Each JSON line reports six measurements.
The medians exclude the first run, which installs resources and creates the
first generation. Compare wall time, CPU, peak RSS and the byte counts for the
private generation, full history and history requested by the built-in page.
Filesystem flush latency can vary considerably. These timings exclude network
traffic and HTTP request handling.
