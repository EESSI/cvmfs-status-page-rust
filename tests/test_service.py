"""Standard-library acceptance tests for generator, frozen reference and HTTP parity."""

import argparse
from contextlib import contextmanager
from dataclasses import replace
from datetime import datetime, timezone
from html import unescape
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener

from live_scrape_compare import normalize_json, normalize_metrics
import test_html_output as html_fixture
from test_html_output import FixtureHandler, FixtureServer, SCENARIOS

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures/compatibility"
GENERATOR = ROOT / "target/debug/cvmfs-status-page-rust"
SERVICE = ROOT / "target/debug/cvmfs-status-server"
OPENER = build_opener(ProxyHandler({}))
SEED_TS = int(time.time()) // 86400 * 86400 - 86400
SCENARIOS = (*SCENARIOS, replace(SCENARIOS[2], name="expired_grace", grace_seconds=1),
             replace(SCENARIOS[1], name="grafana_fallback"),
             replace(SCENARIOS[0], name="custom_template", nested=True))


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request(base, path, method="GET", headers=None):
    req = Request(f"{base}/{path}", method=method, headers=headers or {})
    try:
        response = OPENER.open(req, timeout=5)
    except HTTPError as error:
        response = error
    with response:
        return response.status, response.headers, response.read()


@contextmanager
def upstream(scenario, delay=0, response=None):
    class Handler(FixtureHandler):
        def fixture_response(self, host, path):
            result = super().fixture_response(host, path)
            return response(host, path, result) if response else result

        def do_GET(self):
            if delay:
                time.sleep(delay)
            try:
                super().do_GET()
            except (BrokenPipeError, ConnectionResetError):
                pass
    with FixtureServer(("127.0.0.1", 0), Handler) as server:
        server.scenario = scenario
        server.unexpected = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        env = {k: v for k, v in os.environ.items() if not k.lower().endswith("_proxy")}
        env.update(http_proxy=f"http://127.0.0.1:{server.server_port}", no_proxy="",
                   HTML_COMPARISON_TOKEN="fixture")
        if scenario.name == "grafana_fallback":
            env.pop("HTML_COMPARISON_TOKEN")
        try:
            yield env
            if server.unexpected:
                raise AssertionError(server.unexpected)
        finally:
            server.shutdown()
            thread.join()


def paths(scenario):
    return ("status/index.html" if scenario.nested else "index.html",
            "capacity/trends.html" if scenario.nested else "trends.html")


def seed(root, scenario):
    root.mkdir(parents=True, exist_ok=True)
    if scenario.name == "expired_grace":
        (root / "replication-state.json").write_text(json.dumps({
            "version": 2, "repositories": {name: {"expired_through": 12, "revisions": {}}
                                              for name in ("alpha.test", "zeta.test")}}))
    if scenario.name == "grafana_fallback":
        history = root / "history"
        history.mkdir()
        # Seed one historical sample at the previous UTC midnight.
        (history / "snapshots.jsonl").write_text(json.dumps({
            "v": 1, "t": SEED_TS, "run_duration_ms": 1, "overall": "OK",
            "categories": {}, "servers": {}, "ext": {"s1_disk_bytes": 1048576}}) + "\n")


def config_file(root, scenario, metrics_url="http://metrics.test"):
    config = html_fixture.HtmlOutputComparison().configuration(scenario, metrics_url)
    path = root / "config.json"
    path.write_text(json.dumps(config))
    return path


def custom(root):
    (root / "templates").mkdir(parents=True, exist_ok=True)
    (root / "templates/_header.html").write_text("<header>Local template {{ title }}</header>")


def run_generator(binary, root, scenario, env):
    destination = root / "output"
    seed(destination, scenario)
    if scenario.name == "custom_template":
        custom(destination)
    status, trends = paths(scenario)
    # The pre-extraction reference used a proxy hostname. The current binaries
    # permit plain HTTP only for a direct unauthenticated loopback connection.
    metrics_url = env["http_proxy"] if binary == GENERATOR else "http://metrics.test"
    subprocess.run([str(binary), "--configuration", str(config_file(root, scenario, metrics_url)),
                    "--destination", str(destination), "--output-file", status,
                    "--trends-output-file", trends, "--prometheus-metrics"],
                   env=env, cwd=root, check=True, capture_output=True, timeout=40)
    names = [status, trends, "status.json", "trends.json", "metrics"]
    if scenario.history:
        names.append("history.json")
    return {name: (destination / name).read_bytes() for name in names}


