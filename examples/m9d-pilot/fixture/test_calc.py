import unittest

import calc


class AddTest(unittest.TestCase):
    def test_adds_two_numbers(self):
        self.assertEqual(calc.add(2, 3), 5)
