"""Categories and normalization from the pinned UCD, for the generators that ask about characters.

Python's own `unicodedata` follows the interpreter's Unicode version, so these read the release
`versions.py` names. Normalization is the algorithm of UAX #15.
"""

import functools
import os

from download import download
from versions import UCD, UCD_CACHE

# Hangul syllables are composed by arithmetic, not by the table.
S_BASE, L_BASE, V_BASE, T_BASE = 0xAC00, 0x1100, 0x1161, 0x11A7
L_COUNT, V_COUNT, T_COUNT = 19, 21, 28
N_COUNT = V_COUNT * T_COUNT
S_COUNT = L_COUNT * N_COUNT


def text(name):
    """One file of the release, fetched into the cache on first use."""
    path = os.path.join(UCD_CACHE, name)
    if not os.path.exists(path):
        os.makedirs(os.path.dirname(path) or UCD_CACHE, exist_ok=True)
        download(UCD + name, path)
    with open(path, encoding="utf-8") as handle:
        return handle.read()


@functools.cache
def _categories():
    table = ["Cn"] * 0x110000
    for line in text("extracted/DerivedGeneralCategory.txt").splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        points, value = (part.strip() for part in line.split(";"))
        first, _, last = points.partition("..")
        for code in range(int(first, 16), int(last or first, 16) + 1):
            table[code] = value
    return table


@functools.cache
def _unicode_data():
    """`(combining classes, canonical decompositions)`, each by code point."""
    classes, decompositions = {}, {}
    for line in text("UnicodeData.txt").splitlines():
        fields = line.split(";")
        code = int(fields[0], 16)
        if fields[3] != "0":
            classes[code] = int(fields[3])
        if fields[5] and not fields[5].startswith("<"):
            decompositions[code] = [int(part, 16) for part in fields[5].split()]
    return classes, decompositions


@functools.cache
def _compositions():
    """`{(first, second): composite}` for every pair a canonical decomposition makes."""
    excluded = set()
    for line in text("DerivedNormalizationProps.txt").splitlines():
        line = line.split("#", 1)[0].strip()
        if not line.endswith("Full_Composition_Exclusion"):
            continue
        points = line.split(";")[0].strip()
        first, _, last = points.partition("..")
        excluded.update(range(int(first, 16), int(last or first, 16) + 1))
    _, decompositions = _unicode_data()
    return {
        tuple(parts): code
        for code, parts in decompositions.items()
        if len(parts) == 2 and code not in excluded
    }


def category(code):
    """The general category of a code point, `Cn` past the last one."""
    return _categories()[code] if code < 0x110000 else "Cn"


def combining(character):
    """The canonical combining class of a character."""
    return _unicode_data()[0].get(ord(character), 0)


def _decompose(code, out):
    if S_BASE <= code < S_BASE + S_COUNT:
        index = code - S_BASE
        out.append(L_BASE + index // N_COUNT)
        out.append(V_BASE + index % N_COUNT // T_COUNT)
        if index % T_COUNT:
            out.append(T_BASE + index % T_COUNT)
        return
    parts = _unicode_data()[1].get(code)
    if parts is None:
        out.append(code)
        return
    for part in parts:
        _decompose(part, out)


def _decomposed(string):
    classes = _unicode_data()[0]
    codes = []
    for character in string:
        _decompose(ord(character), codes)
    # Each run of nonzero classes is sorted by class, the sort keeping equal classes in order.
    at = 0
    while at < len(codes):
        if classes.get(codes[at], 0) == 0:
            at += 1
            continue
        end = at
        while end < len(codes) and classes.get(codes[end], 0) != 0:
            end += 1
        codes[at:end] = sorted(codes[at:end], key=classes.__getitem__)
        at = end
    return codes


def _pair(first, second):
    if L_BASE <= first < L_BASE + L_COUNT and V_BASE <= second < V_BASE + V_COUNT:
        return S_BASE + ((first - L_BASE) * V_COUNT + second - V_BASE) * T_COUNT
    is_lv = S_BASE <= first < S_BASE + S_COUNT and (first - S_BASE) % T_COUNT == 0
    if is_lv and T_BASE < second < T_BASE + T_COUNT:
        return first + second - T_BASE
    return _compositions().get((first, second))


def nfd(string):
    """The canonical decomposition of a string."""
    return "".join(map(chr, _decomposed(string)))


def nfc(string):
    """The canonical composition of a string."""
    classes = _unicode_data()[0]
    out = []
    starter, last = None, -1
    for code in _decomposed(string):
        kind = classes.get(code, 0)
        # Not blocked from the starter, nothing between them having a class of zero or this one's.
        if starter is not None and (last == -1 or last < kind):
            composite = _pair(out[starter], code)
            if composite is not None:
                out[starter] = composite
                continue
        if kind == 0:
            starter, last = len(out), -1
        else:
            last = kind
        out.append(code)
    return "".join(map(chr, out))


def is_nfc(string):
    """Whether a string is in canonical composition already."""
    return nfc(string) == string
