"""Summarize paired Windows benchmark markers; missing frames fail the run."""

import collections
import math
import re
import statistics
import sys
from pathlib import Path

FIELDS = (
    "dispatch_ms",
    "submit_cpu_ms",
    "render_ms",
    "submit_to_dequeue_ms",
    "tile_encode_ms",
    "present_ms",
    "submit_to_present_return_ms",
    "dispatch_to_return_ms",
)
NUMBER = r"([0-9]+(?:\.[0-9]+)?)"


def parse_field(line, field):
    match = re.search(rf"\b{field}=(?:Some\(|\")?{NUMBER}", line)
    return float(match[1]) if match else None


def summarize(path):
    samples = collections.defaultdict(list)
    misses = collections.defaultdict(list)
    sample = None
    stats = None
    print(f"\n## {path.stem}")
    for line in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        if line.startswith(("BENCH_SETTINGS ", "BENCH_PATH ")):
            print(line)
        if line.startswith("BENCH_BEGIN "):
            assert sample is None, "sample markers were not paired"
            case = re.search(r"case=(\w+)", line)[1]
            sample = (case, "keep=true" in line)
            stats = None
            skipped = None
        elif sample and "native bench: render produced no changed tiles" in line:
            skipped = parse_field(line, "render_ms")
        elif sample and "frame presented (threaded)" in line and "has_window=true" in line:
            assert stats is None, "one input step must produce one observed frame"
            stats = {field: parse_field(line, field) for field in FIELDS}
        elif line.startswith("BENCH_END "):
            assert sample, "unpaired sample end"
            case, keep = sample
            if "changed=true" in line:
                assert stats, "no correlated native-present trace for changed sample"
                for field in ("dispatch_ms", "submit_cpu_ms", "dispatch_to_return_ms"):
                    stats[field] = parse_field(line, field)
                assert all(value is not None and math.isfinite(value) for value in stats.values()), stats
                if keep:
                    samples[case].append(stats)
            else:
                assert "changed=false" in line
                if keep:
                    misses[case].append(skipped)
            sample = None
    assert sample is None
    for case in ("move", "resize"):
        rows = samples[case]
        assert len(rows) + len(misses[case]) == 48, f"{case}: expected 48 measured attempts"
        print(f"\n{case} ({len(rows)}/48 changed presents, {len(misses[case])} misses, milliseconds)")
        missed_render = [value for value in misses[case] if value is not None]
        if missed_render:
            print(f"no-changed-tiles render median {statistics.median(missed_render):.3f} ms ({len(missed_render)} recorded)")
        if not rows:
            continue
        print("stage                                 median       p95       max")
        for field in FIELDS:
            values = sorted(row[field] for row in rows)
            p95 = values[math.ceil(0.95 * len(values)) - 1]
            print(f"{field:33} {statistics.median(values):10.3f} {p95:9.3f} {values[-1]:9.3f}")


for filename in sys.argv[1:]:
    summarize(Path(filename))
