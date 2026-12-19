import unittest

from score import suite


class ScoreTest(unittest.TestCase):
    def test_count_seeds_not_reductions(self):
        result = suite({"run": 4, "skipped": 1, "skipped_seeds": [1], "failing": 2,
                        "cases": {"shared": [2, 3]}, "timed_out_seeds": [3],
                        "differences": {"1": ["stderr"], "2": ["stdout"], "3": ["status"]}})
        self.assertEqual((result["passed"], result["unspecified"], result["failed"]), (1, 1, 2))
        self.assertEqual(result["cases"]["seed-1"]["differs"], ["stderr"])
        self.assertEqual(result["cases"]["seed-3"]["differs"], ["status"])

    def test_no_saved_cases(self):
        run = {"run": 2, "skipped": 0, "skipped_seeds": [], "failing": 0,
               "cases": {}, "timed_out_seeds": [], "differences": {}}
        self.assertEqual(suite(run)["passed"], 2)
        with self.assertRaises(ValueError):
            suite(dict(run, failing=1))


if __name__ == "__main__":
    unittest.main()
