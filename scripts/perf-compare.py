#!/usr/bin/env python3
"""Compares the records of a before run and an after run of the performance suite (#139).

    scripts/perf-compare.py BEFORE AFTER [--before-ref REF] [--out DIR]

BEFORE and AFTER are record files or directories of them (`target/tmp/performance/`). Records
pair on the case, the image and the container's memory cap, and only when they hold the same
data (`dataset_content`: the data set's name without the hash of the migrations, because an
edit to a migration renames a data set and the seeded generator makes the same content again).

It lists every timing the records hold (each object with `p50_ms` and `p95_ms`: its n, p50, p95,
p99 and max) and applies the rules of "Timing runs" in docs/agents/orchestration.md:

  budget            a fused Search p95 at or over its asserted budget (ADR-0010)
  patch_limit       a patch p50 over its limit, or the large Store over the size ratio (ADR-0007)
  p95_regression    a Search or Resolution p95 up by 20% or more
  load              a run of the pair flagged for load

A run flagged only for I/O pressure counts: it raises no finding of its own, and the pair is
judged as it stands. Any finding gets one paired rerun when --before-ref is given: the run before
the change (a checkout of REF) and the run after it (this checkout), back to back, one stage per
affected case and image, on data built from the same seed. If the same result comes back, the
script says to ask the human.

A before run recorded without peak sampling (it predates #139) has only a load reading before
and after. The script judges its flags from those two reads and marks the run "not sampled" in the
report. The missing sampling alone raises no finding and starts no rerun: the rerun costs an hour
or more, and repeating the two reads would not find a peak they missed. A load the two reads did
show is a `load` finding like any other. The after run is always sampled, so a peak in it shows. The choice is recorded in docs/testing/performance.md.

Exit status: 0 nothing to report, 1 a finding and no rerun asked for, 2 the same result came
back after the rerun (ask the human), 3 the rerun did not repeat the result, 4 the rerun wrote no record.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REGRESSION = 0.20  # a p95 up by this share or more
NO_REGRESSION_CASES = {"patch_write", "long_text_writes"}  # Search and Resolution cases only
STAGES = {
    "fused_search_50k": "search50k",
    "fused_search_200k": "search200k",
    "patch_write": "patch",
    "word_frequencies_50k": "words50k",
    "word_frequencies_200k": "words200k",
    "long_text_writes": "writes",
}
FIGURES = ("n", "p50_ms", "p95_ms", "p99_ms", "max_ms", "ratio")


def key_of(record):
    env = record["environment"]
    return (record["case"], env["image"], env["container_memory_cap"])


def load_records(path):
    """The newest record of each key under `path` (a file or a directory)."""
    path = Path(path)
    files = [path] if path.is_file() else sorted(path.glob("*.json"))
    found = {}
    for f in files:
        record = json.loads(f.read_text())
        if "case" not in record:
            continue
        record["_file"] = str(f)
        k = key_of(record)
        if k not in found or record["environment"]["date"] >= found[k]["environment"]["date"]:
            found[k] = record
    return found


def series(results, path=()):
    """Every timing in `results`: {path: stats}. A list item is named by its class or case."""
    out = {}
    if isinstance(results, dict):
        if isinstance(results.get("p50_ratio"), (int, float)):  # the large Store over the small, per patch case
            out[".".join(path + ("p50_ratio",))] = {"ratio": results["p50_ratio"]}
        if "p50_ms" in results and "p95_ms" in results:
            out[".".join(path)] = results
        else:
            for k, v in results.items():
                out.update(series(v, path + (k,)))
    elif isinstance(results, list):
        for i, v in enumerate(results):
            label = (v.get("class") or v.get("case") or str(i)) if isinstance(v, dict) else str(i)
            out.update(series(v, path + (label,)))
    return out


def _first_number(text, prefix=""):
    for field in (text or "").split():
        if field.startswith(prefix):
            try:
                return float(field[len(prefix):])
            except ValueError:
                return None
    return None


def flags(record):
    """(load_flag, io_flag, sampled) of a record."""
    load = record["machine_load"]
    if "sampling" in load:
        return load["load_flag"], load["io_flag"], True
    # Recorded before peak sampling: judge by the two reads.
    half = record["environment"]["cpus"] / 2
    loads = [_first_number(load[side]["loadavg"]) or 0.0 for side in ("before", "after")]
    pressure = []
    for side in ("before", "after"):
        some = next((l for l in (load[side].get("io_pressure") or "").splitlines()
                     if l.startswith("some")), "")
        pressure.append(next((float(f[6:]) for f in some.split() if f.startswith("avg10=")), 0.0))
    return max(loads) >= half, max(pressure) >= 10.0, False


def budget_findings(results):
    out = []
    holders = [("", results)] + [(f"search.{e.get('class')}", e) for e in results.get("search", [])]
    for name, h in holders:
        if "budget_p95_ms" in h and "fused_search" in h and h.get("budget_asserted", True):
            p95, budget = h["fused_search"]["p95_ms"], h["budget_p95_ms"]
            if p95 >= budget:
                subject = name or "fused_search"
                out.append(("budget", subject, f"p95 {p95:.1f} ms is at or over the {budget} ms budget"))
    return out


def patch_findings(results):
    out = []
    for cell in results.get("cells", []):
        for side in ("small_store", "large_store"):
            p50, limit = cell[side]["patch"]["p50_ms"], cell[side]["p50_limit_ms"]
            if p50 > limit:
                out.append(("patch_limit", f"{cell['case']}.{side}", f"p50 {p50:.2f} ms is over {limit} ms"))
        ratio, limit = cell["p50_ratio"], results["large_store_ratio_limit"]
        if ratio > limit:
            out.append(("patch_limit", f"{cell['case']}.ratio", f"size ratio {ratio:.2f} is over {limit}"))
    return out


def compare(before, after):
    """Compares two record maps. Returns (rows, findings, notes).

    rows: one per timing figure set, {key, series, before, after}; every timing of both runs is
    in it. findings: (kind, case, image, cap, subject, detail)."""
    rows, findings, notes = [], [], []
    for k in sorted(set(before) | set(after)):
        case, image, cap = k
        b, a = before.get(k), after.get(k)
        if not (b and a):
            notes.append(f"{case} on {image} (cap {cap}): in the {'after' if a else 'before'} run only; not paired")
            continue
        bc, ac = b["environment"].get("dataset_content"), a["environment"].get("dataset_content")
        if bc and ac and bc != ac:
            notes.append(f"{case} on {image} (cap {cap}): the runs hold different data ({bc} and {ac}); not paired")
            continue
        if not (bc and ac):
            notes.append(f"{case} on {image} (cap {cap}): a run predates the dataset_content field; paired on "
                         "case, image and cap, and its data is not checked")
        notes.append(f"{case} on {image} (cap {cap}): before at {b['environment'].get('commit', 'an unrecorded commit')}, "
                     f"after at {a['environment'].get('commit', 'an unrecorded commit')}")
        bs, as_ = series(b["results"]), series(a["results"])
        for name in sorted(set(bs) | set(as_)):
            rows.append({"key": k, "series": name, "before": bs.get(name), "after": as_.get(name)})
            if (case not in NO_REGRESSION_CASES and name in bs and name in as_ and "p95_ms" in bs[name]
                    and bs[name]["p95_ms"] > 0
                    and as_[name]["p95_ms"] >= bs[name]["p95_ms"] * (1 + REGRESSION)):
                up = as_[name]["p95_ms"] / bs[name]["p95_ms"] - 1
                findings.append(("p95_regression", case, image, cap, name,
                                 f"p95 {bs[name]['p95_ms']:.1f} -> {as_[name]['p95_ms']:.1f} ms (+{up:.0%})"))
        for kind, subject, detail in budget_findings(a["results"]) + patch_findings(a["results"]):
            findings.append((kind, case, image, cap, subject, detail))
        for side, rec in (("before", b), ("after", a)):
            load_flag, io_flag, sampled = flags(rec)
            if not sampled:
                notes.append(f"{case} on {image}: the {side} run was not sampled (it predates peak "
                             "sampling); its flags come from two reads and a peak may be missed")
            if load_flag:
                findings.append(("load", case, image, cap, side, f"the {side} run was flagged for load"))
            if io_flag:
                notes.append(f"{case} on {image}: the {side} run was flagged for I/O pressure; it counts")
    return rows, findings, notes


def fmt(stats, figure):
    return "-" if stats is None else f"{stats[figure]:g}"


def report(rows, findings, notes):
    lines = []
    for r in rows:
        case, image, cap = r["key"]
        lines.append(f"{case} | {image} | cap {cap} | {r['series']}")
        for f in FIGURES:
            if f not in (r["before"] or {}) and f not in (r["after"] or {}):
                continue
            b, a = fmt(r["before"], f), fmt(r["after"], f)
            delta = ""
            if r["before"] and r["after"] and r["before"][f]:
                delta = f" ({r['after'][f] / r['before'][f] - 1:+.0%})"
            lines.append(f"    {f:7} {b:>10} -> {a:>10}{delta}")
    lines += [f"note: {n}" for n in notes]
    lines += [f"FINDING {kind}: {case} on {image} (cap {cap}), {subject}: {detail}"
              for kind, case, image, cap, subject, detail in findings]
    if not findings:
        lines.append("no findings")
    return "\n".join(lines)


def same_result(first, second):
    """The same result comes back when a finding of the first run is in the second."""
    ident = lambda fs: {f[:5] for f in fs}
    return bool(ident(first) & ident(second))


def image_label(image):
    """The name scripts/perf.sh knows an image by; a record holds the image's full name."""
    for label in ("supabase", "pgvector"):
        if label in image:
            return label
    raise ValueError(f"no label for image {image}")


