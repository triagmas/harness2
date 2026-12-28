import unittest

import receipt


class ItemLineTest(unittest.TestCase):
    def test_item_line_shows_the_name_and_the_amount(self):
        self.assertEqual(receipt.item_line("Coffee", "2.50"), "Coffee, 2.50")


class TotalsRowTest(unittest.TestCase):
    def test_totals_row_is_compact(self):
        self.assertEqual(receipt.totals_row(["2.50", "1.25"]), "2.50,1.25")


class FooterTest(unittest.TestCase):
    def test_footer_lists_items_in_prose(self):
        self.assertEqual(receipt.footer(["Coffee", "Bagel"]), "Items: Coffee, Bagel")


if __name__ == "__main__":
    unittest.main()
