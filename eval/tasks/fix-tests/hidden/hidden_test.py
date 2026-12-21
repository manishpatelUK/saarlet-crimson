import unittest

from calc import add, mean


class Hidden(unittest.TestCase):
    def test(self):
        self.assertEqual(add(-1, 1), 0)
        self.assertEqual(mean([2]), 2)
        self.assertEqual(mean([]), 0)