def stages_for(findings):
    """{(stage, image)} to rerun, one per affected case and image."""
    return sorted({(STAGES[case] if cap == "none" else "capped", image)
                   for _, case, image, cap, *_ in findings if case in STAGES})


SETTLE_SECONDS = 120  # the one-minute load lags, so a build carries into the next minute or two


def run_stage(checkout, stage, image, target_dir):
    """Builds `checkout`'s suite, waits for the load of the build to settle, then runs one stage of
    its scripts/perf.sh. Each checkout has its own target directory: sharing one let the after run
    reuse the before run's test binary. A failed budget fails the run, but the record is written
    first, so the exit status is not what decides."""
    env = dict(os.environ, PERF_IMAGES=image_label(image), CARGO_TARGET_DIR=str(target_dir))
    print(f"== rerun: {checkout}: build, then scripts/perf.sh {stage} (image {image})", flush=True)
    subprocess.run(["cargo", "test", "-p", "gnomon", "--features", "performance", "--test", "performance",
                    "--no-run"], cwd=checkout, env=env, check=True)
    time.sleep(SETTLE_SECONDS)
    subprocess.run([str(Path(checkout) / "scripts" / "perf.sh"), stage], cwd=checkout, env=env, check=False)


def paired_rerun(findings, run, collect):
    """The one paired rerun: for each affected stage the run before the change and then the run
    after it, back to back. `run(side, stage, image)` runs one, `collect(side)` returns its records."""
    unmapped = sorted({f[1] for f in findings} - set(STAGES))
    if unmapped:
        print(f"no stage of scripts/perf.sh is known for {', '.join(unmapped)}: not rerun")
    for stage, image in stages_for(findings):
        run("before", stage, image)
        run("after", stage, image)
    return collect("before"), collect("after")