def normalized(artifacts):
    status = json.loads(artifacts["status.json"])
    trends = json.loads(artifacts["trends.json"])
    result = {}
    sample_ts = status.get("history_meta", {}).get("latest_snapshot")
    for name, data in artifacts.items():
        if name.endswith(".html"):
            text = data.decode()
            for timestamp in (status["last_update"], trends["generated_at"]):
                text = text.replace(f"Last updated {timestamp} |", "Last updated <GENERATED_AT> |")
            result[name] = text
        elif name == "metrics":
            result[name] = normalize_metrics(data.decode())
        else:
            value = normalize_json(json.loads(data))
            if name == "status.json":
                for server in value.get("servers_enriched", []):
                    if sample_ts is not None and server.get("uptime", {}).get("last_ok_at") == sample_ts:
                        server["uptime"]["last_ok_at"] = "<CURRENT_SAMPLE>"
            if name == "status.json" and "history_meta" in value:
                # These timestamps describe the newly recorded sample, not upstream facts.
                meta = value["history_meta"]
                meta["latest_snapshot"] = "<CURRENT_SAMPLE>"
                if meta.get("earliest_snapshot") == SEED_TS:
                    meta["earliest_snapshot"] = "<HISTORICAL_SAMPLE>"
                if meta["snapshots_raw"] == 1:
                    meta["earliest_snapshot"] = "<CURRENT_SAMPLE>"
            if name == "trends.json" and "external_metrics" in value:
                ext = value["external_metrics"]
                if sample_ts is not None:
                    if ext.get("sampled_at") == sample_ts:
                        ext["sampled_at"] = "<CURRENT_SAMPLE>"
                    for point in ext["stratum1_disk_usage"]["series"]:
                        if point["t"] == sample_ts:
                            point["t"] = "<CURRENT_SAMPLE>"
                if ext["fallback_from_history"]:
                    if ext.get("sampled_at") == SEED_TS:
                        ext["sampled_at"] = "<HISTORICAL_SAMPLE>"
                    for point in ext["stratum1_disk_usage"]["series"]:
                        if point["t"] == SEED_TS:
                            point["t"] = "<HISTORICAL_SAMPLE>"
                if "fetched_at" in ext:
                    ext["fetched_at"] = "<FETCH_TIME>"
            if name == "history.json":
                # Calendar buckets are relative to the evaluation date; keep offsets,
                # values and source revision timestamps intact.
                today = datetime.fromtimestamp(json.loads(data)["generated_at"], timezone.utc).date()
                for repo in value["repositories"].values():
                    for point in repo["revision_series"]:
                        if sample_ts is not None and point["t"] == sample_ts:
                            point["t"] = "<CURRENT_SAMPLE>"
                for server in value["servers"].values():
                    if sample_ts is not None and server["uptime"].get("last_ok_at") == sample_ts:
                        server["uptime"]["last_ok_at"] = "<CURRENT_SAMPLE>"
                    for bar in server["bars"]:
                        bar["d"] = f"day:{(datetime.fromisoformat(bar['d']).date() - today).days}"
                    for incident in server["incidents_90d"]:
                        for field in ("start", "end"):
                            if incident.get(field) == json.loads(data)["generated_at"]:
                                incident[field] = "<CURRENT_SAMPLE>"
            result[name] = value
    return result


class RunningService:
    def __init__(self, root, scenario, env, *, interval=86400, deadline=5, extra=()):
        self.root = root
        self.public = f"http://127.0.0.1:{port()}"
        self.ops = f"http://127.0.0.1:{port()}"
        status, trends = paths(scenario)
        self.log = (root / "service.log").open("wb")
        args = [str(SERVICE), "--configuration", str(root / "config.json"),
                "--state-directory", str(root / "state"), "--public-address", self.public[7:],
                "--operational-address", self.ops[7:], "--interval-seconds", str(interval),
                "--collection-deadline-seconds", str(deadline), "--shutdown-grace-seconds", "2",
                "--output-file", status, "--trends-output-file", trends, "--prometheus-metrics"]
        if scenario.name == "custom_template":
            args += ["--override-directory", str(root / "overrides")]
        self.process = subprocess.Popen(args + list(extra), cwd=root, env=env,
                                        stdout=self.log, stderr=subprocess.STDOUT)

    def wait(self, predicate=None):
        limit = time.monotonic() + 20
        while time.monotonic() < limit:
            if self.process.poll() is not None:
                raise AssertionError((self.root / "service.log").read_text())
            try:
                response = request(self.ops, "diagnostics")
                diagnostics = json.loads(response[2])
                if predicate(diagnostics) if predicate else diagnostics["ready"]:
                    return diagnostics
            except (URLError, TimeoutError, ConnectionError):
                pass
            time.sleep(0.03)
        raise AssertionError("service not ready: " + (self.root / "service.log").read_text())

    def stop(self, force=False):
        if self.process.poll() is None:
            self.process.send_signal(signal.SIGKILL if force else signal.SIGTERM)
            self.process.wait(timeout=8)
        self.log.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stop()


