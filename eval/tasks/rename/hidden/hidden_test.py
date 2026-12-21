import unittest

from shop.orders import order_total
from shop.receipt import receipt


class Hidden(unittest.TestCase):
    def test(self):
        self.assertEqual(order_total([("pear", 2)]), 90)
        self.assertIn("total: 30", receipt([("apple", 1)]))
