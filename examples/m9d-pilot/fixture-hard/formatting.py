"""Formatting helpers shared by the report and the table modules."""


def join(parts):
    """Join strings into one line."""
    return ",".join(parts)


def indent(text, level=1):
    """Indent one line by `level` two-space steps."""
    return " " * (2 * level) + text
