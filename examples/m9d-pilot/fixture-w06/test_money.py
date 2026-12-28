import unittest

import report


class ToCentsTest(unittest.TestCase):
    def test_parses_an_ordinary_price(self):
        self.assertEqual(report.to_cents("1.25"), 125)

    def test_parses_an_awkward_decimal(self):
        self.assertEqual(report.to_cents("0.29"), 29)

    def test_parses_a_whole_amount(self):
        self.assertEqual(report.to_cents("12"), 1200)


class FormatCentsTest(unittest.TestCase):
    def test_renders_a_price_with_two_digits(self):
        self.assertEqual(report.format_cents(1250), "12.50")

    def test_renders_an_amount_below_one_unit(self):
        self.assertEqual(report.format_cents(5), "0.05")


if __name__ == "__main__":
    unittest.main()
