import unittest

from mathx import cube, half, square


class TestMathx(unittest.TestCase):
    def test_square(self):
        self.assertEqual(square(3), 9)

    def test_half(self):
        self.assertEqual(half(3), 1.5)

    def test_cube(self):
        self.assertEqual(cube(2), 8)


if __name__ == "__main__":
    unittest.main()
