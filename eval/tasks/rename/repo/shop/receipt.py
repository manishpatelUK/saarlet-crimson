from shop.orders import get_total


def receipt(items):
    lines = [f"{sku} x{qty}" for sku, qty in items]
    lines.append(f"total: {get_total(items)}")
    return "\n".join(lines)
