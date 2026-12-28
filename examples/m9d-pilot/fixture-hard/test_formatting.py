import unittest

import formatting
import report


class JoinTest(unittest.TestCase):
    def test_join_separates_prose_items_with_a_comma_and_space(self):
        self.assertEqual(formatting.join(["a", "b", "c"]), "a, b, c")


class ReportTest(unittest.TestCase):
    def test_summarize_lists_values_in_prose(self):
        self.assertEqual(report.summarize(["one", "two"]), "Values: one, two")


if __name__ == "__main__":
    unittest.main()
