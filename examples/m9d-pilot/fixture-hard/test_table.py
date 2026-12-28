import unittest

import table


class RenderRowTest(unittest.TestCase):
    def test_row_is_compact(self):
        self.assertEqual(table.render_row(["a", "bb"]), "a,bb")


class RenderTableTest(unittest.TestCase):
    def test_table_stacks_rows(self):
        self.assertEqual(
            table.render_table([["a", "bb"], ["ccc", "d"]]),
            "a,bb\nccc,d",
        )


if __name__ == "__main__":
    unittest.main()
