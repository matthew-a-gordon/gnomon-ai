"""Tests of scripts/perf-compare.py on fixture records (#139). Run: python3 scripts/test_perf_compare.py"""
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("perf_compare", Path(__file__).with_name("perf-compare.py"))
pc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pc)


def stats(p50, p95):
    return {"n": 100, "p50_ms": p50, "p95_ms": p95, "p99_ms": p95 * 1.1, "max_ms": p95 * 1.3}


def sampling(load_flag=False, io_flag=False):
    return {"interval_seconds": 1.0, "reads": 600, "peak_load1": 30.0 if load_flag else 1.0,
            "peak_io_some_avg10": 40.0 if io_flag else 0.0, "load_flag": load_flag, "io_flag": io_flag}


def record(case, results, load_flag=False, io_flag=False, sampled=True, image="pgvector", cap="none",
           content="gnomon_perf_370400", commit="c0ffee"):
    load = {"before": {"loadavg": "0.5 0 0 1/1 1", "io_pressure": "some avg10=0.00 avg60=0 avg300=0 total=0"},
            "after": {"loadavg": "0.5 0 0 1/1 1", "io_pressure": "some avg10=0.00 avg60=0 avg300=0 total=0"},
            "loaded": load_flag or io_flag}
    if sampled:
        load.update(load_flag=load_flag, io_flag=io_flag, sampling=sampling(load_flag, io_flag))
    elif load_flag:
        load["before"]["loadavg"] = "40.0 0 0 1/1 1"
    return {"case": case, "environment": {"date": "2026-12-01T00:00:00Z", "image": image, "cpus": 48,
            "container_memory_cap": cap, "commit": commit, "dataset": content + "_abc",
            "dataset_content": content}, "machine_load": load, "wall_seconds": 1.0, "results": results}


def fused(p95, budget=250.0):
    return {"visible_rows": 200000, "fused_search": stats(p95 / 2, p95), "vector_branch_alone": stats(1, 2),
            "full_text_branch_alone": stats(3, 4), "budget_p95_ms": budget,
            "common_word_fused_search": stats(10, 20), "common_word_full_text_branch_alone": stats(5, 6)}


def words(rare_p95, budget=250.0, asserted=True):
    return {"search": [{"class": "rare word", "fused_search": stats(10, rare_p95),
                        "full_text_branch_alone": stats(5, 6), "budget_p95_ms": budget, "budget_asserted": asserted}],
            "resolution_full_text": [{"class": "rare name word", "resolve": stats(7, 9)}]}


def patch(small_p50=1.0, large_p50=1.2, small_limit=2.0, large_limit=3.0, ratio=1.2):
    return {"cells": [{"case": "bounded, 10", "small_store": {"patch": stats(small_p50, 5), "p50_limit_ms": small_limit},
                       "large_store": {"patch": stats(large_p50, 6), "p50_limit_ms": large_limit}, "p50_ratio": ratio}],
            "large_store_ratio_limit": 1.5}


def run(before, after):
    key = lambda recs: {pc.key_of(r): r for r in recs}
    return pc.compare(key(before), key(after))


def kinds(findings):
    return {f[0] for f in findings}


