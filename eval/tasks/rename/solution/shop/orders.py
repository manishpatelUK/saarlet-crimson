from shop.prices import price_of


def order_total(items):
    """The order's total price: items is a list of (sku, quantity)."""
    return sum(price_of(sku) * qty for sku, qty in items)
