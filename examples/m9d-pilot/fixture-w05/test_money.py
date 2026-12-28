import unittest

import money


class ToCentsTest(unittest.TestCase):
    def test_parses_an_ordinary_price(self):
        self.assertEqual(money.to_cents("1.25"), 125)

    def test_parses_a_price_with_two_digits_after_the_point(self):
        self.assertEqual(money.to_cents("0.29"), 29)

    def test_parses_a_larger_price(self):
        self.assertEqual(money.to_cents("12.34"), 1234)


class FormatCentsTest(unittest.TestCase):
    def test_renders_a_price_with_two_digits(self):
        self.assertEqual(money.format_cents(1250), "12.50")

    def test_renders_an_amount_below_one_unit(self):
        self.assertEqual(money.format_cents(5), "0.05")


if __name__ == "__main__":
    unittest.main()
