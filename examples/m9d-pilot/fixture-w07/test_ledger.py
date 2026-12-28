import unittest

import ledger


class SummaryTest(unittest.TestCase):
    def test_summarises_an_ordinary_statement(self):
        text = "name,category,amount\npen,office,12.34\njam,grocery,0.29\n"
        self.assertEqual(
            ledger.summary(text),
            "office  12.34\ngrocery  0.29\nTotal  12.63\n",
        )

    def test_refund_subtracts_from_the_category_and_the_total(self):
        text = "name,category,amount\nbuy,office,2.00\nrefund,office,-0.50\n"
        self.assertEqual(ledger.summary(text), "office  1.50\nTotal  1.50\n")

    def test_renders_an_amount_below_one_unit(self):
        text = "name,category,amount\ntip,cafe,0.05\n"
        self.assertEqual(ledger.summary(text), "cafe  0.05\nTotal  0.05\n")


if __name__ == "__main__":
    unittest.main()
