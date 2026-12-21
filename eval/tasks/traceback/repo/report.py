import csv


def load(path):
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


def summary(rows):
    """Total amount per region, as lines sorted by region."""
    by_region = {}
    for row in rows:
        if not row["amount"]:
            continue
        by_region[row["region"]] += int(row["amount"])
    return "\n".join(f"{region}: {total}" for region, total in sorted(by_region.items()))


if __name__ == "__main__":
    print(summary(load("sales.csv")))
