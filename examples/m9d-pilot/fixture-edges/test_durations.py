import unittest

import durations


class ParseDurationTest(unittest.TestCase):
    def test_hours_and_minutes(self):
        self.assertEqual(durations.parse_duration("1h30m"), 5400)

    def test_seconds_only(self):
        self.assertEqual(durations.parse_duration("45s"), 45)

    def test_every_unit_once(self):
        self.assertEqual(durations.parse_duration("1h2m5s"), 3725)


class FormatDurationTest(unittest.TestCase):
    def test_every_unit_non_zero(self):
        self.assertEqual(durations.format_duration(3725), "1h2m5s")

    def test_round_trip(self):
        self.assertEqual(durations.parse_duration(durations.format_duration(3725)), 3725)


if __name__ == "__main__":
    unittest.main()