def judge_rerun(findings, rb, ra):
    """The report of the rerun's records and the exit status: 2 asks the human."""
    wanted = {f[1:4] for f in findings}  # (case, image, cap)
    missing = sorted(w for w in wanted if (w[0], w[1], w[2]) not in rb or (w[0], w[1], w[2]) not in ra)
    if missing:
        return ("The paired rerun wrote no record for " + ", ".join(f"{c} on {i} (cap {m})" for c, i, m in missing)
                + ". It judged nothing; look at the stage output."), 4
    rows, again, notes = compare(rb, ra)
    text = report(rows, again, notes)
    if same_result(findings, again):
        return text + "\n\nThe same result came back after the paired rerun. ASK THE HUMAN.", 2
    return text + "\n\nThe result did not come back after the paired rerun.", 3


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("before")
    p.add_argument("after")
    p.add_argument("--before-ref", help="the commit of the run before the change; asks for the paired rerun")
    p.add_argument("--out", help="where the rerun's records go (default: a new temp directory)")
    args = p.parse_args(argv)

    rows, findings, notes = compare(load_records(args.before), load_records(args.after))
    print(report(rows, findings, notes))
    if not findings:
        return 0
    if not args.before_ref:
        print("\nA paired rerun is due (docs/agents/orchestration.md, Timing runs). Pause other heavy "
              "work on the host and not during the Monday disk trim, then pass --before-ref.")
        return 1

    root = Path(__file__).resolve().parent.parent
    out = Path(args.out or tempfile.mkdtemp(prefix="perf-rerun-"))
    targets = {"before": out / "target-before", "after": Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))}
    worktree = Path(tempfile.mkdtemp(prefix="perf-before-")) / "checkout"
    subprocess.run(["git", "-C", str(root), "worktree", "add", "--detach", str(worktree), args.before_ref], check=True)
    def run(side, stage, image):
        # Copy this run's records out at once: the after run writes into the same directory.
        t0 = time.time()
        run_stage(worktree if side == "before" else root, stage, image, targets[side])
        dest = out / side
        dest.mkdir(parents=True, exist_ok=True)
        for f in (targets[side] / "tmp" / "performance").glob("*.json"):
            if f.stat().st_mtime >= t0:
                shutil.copy(f, dest)

    def collect(side):
        return load_records(out / side) if (out / side).exists() else {}

    try:
        rb, ra = paired_rerun(findings, run, collect)
    finally:
        subprocess.run(["git", "-C", str(root), "worktree", "remove", "--force", str(worktree)], check=False)
    print("\n== paired rerun")
    text, code = judge_rerun(findings, rb, ra)
    print(text)
    return code

if __name__ == "__main__":
    sys.exit(main())
