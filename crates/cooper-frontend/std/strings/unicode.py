#!/usr/bin/env python3
"""Generates unicode.coop, the Unicode tables of std.chars, from the Unicode Character Database.

    python3 unicode.py <ucd-dir> > unicode.coop

<ucd-dir> holds UnicodeData.txt, PropList.txt, DerivedCoreProperties.txt, and SpecialCasing.txt
of the version named in VERSION, from https://www.unicode.org/Public/<VERSION>/ucd/.
"""

import sys
from pathlib import Path

VERSION = "17.0.0"


def records(path):
    for line in Path(path).read_text().splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            yield [field.strip() for field in line.split(";")]


def code_points(field):
    lo, _, hi = field.partition("..")
    return range(int(lo, 16), int(hi or lo, 16) + 1)


def unicode_data(ucd):
    """Each code point's general category and simple case mappings. A range given by its
    `First>` and `Last>` lines has the first line's properties."""
    category, upper, lower = {}, {}, {}
    first = None
    for fields in records(ucd / "UnicodeData.txt"):
        c = int(fields[0], 16)
        if fields[1].endswith("First>"):
            first = c
            continue
        for d in range(first if fields[1].endswith("Last>") else c, c + 1):
            category[d] = fields[2]
        if fields[12]:
            upper[c] = int(fields[12], 16)
        if fields[13]:
            lower[c] = int(fields[13], 16)
    return category, upper, lower


def prop(path, name):
    return {c for fields in records(path) if fields[1] == name for c in code_points(fields[0])}


def boundaries(chars):
    """The set as the code points where membership flips: [start, end + 1, start, end + 1, …]."""
    out = []
    for c in sorted(chars):
        if out and out[-1] == c:
            out[-1] = c + 1
        else:
            out += [c, c + 1]
    return out


def runs(mapping):
    """The mapping as runs (start, count, delta, stride): `count` code points from `start`,
    `stride` apart, each mapped to itself plus `delta`."""
    out = []
    for c in sorted(mapping):
        delta = mapping[c] - c
        if out:
            start, count, d, stride = out[-1]
            last = start + (count - 1) * stride
            if d == delta and (count == 1 and c - last in (1, 2) or count > 1 and c - last == stride):
                out[-1] = (start, count + 1, d, c - last)
                continue
        out.append((c, 1, delta, 1))
    return out


def special(ucd, column):
    """The unconditional full case mappings of SpecialCasing.txt that differ from the simple ones:
    those to more than one char."""
    out = {}
    for fields in records(ucd / "SpecialCasing.txt"):
        if len(fields) > 5 and fields[4]:
            continue  # conditional: language-specific, or Final_Sigma, which the code handles
        to = [int(c, 16) for c in fields[column].split()]
        if len(to) > 1:
            out[int(fields[0], 16)] = "".join(chr(c) for c in to)
    return out


def array(name, ty, values, per_line):
    lines = [", ".join(values[i:i + per_line]) for i in range(0, len(values), per_line)]
    body = ",\n    ".join(lines)
    return f"const {name}: {ty}[{len(values)}] = [\n    {body},\n]\n"


# A constant static array is a value, so passing one to a function would copy it: each table
# gets its own function, which indexes it in place.

def set_lookup(function, table):
    return f"""
func {function}(c: u32): bool {{
    lo := 0
    hi := {table}.length()
    while lo < hi do {{
        mid := (lo + hi) / 2
        if {table}[mid] <= c then lo = mid + 1 else hi = mid
    }}
    return lo % 2 == 1
}}
"""


def run_lookup(function, table):
    return f"""
func {function}(c: u32): u32 {{
    lo := 0
    hi := {table}.length() / 4
    while lo < hi do {{
        mid := (lo + hi) / 2
        if u32({table}[4 * mid]) <= c then lo = mid + 1 else hi = mid
    }}
    if lo == 0 then return c
    at := 4 * (lo - 1)
    offset := c - u32({table}[at])
    stride := u32({table}[at + 3])
    if offset >= u32({table}[at + 1]) * stride or offset % stride != 0 then return c
    return u32(i32(c) + {table}[at + 2])
}}
"""


def special_lookup(function, keys, texts):
    return f"""
func {function}(c: u32): Maybe string {{
    lo := 0
    hi := {keys}.length()
    while lo < hi do {{
        mid := (lo + hi) / 2
        if {keys}[mid] < c then lo = mid + 1 else hi = mid
    }}
    return if lo < {keys}.length() and {keys}[lo] == c then Some({texts}[lo]) else None
}}
"""


def main():
    ucd = Path(sys.argv[1])
    category, upper, lower = unicode_data(ucd)
    derived = ucd / "DerivedCoreProperties.txt"
    sets = {
        "letter": {c for c, cat in category.items() if cat.startswith("L")},
        "digit": {c for c, cat in category.items() if cat == "Nd"},
        "upper": prop(derived, "Uppercase"),
        "lower": prop(derived, "Lowercase"),
        "space": prop(ucd / "PropList.txt", "White_Space"),
        "cased": prop(derived, "Cased"),
        "caseIgnorable": prop(derived, "Case_Ignorable"),
    }
    out = [
        "#private\n\n",
        f"# Generated by unicode.py from the Unicode Character Database {VERSION}; do not edit.\n",
        "#\n",
        "# A set of chars is the code points where membership flips: a char is in the set when an odd\n",
        "# number of them are at most its code point. A simple case mapping is runs of four numbers:\n",
        "# `count` code points from `start`, `stride` apart, each mapping to its code point plus `delta`.\n",
    ]
    for function, chars in sets.items():
        table = "".join("_" + c if c.isupper() else c.upper() for c in function)
        out.append("\n" + array(table, "u32", [hex(c) for c in boundaries(chars)], 8))
        out.append(set_lookup(function, table))
    for function, table, mapping in (("simpleUpper", "TO_UPPER", upper), ("simpleLower", "TO_LOWER", lower)):
        values = [str(v) for run in runs(mapping) for v in run]
        out.append("\n" + array(table, "i32", values, 8))
        out.append(run_lookup(function, table))
    # The full case mappings to more than one char, by the chars mapped.
    for function, table, column in (("specialUpper", "SPECIAL_UPPER", 3), ("specialLower", "SPECIAL_LOWER", 1)):
        mapping = special(ucd, column)
        keys = sorted(mapping)
        out.append("\n" + array(table, "u32", [hex(c) for c in keys], 8))
        out.append(array(table + "_TEXT", "string", ['"' + mapping[k] + '"' for k in keys], 4))
        out.append(special_lookup(function, table, table + "_TEXT"))
    sys.stdout.write("".join(out))


main()
