import unittest

from textkit.strings import slugify


class Hidden(unittest.TestCase):
    def test(self):
        self.assertEqual(slugify("Hello, World!"), "hello-world")
        self.assertEqual(slugify("  --Rust & Python 3.12--  "), "rust-python-3-12")
        self.assertEqual(slugify("already-a-slug"), "already-a-slug")
        self.assertEqual(slugify(""), "")
