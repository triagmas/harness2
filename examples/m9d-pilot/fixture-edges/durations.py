"""Duration helpers used by the M9-D W04 fixture."""


def parse_duration(text):
    """Return the whole number of seconds described by `text`."""
    hours = int(text.split("h")[0])
    return hours * 3600


def format_duration(seconds):
    """Render `seconds` in the canonical duration form."""
    hours, rest = divmod(seconds, 3600)
    minutes, secs = divmod(rest, 60)
    return f"{hours}h{minutes}m{secs}s"
