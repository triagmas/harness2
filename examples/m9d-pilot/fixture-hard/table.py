"""Fixed-width table rows for terminal output."""

import formatting


def render_row(cells):
    """One table row: cells separated by a bare comma, with no spaces."""
    return formatting.join(cells)


def render_table(rows):
    """One row per line, rows in the given order."""
    return "\n".join(render_row(row) for row in rows)
