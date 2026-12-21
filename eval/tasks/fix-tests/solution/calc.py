def add(a, b):
    return a + b


def mean(xs):
    """The average of xs; 0 for an empty list."""
    if not xs:
        return 0
    return sum(xs) / len(xs)
