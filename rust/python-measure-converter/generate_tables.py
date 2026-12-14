import re
import string
import unicodedata
from pathlib import Path

N = 0x110000


def ranges(pred):
    out = []
    start = None
    for c in range(N + 1):
        ok = c < N and pred(c)
        if ok and start is None:
            start = c
        if not ok and start is not None:
            out.append((start, c - 1))
            start = None
    return out


def is_surrogate(c):
    return 0xD800 <= c <= 0xDFFF


w = ranges(lambda c: re.fullmatch(r"\w", chr(c)) is not None)
s = ranges(lambda c: re.fullmatch(r"\s", chr(c)) is not None)
d = ranges(lambda c: re.fullmatch(r"\d", chr(c)) is not None)
np_ = ranges(lambda c: not chr(c).isprintable())
zeros = [c for c in range(N) if re.fullmatch(r"\d", chr(c)) and unicodedata.decimal(chr(c)) == 0]
for c in range(N):
    if re.fullmatch(r"\d", chr(c)):
        z = max(x for x in zeros if x <= c)
        assert unicodedata.decimal(chr(c)) == c - z, hex(c)
ci = {}
for letter in string.ascii_lowercase:
    ci[letter] = [c for c in range(128, N) if re.fullmatch(letter, chr(c), re.I)]
    assert [c for c in range(128) if re.fullmatch(letter, chr(c), re.I)] == sorted(
        [ord(letter), ord(letter.upper())]
    )
up = [
    (c, chr(c).upper()) for c in range(128, N) if not is_surrogate(c) and chr(c).upper().isascii()
]
variants = sorted({c for v in ci.values() for c in v})
low = [(c, chr(c).lower()) for c in variants]
upv = [(c, chr(c).upper()) for c in variants]
nf = []
for c in range(128, N):
    if is_surrogate(c):
        continue
    r = unicodedata.normalize("NFKD", chr(c)).encode("ascii", "ignore").decode()
    if r:
        nf.append((c, r))


def rs(name, rr):
    body = "".join(f"    (0x{a:X}, 0x{b:X}),\n" for a, b in rr)
    return f"pub const {name}: &[(u32, u32)] = &[\n{body}];\n\n"


def lit(text):
    return "".join(
        ch
        if ch.isascii() and ch.isalnum() or ch in " _-.,;:()+=!?<>[]{}|~^&%$#@`'"
        else "\\u{" + format(ord(ch), "X") + "}"
        for ch in text
    )


def pairs(name, items):
    body = "".join(f'    (0x{c:X}, "{lit(t)}"),\n' for c, t in items)
    return f"pub const {name}: &[(u32, &str)] = &[\n{body}];\n\n"


out = rs("WORD", w) + rs("SPACE", s) + rs("DECIMAL", d) + rs("NON_PRINTABLE", np_)
out += (
    "pub const DECIMAL_ZEROS: &[u32] = &[\n" + "".join(f"    0x{z:X},\n" for z in zeros) + "];\n\n"
)
out += "pub const CASE_VARIANTS: &[(char, &[char])] = &[\n"
for letter, v in ci.items():
    if v:
        chars = ", ".join("'\\u{" + format(c, "X") + "}'" for c in v)
        out += f"    ('{letter}', &[{chars}]),\n"
out += "];\n\n"
out += pairs("UPPER_ASCII", up)
out += pairs("VARIANT_LOWER", low)
out += pairs("VARIANT_UPPER", upv)
out += pairs("NFKD_ASCII", nf).rstrip("\n") + "\n"
assert "//" not in out and "/*" not in out
assert unicodedata.unidata_version == "16.0.0", unicodedata.unidata_version
path = Path(__file__).resolve().parent / "src" / "tables.rs"
path.write_text(out, encoding="utf-8", newline="\n")
