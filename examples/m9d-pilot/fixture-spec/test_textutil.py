import unittest

import textutil


class ShortenTest(unittest.TestCase):
    def test_long_text_is_cut_to_the_limit(self):
        self.assertEqual(textutil.shorten("abcdefgh", 5), "abcd…")

    def test_long_text_with_a_wider_limit(self):
        self.assertEqual(textutil.shorten("abcdefghij", 8), "abcdefg…")


if __name__ == "__main__":
    unittest.main()
