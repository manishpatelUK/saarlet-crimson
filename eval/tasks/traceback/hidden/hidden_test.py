import unittest

from report import summary


class Hidden(unittest.TestCase):
    def test(self):
        rows = [{"region": "b", "amount": "2"}, {"region": "a", "amount": "1"}, {"region": "b", "amount": "3"},
                {"region": "c", "amount": ""}]
        self.assertEqual(summary(rows), "a: 1\nb: 5")
