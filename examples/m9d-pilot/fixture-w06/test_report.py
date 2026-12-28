import unittest

import report


class RenderTest(unittest.TestCase):
    def test_renders_two_rows_in_name_order(self):
        text = "name,amount\ncoffee,1.25\nbagel,2.50\n"
        self.assertEqual(
            report.render(text),
            "Name    Amount\nbagel     2.50\ncoffee    1.25\nTotal     3.75\n",
        )

    def test_renders_one_row_aligned_by_the_longest_name(self):
        text = "name,amount\ntea,1.25\n"
        self.assertEqual(
            report.render(text),
            "Name   Amount\ntea      1.25\nTotal    1.25\n",
        )

    def test_renders_an_empty_report(self):
        self.assertEqual(
            report.render("name,amount\n"),
            "Name   Amount\nTotal    0.00\n",
        )


if __name__ == "__main__":
    unittest.main()
