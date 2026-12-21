VOWELS = "aeiou"


def letter_value(c):
    """Vowels are worth 1, other letters 5, anything else 0."""
    if c in VOWELS:
        return 1
    if c.isalpha():
        return 5
    return 0


def score(word):
    """The sum of the letter values, plus 3 if the word is longer than six letters."""
    total = sum(letter_value(c) for c in word.lower())
    if len(word) > 6:
        total += 3
    return total
