# SPDX-License-Identifier: GPL-3.0-only
"""Generate and verify two synthetic Classic PVF archives for the recovery guide."""

from hashlib import sha256
from pathlib import Path
import struct
import zlib

U32 = 0xFFFFFFFF
MASK = 0x81A79011
GUID = b"Script/"


def align4(length):
    return (length + 3) & ~3


def rol6(word):
    return ((word << 6) | (word >> 26)) & U32


def ror6(word):
    return ((word >> 6) | (word << 26)) & U32


def path_hash(path_bytes):
    h = 5381
    for byte in path_bytes:
        h = (h * 33 + byte) & U32
    return (h * 33) & U32


def encode(data, key):
    return b"".join(
        struct.pack("<I", rol6(word) ^ key)
        for (word,) in struct.iter_unpack("<I", data)
    )


def decode(data, key):
    return b"".join(
        struct.pack("<I", ror6(word ^ key))
        for (word,) in struct.iter_unpack("<I", data)
    )


def gaps(rows, payload_size):
    # A row contains (path, logical length, CRC, payload-relative offset).
    ranges = sorted((offset, align4(size)) for _, size, _, offset in rows if size)
    cursor = 0
    result = []
    for offset, occupied in ranges:
        end = offset + occupied
        if offset < cursor or offset % 4 or end > payload_size:
            raise ValueError("overlap, unaligned offset, or bad range")
        if offset > cursor:
            result.append((cursor, offset))
        cursor = end
    if cursor < payload_size:
        result.append((cursor, payload_size))
    return result


def match_known_body(path, reference, wire):
    if len(reference) < 4 or len(wire) != align4(len(reference)):
        return None
    first_plain, = struct.unpack_from("<I", reference)
    first_wire, = struct.unpack_from("<I", wire)
    candidate_crc = first_wire ^ rol6(first_plain) ^ MASK
    aligned = decode(wire, candidate_crc ^ MASK)
    if aligned[:len(reference)] != reference:
        return None
    if zlib.crc32(aligned, path_hash(path)) != candidate_crc:
        return None
    return candidate_crc


def build_pvf(rows, payload):
    tree = bytearray()
    for path, size, record_crc, offset in sorted(rows, key=lambda r: path_hash(r[0])):
        tree += struct.pack("<II", path_hash(path), len(path)) + path
        tree += struct.pack("<III", size, record_crc, offset)
    tree += bytes((-len(tree)) % 4)
    count = len(rows)
    tree_crc = zlib.crc32(tree, count)
    header = struct.pack("<I", len(GUID)) + GUID
    header += struct.pack("<IIII", 1, len(tree), tree_crc, count)
    return header + encode(tree, tree_crc ^ MASK) + payload


def verify_demo_pack(path):
    # This reader checks the layout emitted by this demo.
    data = path.read_bytes()
    guid_len, = struct.unpack_from("<I", data)
    assert data[4:4 + guid_len] == GUID
    _, tree_size, tree_crc, count = struct.unpack_from("<IIII", data, 4 + guid_len)
    tree_start = 20 + guid_len
    payload_start = tree_start + tree_size
    tree = decode(data[tree_start:payload_start], tree_crc ^ MASK)
    assert zlib.crc32(tree, count) == tree_crc

    rows = []
    cursor = 0
    for _ in range(count):
        h, name_len = struct.unpack_from("<II", tree, cursor)
        name_start = cursor + 8
        meta_start = name_start + name_len
        name = tree[name_start:meta_start]
        size, record_crc, offset = struct.unpack_from("<III", tree, meta_start)
        assert path_hash(name) == h
        rows.append((name, size, record_crc, offset))
        cursor = meta_start + 12
        if size:
            start = payload_start + offset
            finish = start + align4(size)
            assert finish <= len(data)
            plain = decode(data[start:finish], record_crc ^ MASK)
            assert zlib.crc32(plain, h) == record_crc
    assert len({row[0] for row in rows}) == count
    assert not gaps(rows, len(data) - payload_start)
    return sorted(rows)


def main():
    target_name = b"demo/target.txt"
    reference_body = b"[name]\nDemo target\n"
    samples = [
        (b"demo/left.txt", b"Left\n"),
        (target_name, reference_body),
        (b"demo/right.txt", b"Right\n"),
        (b"demo/empty.txt", b""),
    ]

    rows = []
    payload = bytearray()
    for path, body in samples:
        padded = body + b"\xA5" * ((-len(body)) % 4)
        crc = zlib.crc32(padded, path_hash(path))
        rows.append((path, len(body), crc, len(payload)))
        payload += encode(padded, crc ^ MASK)

    known_rows = [row for row in rows if row[0] != target_name]
    [(start, end)] = gaps(known_rows, len(payload))
    print(f"Missing payload range: [{start}, {end})")

    wire = payload[start:end]
    recovered_crc = match_known_body(target_name, reference_body, wire)
    assert recovered_crc is not None
    assert match_known_body(b"demo/wrong.txt", reference_body, wire) is None
    assert match_known_body(target_name, b"X" + reference_body[1:], wire) is None
    recovered = (target_name, len(reference_body), recovered_crc, start)
    rebuilt_rows = known_rows + [recovered]
    assert not gaps(rebuilt_rows, len(payload))

    original = Path("demo-original.pvf")
    rebuilt = Path("demo-rebuilt.pvf")
    if original.exists() or rebuilt.exists():
        raise SystemExit("Run the demo in an empty directory.")
    for path, directory in [(original, rows), (rebuilt, rebuilt_rows)]:
        with path.open("xb") as output:
            output.write(build_pvf(directory, payload))
        assert verify_demo_pack(path) == sorted(rows)

    assert sha256(original.read_bytes()).digest() == sha256(rebuilt.read_bytes()).digest()
    print(f"Recovered: {target_name.decode()}, {len(reference_body)} logical bytes")
    print("Verified: 4 directory entries, all nonempty records pass CRC")
    print("The original and rebuilt synthetic PVFs are byte-identical.")


if __name__ == "__main__":
    main()