class Rules(unittest.TestCase):
    def test_a_clean_pair_has_no_finding(self):
        _, findings, _ = run([record("fused_search_200k", fused(200))], [record("fused_search_200k", fused(205))])
        self.assertEqual(findings, [])

    def test_a_missed_budget_is_reported(self):
        _, findings, _ = run([record("fused_search_200k", fused(200))], [record("fused_search_200k", fused(251))])
        self.assertIn("budget", kinds(findings))

    def test_a_word_class_without_an_asserted_budget_misses_nothing(self):
        _, findings, _ = run([record("word_frequencies_200k", words(300, asserted=False))],
                             [record("word_frequencies_200k", words(300, asserted=False))])
        self.assertNotIn("budget", kinds(findings))

    def test_a_missed_word_budget_is_reported(self):
        _, findings, _ = run([record("word_frequencies_200k", words(200))], [record("word_frequencies_200k", words(260))])
        self.assertIn("budget", kinds(findings))

    def test_a_missed_patch_limit_is_reported(self):
        _, findings, _ = run([record("patch_write", patch())], [record("patch_write", patch(small_p50=2.5))])
        self.assertIn("patch_limit", kinds(findings))

    def test_the_size_ratio_is_listed_as_a_figure(self):
        rows, _, _ = run([record("patch_write", patch())], [record("patch_write", patch(ratio=1.3))])
        text = pc.report(rows, [], [])
        self.assertIn("bounded, 10.p50_ratio", text)
        self.assertIn("ratio", text.split("p50_ratio")[1].splitlines()[1])

    def test_a_missed_size_ratio_is_reported(self):
        _, findings, _ = run([record("patch_write", patch())], [record("patch_write", patch(ratio=1.6))])
        self.assertEqual([f[4] for f in findings if f[0] == "patch_limit"], ["bounded, 10.ratio"])

    def test_a_search_p95_up_by_20_percent_is_reported_and_19_is_not(self):
        _, up, _ = run([record("fused_search_50k", fused(100, 500))], [record("fused_search_50k", fused(120, 500))])
        _, near, _ = run([record("fused_search_50k", fused(100, 500))], [record("fused_search_50k", fused(119, 500))])
        self.assertIn("p95_regression", kinds(up))
        self.assertNotIn("p95_regression", kinds(near))

    def test_a_resolution_p95_up_by_20_percent_is_reported(self):
        after = words(100)
        after["resolution_full_text"][0]["resolve"] = stats(7, 11)
        _, findings, _ = run([record("word_frequencies_50k", words(100))], [record("word_frequencies_50k", after)])
        self.assertEqual([f[4] for f in findings if f[0] == "p95_regression"], ["resolution_full_text.rare name word.resolve"])

    def test_a_patch_p95_is_not_judged_as_search(self):
        before, after = patch(), patch()
        after["cells"][0]["small_store"]["patch"] = stats(1.0, 50)
        _, findings, _ = run([record("patch_write", before)], [record("patch_write", after)])
        self.assertNotIn("p95_regression", kinds(findings))

    def test_a_pair_with_a_load_flagged_run_is_reported_on_either_side(self):
        for flagged in ("before", "after"):
            b = record("fused_search_50k", fused(100, 500), load_flag=flagged == "before")
            a = record("fused_search_50k", fused(100, 500), load_flag=flagged == "after")
            _, findings, _ = run([b], [a])
            self.assertEqual([f[4] for f in findings if f[0] == "load"], [flagged])

    def test_a_run_flagged_for_io_only_counts_and_raises_no_load_finding(self):
        b = record("fused_search_200k", fused(200), io_flag=True)
        a = record("fused_search_200k", fused(260), io_flag=True)
        _, findings, notes = run([b], [a])
        self.assertIn("budget", kinds(findings))  # the run counts
        self.assertNotIn("load", kinds(findings))
        self.assertTrue(any("I/O pressure; it counts" in n for n in notes))

    def test_a_before_run_without_peak_sampling_is_judged_by_its_two_reads_and_marked(self):
        quiet = record("fused_search_50k", fused(100, 500), sampled=False)
        busy = record("fused_search_50k", fused(100, 500), sampled=False, load_flag=True)
        after = record("fused_search_50k", fused(100, 500))
        _, findings, notes = run([quiet], [after])
        self.assertEqual(findings, [])  # no rerun on the missing sampling alone
        self.assertTrue(any("not sampled" in n for n in notes))
        _, findings, _ = run([busy], [after])
        self.assertEqual([f[4] for f in findings if f[0] == "load"], ["before"])

    def test_records_of_different_data_do_not_pair(self):
        _, findings, notes = run([record("fused_search_50k", fused(100, 500), content="gnomon_perf_92600")],
                                 [record("fused_search_50k", fused(300, 500))])
        self.assertEqual(findings, [])
        self.assertTrue(any("different data" in n for n in notes))

    def test_a_record_without_dataset_content_pairs_with_a_note(self):
        old = record("fused_search_50k", fused(100, 500))
        del old["environment"]["dataset_content"]
        rows, _, notes = run([old], [record("fused_search_50k", fused(100, 500))])
        self.assertTrue(rows)
        self.assertTrue(any("predates the dataset_content" in n for n in notes))


