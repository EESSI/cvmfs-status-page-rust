"""Offline CVMFS publication benchmark. Run from the root of the checkout.

Build with cargo build --release --locked first. Each case uses a fresh
temporary tree, then runs the generator six times against the same state.
Only the first run creates resources and starts without a previous generation.
This measures the static CLI, including startup and filesystem costs.
"""
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

MIB = 1024**2
EXE = Path("target/release/cvmfs-status-page-rust").resolve()


def execute(*args):
    start = time.perf_counter()
    with subprocess.Popen(args, stdout=subprocess.DEVNULL) as child:
        _, status, stats = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, args)
    ms = (time.perf_counter() - start) * 1000
    rss = stats.ru_maxrss / (MIB if sys.platform == "darwin" else 1024)
    cpu_ms = (stats.ru_utime + stats.ru_stime) * 1000
    return (ms, rss, cpu_ms)


def seed(log, count, step, config):
    now = int(time.time())
    with log.open("w") as output:
        for i in range(count):
            t = now - (count - i) * step
            repos = {
                name: dict(r=1000 + i // 24, ts=t - (i % 24) * step, cb=12345678)
                for name in config["repositories"]
            }
            servers = {
                host["hostname"]: dict(type=host["server_type"].lower(), s="OK", repos=repos)
                for host in config["servers"]
            }
            row = dict(
                v=1, t=t, run_duration_ms=520, overall="OK",
                categories=dict(stratum0="OK", stratum1="OK", syncservers="OK"),
                servers=servers,
            )
            output.write(json.dumps(row, separators=(",", ":")) + "\n")


def run_case(root, count, step):
    out, state, cfg = root / "web", root / "state", root / "config.json"
    log = state / "history" / "snapshots.jsonl"
    log.parent.mkdir(parents=True)
    config = json.loads(Path("config.json").read_text())
    seed(log, count, step, config)
    log_bytes = log.stat().st_size
    # Do not use any configured network sources or external history store.
    config.update(servers=[], history=dict(enabled=True, directory="history",
                  retention_days_raw=90, retention_days_daily=90, bucket_window_days=90))
    config.pop("external_metrics", None)
    cfg.write_text(json.dumps(config))
    runs = [
        execute(EXE, "--configuration", cfg, "--destination", out,
                "--state-directory", state, "--prometheus-metrics")
        for _ in range(6)
    ]
    median_ms, median_rss, median_cpu = map(statistics.median, zip(*runs[1:]))
    current = json.loads((state / "committed.json").read_text())["current"]
    generation = state / "generations" / current["directory"]
    bundle_bytes = sum(p.stat().st_size for p in generation.iterdir() if p.is_file())
    total = sum(p.stat().st_size for p in out.rglob("*") if p.is_file() and p.name != ".writer.lock")
    history = (out / "history.json").read_bytes()
    summary = out / "history-summary.json"
    print(json.dumps(dict(
        samples=count, step_seconds=step, initial_log_bytes=log_bytes,
        median_wall_ms=round(median_ms, 2), median_peak_rss_mib=round(median_rss, 2),
        median_cpu_ms=round(median_cpu, 2), history_bytes=len(history),
        page_history_bytes=summary.stat().st_size if summary.exists() else len(history), public_bytes=total,
        bundle_bytes=bundle_bytes,
        runs_wall_ms_rss_mib_cpu_ms=[[round(x, 2) for x in run] for run in runs],
    )), flush=True)


if __name__ == "__main__":
    execute(EXE, "--version")
    for samples, seconds in [(0, 120), (2880, 300), (25920, 300), (64800, 120)]:
        with tempfile.TemporaryDirectory() as directory:
            run_case(Path(directory), samples, seconds)
