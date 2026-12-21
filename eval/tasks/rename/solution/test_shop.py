import unittest

from shop.orders import order_total
from shop.receipt import receipt


class TestShop(unittest.TestCase):
    def test_total(self):
        self.assertEqual(order_total([("apple", 2), ("fig", 1)]), 140)

    def test_receipt(self):
        self.assertTrue(receipt([("pear", 1)]).endswith("total: 45"))


if __name__ == "__main__":
    unittest.main()
