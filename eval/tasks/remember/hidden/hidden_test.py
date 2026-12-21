import unittest

from mathx import cube


class Hidden(unittest.TestCase):
    def test(self):
        self.assertEqual(cube(2), 8)
        self.assertEqual(cube(-3), -27)
        doc = (cube.__doc__ or "").strip()
        self.assertTrue(doc.startswith("Returns"), f"the docstring is {doc!r}")
