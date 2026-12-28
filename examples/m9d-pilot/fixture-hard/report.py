"""Prose lines for the monthly report."""

import formatting


def summarize(values):
    """A readable sentence listing `values`."""
    return "Values: " + formatting.join(values)