class GeneratorSafety(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "web"
        self.config = html_fixture.HtmlOutputComparison().configuration(SCENARIOS[0])
        self.config.update(servers=[], history={"enabled": True})

    def generate(self, *options):
        config = self.root / "settings.json"
        config.write_text(json.dumps(self.config))
        return subprocess.run(
            [str(GENERATOR), "-c", str(config), "-d", str(self.out), *options],
            cwd=self.root, capture_output=True, text=True, timeout=10,
        )

    def test_separate_state_keeps_private_inputs_outside_the_destination(self):
        state = self.root / "private"
        options = ("--check-config", "--state-directory", str(state), "--redact-metadata")
        self.config["history"]["directory"] = str(self.out / "raw")
        blocked = self.generate(*options)
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("move history outside", blocked.stderr)
        self.assertFalse(self.out.exists())
        self.config["history"]["directory"] = str(self.root / "sibling")
        self.assertEqual(self.generate(*options).returncode, 0)
        self.out.mkdir()
        settings = self.out / "settings.json"
        settings.write_text(json.dumps(self.config))
        blocked = subprocess.run([str(GENERATOR), "-c", str(settings), "-d", str(self.out), *options],
                                 cwd=self.root, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("move the configuration", blocked.stderr)
        self.assertFalse(state.exists())

    def test_preflight_before_writes(self):
        self.config["history"]["directory"] = "archive/raw"
        for name in ("index.html/sub", "Trends.html", "archive", "archive/raw/snapshots.jsonl",
                     "previous-committed.json", "templates/_header.html", "metrics", "history.json", "history-summary.json",
                     "status.css", "status.css/sub", "webfonts/fa-solid-900.woff2"):
            with self.subTest(name=name):
                self.assertNotEqual(self.generate("-j", name, "-f").returncode, 0)
                self.assertFalse(self.out.exists())
        self.assertEqual(self.generate("-j", "status/data.json", "--check-config").returncode, 0)
        self.assertFalse(self.out.exists())
        self.out.mkdir()
        settings = self.out / "custom.json"
        settings.write_text(json.dumps(self.config))
        result = subprocess.run([str(GENERATOR), "-c", str(settings), "-d", str(self.out),
                                 "-j", "custom.json"], cwd=self.root, capture_output=True, timeout=10)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(json.loads(settings.read_text()), self.config)
        (self.out / "webfonts").symlink_to(self.root, target_is_directory=True)
        self.assertNotEqual(self.generate("-f").returncode, 0)
        self.assertFalse((self.out / ".writer.lock").exists())
        self.assertFalse((self.root / "fa-solid-900.woff2").exists())

    def test_bad_settings_and_late_rule_fail_before_writing(self):
        self.config["external_metrics"] = html_fixture.HtmlOutputComparison().configuration(
            SCENARIOS[1], "http://grafana.example.org")["external_metrics"]
        invalid = self.generate("--check-config")
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("HTTPS", invalid.stderr)
        self.config["external_metrics"] = None
        self.config["rules"][0]["conditions"][-1]["when"] = "undefined_variable > 0"
        invalid = self.generate()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn(self.config["rules"][0]["id"], invalid.stderr)
        self.assertFalse(self.out.exists())

    def test_history_can_share_the_state_root_without_losing_its_files(self):
        self.config["history"]["directory"] = "."
        result = self.generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        log = self.out / "snapshots.jsonl"
        original = log.read_bytes()
        self.config["history"]["enabled"] = False
        for path in ("snapshots.jsonl", "daily/file.json"):
            self.assertNotEqual(self.generate("-j", path).returncode, 0)
        self.assertEqual(log.read_bytes(), original)

    def test_separate_state_and_migration_guard(self):
        state = self.root / "private"
        separate = ["--state-directory", str(state)]
        self.assertEqual(self.generate(*separate, "--check-config").returncode, 0)
        self.assertFalse(state.exists())
        published = self.generate(*separate, "--redact-metadata")
        self.assertEqual(published.returncode, 0, published.stderr)
        for name in ("templates/status.html", "history/snapshots.jsonl", "committed.json",
                     "generations", "replication-state.json"):
            self.assertTrue((state / name).exists(), name)
            self.assertFalse((self.out / name).exists(), name)
        for name in ("history.json", "index.html", "status.json", "status.css", "chart.umd.min.js"):
            self.assertTrue((self.out / name).is_file(), name)
        self.assertNotIn("directory", json.loads((self.out / "status.json").read_text())["config"]["history"])
        self.out = self.root / "legacy"
        old = self.out / "history/snapshots.jsonl"
        old.parent.mkdir(parents=True)
        old.write_text("existing history")
        migration = self.generate("--state-directory", "fresh")
        self.assertNotEqual(migration.returncode, 0)
        self.assertIn("move history", migration.stderr)
        self.assertEqual(old.read_text(), "existing history")
        self.assertFalse((self.root / "fresh").exists())

    def test_unreadable_history_keeps_current_status_and_reports_failure(self):
        store = self.out / "history"
        store.mkdir(parents=True)
        (store / "snapshots.jsonl").write_text('{"v":999}\n')
        result = self.generate()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("without history", result.stderr)
        self.assertNotIn("history_meta", json.loads((self.out / "status.json").read_text()))
        self.assertNotIn("history-bars", (self.out / "index.html").read_text())
        self.assertTrue((store / "snapshots.jsonl").read_text().startswith('{"v":999}'))


class ServiceAcceptance(unittest.TestCase):
    def test_rotation_and_storage_errors_have_distinct_diagnostics(self):
        scenario = replace(SCENARIOS[0], history=True)
        for mode in ("normal", "quarantine", "append_error"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
                root = Path(tmp)
                path = config_file(root, scenario)
                cfg = json.loads(path.read_text())
                cfg["history"]["retention_days_raw"] = 1
                path.write_text(json.dumps(cfg))
                log = root / "state/history/snapshots.jsonl"
                log.parent.mkdir(parents=True)
                if mode == "append_error":
                    log.mkdir()
                else:
                    row = dict(v=1, t=SEED_TS - 86400, run_duration_ms=1, overall="OK",
                               categories={}, servers={"old.test": dict(type="stratum1", s="FAILED", repos={})})
                    log.write_text(json.dumps(row) + "\n" + ("truncated" if mode == "quarantine" else ""))
                with RunningService(root, scenario, env) as service:
                    runtime = service.wait(lambda d: d["runtime"]["last_publication"] is not None)["runtime"]
                    self.assertEqual(runtime["storage_degraded"], mode != "normal")
                    self.assertEqual(runtime["failures"], 0)
                    status = json.loads(request(service.public, "status.json")[2])
                    if mode == "append_error":
                        self.assertNotIn("history_meta", status)
                    else:
                        self.assertEqual(status["history_meta"]["snapshots_daily"], 1)

    def test_generator_excludes_competing_writers_across_roots(self):
        scenario = replace(SCENARIOS[0], history=True)
        started, release = threading.Event(), threading.Event()

        def hold_scrape(host, path, result):
            started.set()
            release.wait(timeout=15)
            return result

        with tempfile.TemporaryDirectory() as tmp, upstream(scenario, response=hold_scrape) as env:
            root = Path(tmp)
            cfg = config_file(root, scenario)
            config = json.loads(cfg.read_text())
            config["history"]["directory"] = str(root / "shared")
            cfg.write_text(json.dumps(config))

            def command(web, state):
                return [str(GENERATOR), "-c", str(cfg), "-d", web, "--state-directory", state]

            with subprocess.Popen(command("web", "state"), env=env, cwd=root,
                                  stderr=subprocess.PIPE, text=True) as writer:
                try:
                    self.assertTrue(started.wait(5))
                    for web, state, conflict in (("web", "other", "web"),
                                                 ("second", "state", "state"),
                                                 ("third", "other", "shared")):
                        loser = subprocess.run(command(web, state), cwd=root, env=env,
                                               timeout=5, capture_output=True, text=True)
                        self.assertNotEqual(loser.returncode, 0)
                        self.assertIn("writer already owned", loser.stderr)
                        self.assertIn(f"{conflict}/.writer.lock", loser.stderr)
                finally:
                    release.set()
                _, error = writer.communicate(timeout=15)
                self.assertEqual(writer.returncode, 0, error)
            self.assertEqual(len((root / "shared/snapshots.jsonl").read_text().splitlines()), 1)

    def test_opt_in_redaction_preserves_rules_and_server_facts(self):
        scenario = SCENARIOS[1]

        def contact(host, path, result):
            if path.endswith("/meta.json"):
                result[1]["custom"] = {"sensitive": "private field"}
            if path.endswith("/repositories.json"):
                result[1].update(os_id="fixture", os_version_id="42", os_pretty_name="Fixture Linux",
                                 cvmfs_version="2.11.3", last_geodb_update="Tue Jun 18 13:40:04 UTC 2024")
            return result

        with tempfile.TemporaryDirectory() as tmp, upstream(scenario, response=contact) as env:
            root = Path(tmp)
            path = config_file(root, scenario, env["http_proxy"])
            cfg = json.loads(path.read_text())
            cfg["history"]["directory"] = "private-store"
            cfg["rules"][0]["conditions"][:0] = [
                {"status": "WARNING", "when": "stratum1_ok > 0"},
                {"status": "FAILED", "when": "true"},
            ]
            path.write_text(json.dumps(cfg))
            subprocess.run([str(GENERATOR), "-c", str(path), "-d", str(root / "web"),
                            "--redact-metadata", "--state-directory", str(root / "internal")],
                           cwd=root, env=env, check=True, timeout=20)
            with RunningService(root, scenario, env, extra=["--redact-metadata"]) as service:
                service.wait()
                for body in [(root / "web/status.json").read_bytes(), request(service.public, "status.json")[2]]:
                    for private in (b"private-store", b"fixture_bytes", b"HTML_COMPARISON_TOKEN",
                                    b"private field", b"admin@example.test", b"Fixture admin"):
                        self.assertNotIn(private, body)
                    status = json.loads(body)
                    config = status["config"]
                    self.assertEqual(config["rules"], cfg["rules"])
                    self.assertEqual(status["stratum1"]["status"], "WARNING")
                    for key in ("servers", "repositories", "ignored_repositories",
                                "limit_scraping_to_repositories", "replication_grace_seconds"):
                        self.assertEqual(config[key], cfg[key])
                    self.assertNotIn("external_metrics", config)
                    self.assertNotIn("directory", config["history"])
                    self.assertEqual(config["history"]["bucket_window_days"], 90)
                    for server in status["servers"]:
                        metadata = server["metadata"]
                        self.assertEqual(metadata["organisation"], "EESSI")
                        self.assertEqual(metadata["os_id"], "fixture")
                        self.assertEqual(metadata["cvmfs_version"], "2.11.3")
                        self.assertTrue(metadata["last_geodb_update"])
                trends = json.loads(request(service.public, "trends.json")[2])
                self.assertFalse(trends["external_metrics"]["fallback_from_history"])

    def test_partial_repository_failures_survive_through_publication(self):
        scenario = replace(SCENARIOS[0], history=True)
        for failure in ("http", "deadline", "timestamp", "all"):
            with self.subTest(failure=failure):
                def respond(host, path, result):
                    affected = path.endswith("/.cvmfspublished") and (
                        "/alpha.test/" in path or failure == "all")
                    if host == "alpha.s1.test" and affected:
                        if failure == "deadline":
                            time.sleep(2)
                        elif failure == "timestamp":
                            return 200, result[1].replace("T1781740800", "T18446744073709551615")
                        else:
                            return 503, "Repository unavailable"
                    return result

                with tempfile.TemporaryDirectory() as tmp, upstream(scenario, response=respond) as env:
                    root = Path(tmp)
                    path = config_file(root, scenario)
                    # Exercise discovery without an expected-repositories list: a
                    # surviving repo must not make availability appear healthy.
                    config = json.loads(path.read_text())
                    config.update(repositories=[], limit_scraping_to_repositories=False)
                    path.write_text(json.dumps(config))
                    with RunningService(root, scenario, env, deadline=1) as service:
                        service.wait()
                        status = json.loads(request(service.public, "status.json")[2])
                        server = next(s for s in status["servers_enriched"] if s["hostname"] == "alpha.s1.test")
                        expected = ["alpha.test", "zeta.test"] if failure == "all" else ["alpha.test"]
                        self.assertEqual(server["status"], "FAILED")
                        self.assertEqual([r["name"] for r in server["failed_repositories"]], expected)
                        self.assertTrue(all(r["error"] for r in server["failed_repositories"]))
                        self.assertEqual([r["name"] for r in server["repositories"]],
                                         [] if failure == "all" else ["zeta.test"])
                        repo = next(r for r in status["repositories_enriched"] if r["name"] == "alpha.test")
                        self.assertEqual(repo["status"], "FAILED")
                        self.assertEqual(server["uptime"]["pct_90d"], 0)
                        history = json.loads(request(service.public, "history.json")[2])
                        self.assertEqual(history["servers"]["alpha.s1.test"]["bars"][-1]["s"], "FAILED")
                        self.assertIn(b"alpha.test: Unavailable", request(service.public, "index.html")[2])
                        metrics = request(service.public, "metrics")[2].decode()
                        self.assertIn('repo_scrape_failed{type="stratum1",server="alpha.s1.test",repository="alpha.test"} 1', metrics)
                    raw = json.loads((root / "state/history/snapshots.jsonl").read_text().splitlines()[-1])
                    self.assertEqual(raw["servers"]["alpha.s1.test"]["failed_repositories"], expected)
                    self.assertEqual(raw["servers"]["alpha.s1.test"]["serving_at_collection"], "FAILED")

    def test_optional_probe_deadline_keeps_repositories_and_recovers(self):
        scenario = SCENARIOS[0]
        release_probes = threading.Event()
        contact_requested = threading.Event()
        geoapi_requested = threading.Event()

        def respond(host, path, result):
            if path.endswith("/meta.json") or "/api/v1.0/geo/" in path:
                if host == "alpha.s1.test":
                    (contact_requested if path.endswith("/meta.json") else geoapi_requested).set()
                # Hold only optional probes until the timed-out generation is
                # inspected. Always release them during cleanup, even on failure.
                release_probes.wait()
            return result

        with tempfile.TemporaryDirectory() as tmp, upstream(scenario, response=respond) as env:
            root = Path(tmp)
            config_file(root, scenario)
            try:
                with RunningService(root, scenario, env, interval=3, deadline=1) as service:
                    first_publication = service.wait()["runtime"]["last_publication"]
                    status = json.loads(request(service.public, "status.json")[2])
                    self.assertTrue(all(s["status"] == "OK" for s in status["servers"]), status["servers"])
                    self.assertTrue(contact_requested.is_set())
                    self.assertTrue(geoapi_requested.is_set())
                    server = next(s for s in status["servers"] if s["name"] == "alpha.s1.test")
                    self.assertEqual(server["geoapi_status"], "unavailable")
                    self.assertIsNone(server["metadata"]["administrator"])
                    release_probes.set()
                    service.wait(lambda d: d["runtime"]["last_publication"] > first_publication)
                    status = json.loads(request(service.public, "status.json")[2])
                    server = next(s for s in status["servers"] if s["name"] == "alpha.s1.test")
                    self.assertEqual(server["geoapi_status"], "available")
                    self.assertEqual(server["metadata"]["administrator"], "Fixture admin")
            finally:
                release_probes.set()

    def test_unsigned_manifest_values_and_missing_times_persist(self):
        scenario = replace(SCENARIOS[0], history=True)
        maximum = 2**64 - 1

        def respond(host, path, result):
            if path.endswith("/.cvmfspublished"):
                revision = maximum - (host == "alpha.s1.test")
                body = result[1].replace("S12\n", f"S{revision}\n")
                body = body.replace("B4096\n", f"B{maximum}\n").replace("D60\n", "D4294967295\n")
                return 200, body.replace("T1781740800\n", "")
            return result

        with tempfile.TemporaryDirectory() as tmp, upstream(scenario, response=respond) as env:
            root = Path(tmp)
            config_file(root, scenario)
            for _ in range(2):
                with RunningService(root, scenario, env) as service:
                    service.wait(lambda d: d["ready"] and d["runtime"]["last_publication"] is not None)
                    status = json.loads(request(service.public, "status.json")[2])
                    for server in status["servers_enriched"]:
                        self.assertEqual(server["status"], "OK")
                        for repo in server["repositories"]:
                            self.assertEqual(repo["catalogue_size_bytes"], maximum)
                            self.assertEqual(repo["revision"], maximum - (server["hostname"] == "alpha.s1.test"))
                            self.assertIsNone(repo["timestamp"])
                    for repo in status["repositories_enriched"]:
                        self.assertEqual(repo["ttl_seconds"], 2**32 - 1)
                        self.assertNotIn("sync_lag_seconds", repo)
                    self.assertNotIn("worst_sync_lag_seconds", status["summary"])
                    self.assertNotIn(b"repo_timestamp", request(service.public, "metrics")[2])
            raw = [json.loads(line) for line in (root / "state/history/snapshots.jsonl").read_text().splitlines()]
            self.assertEqual(len(raw), 2)
            self.assertEqual(raw[-1]["servers"]["s0.test"]["repos"]["alpha.test"],
                             {"r": maximum, "ts": None, "cb": maximum})
            state = json.loads((root / "state/replication-state.json").read_text())
            self.assertIn(str(maximum), state["repositories"]["alpha.test"]["revisions"])

    def test_empty_repository_selection_remains_failed(self):
        scenario = SCENARIOS[0]
        with tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
            root = Path(tmp)
            path = config_file(root, scenario)
            config = json.loads(path.read_text())
            config["repositories"] = []
            path.write_text(json.dumps(config))
            with RunningService(root, scenario, env) as service:
                service.wait()
                status = json.loads(request(service.public, "status.json")[2])
                self.assertTrue(all(s["status"] == "FAILED" for s in status["servers"]))

    def test_unknown_public_url_displays_error(self):
        scenario = SCENARIOS[0]
        with tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
            root = Path(tmp)
            config_file(root, scenario)
            with RunningService(root, scenario, env) as service:
                service.wait()
                status, headers, body = request(service.public, "does-not-exist")
                self.assertEqual(status, 404)
                self.assertEqual(headers["Content-Type"], "text/html; charset=utf-8")
                self.assertIn(b"Page not found", body)
                self.assertIn('href="/index.html"', unescape(body.decode()))
                length = len(body)
                status, headers, body = request(service.public, "does-not-exist", "HEAD")
                self.assertEqual(status, 404)
                self.assertEqual(int(headers["Content-Length"]), length)
                self.assertEqual(body, b"")

    def test_custom_not_found_template_is_loaded_at_startup(self):
        scenario = replace(SCENARIOS[0], nested=True)
        with tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
            root = Path(tmp)
            config_file(root, scenario)
            overrides = root / "overrides"
            (overrides / "templates").mkdir(parents=True)
            template = overrides / "templates/404.html"
            template.write_text('<h1>Custom missing page</h1><a href="{{ home_url }}">Return</a>')
            extra = ("--override-directory", str(overrides))
            with RunningService(root, scenario, env, extra=extra) as service:
                service.wait()
                status, _, original = request(service.public, "nested/unknown")
                self.assertEqual(status, 404)
                self.assertEqual(unescape(original.decode()),
                                 '<h1>Custom missing page</h1><a href="/status/index.html">Return</a>')
                self.assertEqual(request(service.public, "404.html")[2], original)
                template.write_text('<h1>Updated missing page</h1>')
                self.assertEqual(request(service.public, "nested/unknown")[2], original)
            with RunningService(root, scenario, env, extra=extra) as restarted:
                restarted.wait()
                status, _, body = request(restarted.public, "nested/unknown")
                self.assertEqual(status, 404)
                self.assertEqual(body, b'<h1>Updated missing page</h1>')

    def test_reference_generator_http_parity(self):
        for scenario in SCENARIOS:
            with self.subTest(scenario=scenario.name), tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
                root = Path(tmp)
                generated = run_generator(GENERATOR, root, scenario, env)
                expected = json.loads((FIXTURES / f"{scenario.name}.json").read_text())
                status_page, trends_page = paths(scenario)
                expected[status_page], expected[trends_page] = html_fixture.reviewed_html(
                    self, scenario, expected[status_page], expected[trends_page])
                status = expected["status.json"]
                for repo in [status["repositories_status"], *status["repositories"]]:
                    self.assertEqual(repo["snapshot_class"], "status-ok fas fa-check")
                    repo["snapshot_class"] = "muted fas fa-question-circle"
                conditions = next(rule["conditions"] for rule in status["config"]["rules"]
                                  if rule["id"] == "stratum1_servers")
                self.assertEqual(conditions.pop(2), {
                    "status": "DEGRADED", "when": "stratum1_servers > 1 && stratum1_servers < 2"})
                if scenario.external:
                    external = expected["status.json"]["config"]["external_metrics"]
                    self.assertEqual(external["url"], "http://metrics.test")
                    external["url"] = env["http_proxy"]
                if scenario.name == "catching_up":
                    # The reference recorded one genuine observation and a spurious
                    # second point stamped with the scrape time. Check both inputs
                    # and require exactly the genuine sample at its source time.
                    ext = expected["trends.json"]["external_metrics"]
                    self.assertEqual(ext["sampled_at"], "<CURRENT_SAMPLE>")
                    self.assertEqual(ext["stratum1_disk_usage"]["series"], [
                        {"bytes": 1048576, "t": 1781740800},
                        {"bytes": 1048576, "t": "<CURRENT_SAMPLE>"},
                    ])
                    ext["sampled_at"] = html_fixture.METRIC_TS
                    ext["stratum1_disk_usage"]["series"] = [
                        {"bytes": 1048576, "t": html_fixture.METRIC_TS},
                    ]
                self.assertEqual(expected, normalized(generated))
                seed(root / "state", scenario)
                if scenario.name == "custom_template":
                    custom(root / "overrides")
                with RunningService(root, scenario, env) as service:
                    service.wait()
                    served = {}
                    for name, body in generated.items():
                        status, headers, actual = request(service.public, name)
                        self.assertEqual(status, 200, name)
                        served[name] = actual
                        head = request(service.public, name, "HEAD")
                        self.assertEqual(head[0], 200)
                        self.assertEqual(head[2], b"")
                        self.assertEqual(int(head[1]["Content-Length"]), len(actual))
                        self.assertEqual(request(service.public, name, headers={"If-None-Match": headers["ETag"]})[0], 304)
                    self.assertEqual(expected, normalized(served))
                    code, headers, summary = request(service.public, "history-summary.json")
                    self.assertEqual(code, 200 if scenario.history else 404)
                    if scenario.history:
                        full = json.loads(served["history.json"])
                        self.assertEqual(json.loads(summary), {"v": 1, "servers": {
                            name: {"bars": server["bars"],
                                   "uptime": {k: server["uptime"][k] for k in ("pct_90d", "observed_samples_90d")}}
                            for name, server in full["servers"].items()}})
                        self.assertEqual(json.loads(summary), json.loads((root / "output/history-summary.json").read_bytes()))
                        head = request(service.public, "history-summary.json", "HEAD")
                        self.assertEqual(head[0], 200)
                        self.assertEqual(head[2], b"")
                        self.assertEqual(int(head[1]["Content-Length"]), len(summary))
                        self.assertEqual(request(service.public, "history-summary.json",
                                                 headers={"If-None-Match": headers["ETag"]})[0], 304)
                    self.assertEqual(request(service.public, "status.css")[2], (root / "output/status.css").read_bytes())
                    self.assertEqual(request(service.public, "")[0], 404 if scenario.nested else 200)
                    for private in ("config.json", "service.json", "templates/status.html", "history/snapshots.jsonl", "replication-state.json", "committed.json", "diagnostics", "readyz", "generations", "../config.json"):
                        self.assertEqual(request(service.public, private)[0], 404, private)
                    self.assertEqual(request(service.public, "status.json", "POST")[0], 405)
                    self.assertNotIn("settings", json.loads(served["status.json"])["config"])
                    self.assertTrue(request(service.ops, "metrics")[2].startswith(b"# TYPE cvmfs_service_"))

    def test_cold_start_and_deadline_publish_fresh_upstream_failure(self):
        scenario = SCENARIOS[0]
        with tempfile.TemporaryDirectory() as tmp, upstream(scenario, delay=2) as env:
            root = Path(tmp)
            config_file(root, scenario)
            with RunningService(root, scenario, env, deadline=1) as service:
                report = service.wait(lambda d: d["runtime"]["attempts"] == 1)
                self.assertFalse(report["ready"])
                self.assertEqual(request(service.public, "status.json")[0], 503)
                status, _, body = request(service.public, "does-not-exist")
                self.assertEqual(status, 404)
                self.assertIn(b"Page not found", body)
                report = service.wait()
                self.assertFalse(report["freshness_degraded"])
                status = json.loads(request(service.public, "status.json")[2])
                self.assertEqual(status["eessi_status"]["status"], "FAILED")
                self.assertTrue(all(server["status"] == "FAILED" for server in status["servers"]))

    def test_failed_commit_keeps_bundle_and_recovers_after_kill(self):
        scenario = SCENARIOS[0]
        with tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
            root = Path(tmp)
            config_file(root, scenario)
            seed(root / "state", scenario)
            service = RunningService(root, scenario, env, interval=1)
            try:
                service.wait()
                first = request(service.public, "status.json")[2]
                # A directory in place of the backup pointer prevents future commits.
                backup = root / "state/previous-committed.json"
                backup.unlink()
                backup.mkdir()
                report = service.wait(lambda d: d["runtime"]["failures"] > 0)
                self.assertTrue(report["ready"])
                self.assertEqual(request(service.public, "status.json")[2], first)
                service.stop(force=True)
                # Cached timestamps survive a restart even with upstream blocked.
                with RunningService(root, scenario, env) as restarted:
                    restarted.wait()
                    self.assertEqual(request(restarted.public, "status.json")[2], first)
            finally:
                service.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write-fixtures", type=Path, help="Freeze outputs from the pre-extraction reference binary")
    parser.add_argument("--generator", type=Path, default=GENERATOR)
    parser.add_argument("--service", type=Path, default=SERVICE)
    args, remaining = parser.parse_known_args()
    GENERATOR, SERVICE = args.generator.resolve(), args.service.resolve()
    if args.write_fixtures:
        FIXTURES.mkdir(parents=True, exist_ok=True)
        for scenario in SCENARIOS:
            with tempfile.TemporaryDirectory() as tmp, upstream(scenario) as env:
                data = run_generator(args.write_fixtures.resolve(), Path(tmp), scenario, env)
                (FIXTURES / f"{scenario.name}.json").write_text(json.dumps(normalized(data), indent=2, sort_keys=True) + "\n")
    else:
        unittest.main(argv=[__file__, *remaining])
