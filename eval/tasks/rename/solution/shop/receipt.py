from shop.orders import order_total


def receipt(items):
    lines = [f"{sku} x{qty}" for sku, qty in items]
    lines.append(f"total: {order_total(items)}")
    return "\n".join(lines)
