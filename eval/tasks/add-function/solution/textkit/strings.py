"""Small string helpers."""


def title_case(text):
    """Capitalises the first letter of every word."""
    return " ".join(w[:1].upper() + w[1:] for w in text.split(" "))


def truncate(text, n):
    """At most n characters, ending with an ellipsis when cut."""
    if len(text) <= n:
        return text
    return text[: max(n - 1, 0)] + "…"


def slugify(text):
    """Lowercase, runs of other characters to one hyphen, no hyphens at the ends."""
    import re

    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
