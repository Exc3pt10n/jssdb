#!/usr/bin/env python3
"""Load a program to another address, as Windows does on every start: verschieben.py IN OUT

Wine always takes the address that the linker chose, and so hides wrong relocations. OUT is the same program with
another preferred address. Fails if IN has 32-bit relocations: a 64-bit program needs none, and GNU ld 2.41 writes
them for the offsets of thread-local variables, which then point anywhere."""
import struct
import sys

BASE = 0x7FF6_1234_0000

data = bytearray(open(sys.argv[1], "rb").read())
get = lambda form, at: struct.unpack_from("<" + form, data, at)
pe, = get("I", 0x3C)
count, = get("H", pe + 6)
optional = pe + 24
sections = [get("IIII", optional + get("H", pe + 20)[0] + 40 * i + 8) for i in range(count)]


def offset(address):
    return next(raw + address - start for _, start, size, raw in sections if start <= address < start + size)


base, = get("Q", optional + 24)
table, size = get("II", optional + 152)
if not size or not get("H", optional + 70)[0] & 0x40:
    sys.exit("the program cannot be loaded to another address")
at = offset(table)
end = at + size
kinds = {}
while at < end:
    page, length = get("II", at)
    if not length:
        break
    for entry in get(f"{(length - 8) // 2}H", at + 8):
        kind = entry >> 12
        kinds[kind] = kinds.get(kind, 0) + 1
        if kind == 10:
            place = offset(page + (entry & 0xFFF))
            struct.pack_into("<Q", data, place, (get("Q", place)[0] + BASE - base) % 2**64)
    at += length
if wrong := {k: n for k, n in kinds.items() if k not in (0, 10)}:
    sys.exit(f"relocations that a 64-bit program must not have (type: number): {wrong}")
struct.pack_into("<Q", data, optional + 24, BASE)
open(sys.argv[2], "wb").write(data)