class Coverage(unittest.TestCase):
    def test_every_timing_of_every_case_is_listed_with_every_figure(self):
        cases = [("fused_search_200k", fused(200)), ("word_frequencies_50k", words(100)), ("patch_write", patch()),
                 ("long_text_writes", {"create": stats(1, 2), "patch": stats(1, 2),
                                       "transaction_of_25_creates": stats(1, 2)})]
        expected = {"fused_search_200k": 5, "word_frequencies_50k": 3, "patch_write": 3, "long_text_writes": 3}
        for case, results in cases:
            rows, _, _ = run([record(case, results)], [record(case, results)])
            self.assertEqual(len(rows), expected[case], case)
            text = pc.report(rows, [], [])
            for row in rows:
                self.assertIn(row["series"], text)
            for figure in pc.FIGURES[:-1]:
                self.assertEqual(text.count(f"    {figure:7} "), expected[case] - (case == "patch_write"), (case, figure))


class PairedRerun(unittest.TestCase):
    def test_a_finding_reruns_the_before_then_the_after_of_each_affected_stage_and_image(self):
        _, findings, _ = run([record("fused_search_200k", fused(200), image="supabase"),
                              record("fused_search_200k", fused(200), cap="4g")],
                             [record("fused_search_200k", fused(260), image="supabase"),
                              record("fused_search_200k", fused(260), cap="4g")])
        self.assertEqual(pc.stages_for(findings), [("capped", "pgvector"), ("search200k", "supabase")])
        calls = []
        pc.paired_rerun(findings, lambda *a: calls.append(a), lambda side: {})
        self.assertEqual(calls, [("before", "capped", "pgvector"), ("after", "capped", "pgvector"),
                                 ("before", "search200k", "supabase"), ("after", "search200k", "supabase")])

    def test_the_same_result_coming_back_means_ask_the_human(self):
        _, first, _ = run([record("fused_search_200k", fused(200))], [record("fused_search_200k", fused(260))])
        _, again, _ = run([record("fused_search_200k", fused(205))], [record("fused_search_200k", fused(255))])
        _, gone, _ = run([record("fused_search_200k", fused(200))], [record("fused_search_200k", fused(210))])
        self.assertTrue(pc.same_result(first, again))
        self.assertFalse(pc.same_result(first, gone))

    def test_a_repeated_result_after_the_rerun_says_to_ask_the_human_and_exits_2(self):
        before, after = record("fused_search_200k", fused(200)), record("fused_search_200k", fused(260))
        _, findings, _ = run([before], [after])
        by_key = lambda r: {pc.key_of(r): r}
        text, code = pc.judge_rerun(findings, by_key(before), by_key(after))
        self.assertEqual(code, 2)
        self.assertIn("ASK THE HUMAN", text)

    def test_a_result_that_does_not_come_back_exits_3_with_no_ask(self):
        before, after = record("fused_search_200k", fused(200)), record("fused_search_200k", fused(260))
        _, findings, _ = run([before], [after])
        quiet = record("fused_search_200k", fused(205))
        text, code = pc.judge_rerun(findings, {pc.key_of(quiet): quiet}, {pc.key_of(quiet): quiet})
        self.assertEqual(code, 3)
        self.assertNotIn("ASK THE HUMAN", text)

    def test_a_rerun_that_wrote_no_record_judges_nothing_and_exits_4(self):
        before, after = record("fused_search_200k", fused(200)), record("fused_search_200k", fused(260))
        _, findings, _ = run([before], [after])
        text, code = pc.judge_rerun(findings, {}, {})
        self.assertEqual(code, 4)
        self.assertNotIn("no findings", text)

    def test_images_map_to_the_labels_perf_sh_takes(self):
        self.assertEqual(pc.image_label("pgvector/pgvector:pg17"), "pgvector")
        self.assertEqual(pc.image_label("public.ecr.aws/supabase/postgres:17.12.0.000"), "supabase")

    def test_main_reports_a_finding_with_no_rerun_asked_for(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            for name, p95 in (("before", 200), ("after", 260)):
                (d / name).mkdir()
                (d / name / "r.json").write_text(json.dumps(record("fused_search_200k", fused(p95))))
            self.assertEqual(pc.main([str(d / "before"), str(d / "after")]), 1)


if __name__ == "__main__":
    unittest.main()
