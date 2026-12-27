# Frozen generator compatibility fixtures

These outputs were generated from pre-extraction commit
`a6dfd0ed365a5188f1458b446cd61bbf0c91d1ea` using its original binary, local HTTP
fixtures and existing file formats. They cover healthy, unavailable, catching-up,
expired-grace, history-disabled, Grafana-fallback, nested-path and custom-template
behavior. Assets are checked byte-for-byte between export and HTTP.

`tests/test_service.py` compares the retained generator and HTTP service against
these files. Normalization covers only generated footer/JSON/metric timestamps,
first-observation times, current history sample times (including uptime and revision
series), Grafana fetch time, the deliberately seeded historical sample time, and
calendar bucket dates expressed as offsets from the evaluation day.

The frozen files remain unchanged. The comparison first verifies the original
Grafana URL and checks the current configuration against the fixture server's
numeric loopback URL. This local HTTP fixture receives no credentials. The
`catching_up` reference contains a live disk sample and an erroneous second
copy at publication time. The test asserts the original pair and requires
exactly one sample with the timestamp supplied by the mock, kept inside the
52-week window. Both binaries must preserve all distinct repository revisions,
including 10 and 12 at the same timestamp.

The comparison checks the original unconditional Snapshot checkmarks, jsDelivr
tag, history URL and unreachable Stratum 1 rule before applying their reviewed
changes to the expected output. It verifies the new summary against the full
history separately. All other values, source manifest
times, health, markup, whitespace, escaping, URLs and public configuration
continue to be compared.
Unordered response arrays and metric lines use the existing comparison normalizer.

To intentionally regenerate from an independently built reference:

```sh
python3 tests/test_service.py --write-fixtures /path/to/reference-generator
```

Do not refresh fixtures from the candidate binary to make a mismatch pass.
