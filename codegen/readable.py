"""The last pass over what a generator writes, so clippy reads every literal as readable.

Long number literals are grouped, decimal in threes and hexadecimal and binary in fours, and string
literals are written in NFC.
"""

import re

import ucd

TOKEN = re.compile(
    r'b?r(#*)"(?:.|\n)*?"\1'
    r'|b?"(?:[^"\\]|\\[\s\S])*"'
    r"|b?'(?:[^'\\\n]|\\[^'\n]{1,10})'"
    r"|//[^\n]*"
    r"|\b0[xX][0-9a-fA-F_]+"
    r"|\b0[bB][01_]+"
    r"|\b\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?[\d_]+)?(?:[iuf](?:8|16|32|64|128|size))?(?![\w.])"
)


DECIMAL = re.compile(r"(\d[\d_]*)(?:\.(\d[\d_]*))?([eE][+-]?[\d_]+)?(\w*)")


def grouped(digits, size, from_left=False):
    """`digits` with an underscore between groups of `size`, counted from the right unless asked."""
    if len(digits) <= 5 or "_" in digits:
        return digits
    if from_left:
        return "_".join(digits[at : at + size] for at in range(0, len(digits), size))
    head = len(digits) % size or size
    return "_".join(
        [digits[:head]] + [digits[at : at + size] for at in range(head, len(digits), size)]
    )


def number(token):
    if token.startswith(("0x", "0X")):
        return token[:2] + grouped(token[2:], 4)
    if token.startswith(("0b", "0B")):
        return token[:2] + grouped(token[2:], 4)
    if token[0].isdigit():
        whole, fraction, exponent, suffix = DECIMAL.match(token).groups()
        dot = "." + grouped(fraction, 3, from_left=True) if fraction is not None else ""
        return grouped(whole, 3) + dot + (exponent or "") + suffix
    return token


def escaped(literal):
    """A string literal whose source is in NFC, with the same value."""
    if literal.isascii() or ucd.is_nfc(literal):
        return literal
    return "".join(
        f"\\u{{{ord(c):x}}}" if ucd.combining(c) or ucd.nfc(c) != c else c for c in literal
    )


def readable(token):
    if token.startswith(("b", "r", '"')) and token.endswith('"'):
        return escaped(token)
    return number(token)


def readable_source(text):
    """`text` with every long number grouped and every string in NFC, outside comments."""
    return TOKEN.sub(lambda match: readable(match.group(0)), text)


if __name__ == "__main__":
    assert readable_source("[1234567, 0x10ffff, 365.242189, 65536, 0x7f80]") == (
        "[1_234_567, 0x10_ffff, 365.242_189, 65536, 0x7f80]"
    )
    assert (
        readable_source('"1234567" // 1234567\n1234567u32') == '"1234567" // 1234567\n1_234_567u32'
    )
    assert (
        readable_source("x86_64 1e300 0b1111111100000000") == "x86_64 1e300 0b1111_1111_0000_0000"
    )
    assert readable_source("2.220446049250313e-16 0x243f6a8885a308d3u64 a.0") == (
        "2.220_446_049_250_313e-16 0x243f_6a88_85a3_08d3u64 a.0"
    )
    decomposed = '"e\u0301"'
    assert readable_source(decomposed) == '"e\\u{301}"'
    assert ucd.is_nfc(readable_source(decomposed))
    assert readable_source('"a\\\n    1234567" 1234567') == '"a\\\n    1234567" 1_234_567'
    print("ok")
