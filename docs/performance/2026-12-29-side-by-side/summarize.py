"""Summarize the three-build Unicode benchmark CSVs. Times are milliseconds."""

import csv
from collections import defaultdict
from math import ceil
from pathlib import Path
from statistics import median
import sys


BUILDS = ("base", "prior", "after")


def report(data):
    print("operation,n_per_build,base_p50,prior_p50,after_p50,base_p95,prior_p95,after_p95,base_speedup,prior_speedup")
    for action, samples in data.items():
        sets = [sorted(samples[b]) for b in BUILDS]
        n = len(sets[0])
        if not n or any(len(s) != n for s in sets):
            raise ValueError(f"incomplete series for {action}")
        mid = [median(s) for s in sets]
        tail = [s[ceil(n * .95) - 1] for s in sets]
        values = [*mid, *tail, mid[0] / mid[2], mid[1] / mid[2]]
        print(action, n, *(f"{v:.6f}" for v in values), sep=",")


def measure(component, console):
    data = defaultdict(lambda: defaultdict(list))
    hashes = defaultdict(lambda: defaultdict(set))
    with console.open(encoding="utf-8-sig") as f:
        for row in csv.DictReader(f):
            build = row["label"].split("-")[0]
            action = row["action"]
            if action in ("scroll_left", "scroll_right"):
                if int(row["marker_col"]) != 192 + (action == "scroll_left"):
                    raise ValueError("unexpected suffix position")
                data["both_arrows"][build].append(float(row["ms"]))
            hashes[action][build].add(row["diff_crc32"])
            data[action][build].append(float(row["ms"]))
    for action, groups in hashes.items():
        if groups["prior"] != groups["after"]:
            print("Check screen variation", action, dict(groups), file=sys.stderr)
    with component.open(encoding="utf-8-sig") as f:
        for row in csv.DictReader(f):
            build = row["run"].split("-")[0]
            if build in BUILDS and int(row["sample"]) > 0:
                data[row["operation"]][build].append(int(row["nanoseconds"]) / 1e6)
    report(data)


if __name__ == "__main__":
    measure(*(Path(p) for p in sys.argv[1:]))
