#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check tracked/source candidates or staged blobs without printing sensitive values."""
import argparse
import re
import subprocess
from pathlib import Path
from struct import unpack_from

PATTERNS = {
    "absolute Windows path": re.compile(r"(?<![A-Za-z0-9])[A-Za-z]:[\\/](?!/)"),
    "personal home path": re.compile(r"(?:/Users/|/home/)[^/\s\"']+"),
    "access token": re.compile(r"(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|A(?:KIA|SIA)[A-Z0-9]{16})"),
    "private key payload": re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----\s+[A-Za-z0-9+/=]{32,}"),
    "literal credential": re.compile(r"(?i)(?:password|api_key|client_secret|access_token)\s*[:=]\s*[\"'][^\"'\s]{8,}[\"']"),
}
EMAIL = re.compile(r"[A-Za-z0-9_.+-]+@([A-Za-z0-9.-]+\.[A-Za-z]{2,})")
EXAMPLE_DOMAINS = {"example.com", "example.net", "example.org"}
LOCAL_NAMES = {"sk.dat", "tag_comments.tsv", "praseinfo.xml", "mcp-bridge.json"}
PUBLIC_TAG_LIBRARY = "assets/tag_comments.tsv"
BUNDLED_DICTIONARIES = {PUBLIC_TAG_LIBRARY, "assets/PraseInfo.xml"}
LOCAL_SUFFIXES = {".pvf", ".npk", ".reference", ".bak", ".exe", ".dll", ".pdb", ".idb", ".i64", ".idx", ".log"}
LOCAL_DIRS = {"private-artifacts", "diagnostics-v1", "mcp-sessions", "recovery", "pvf-index", "npk-index"}
REVIEWED_PNGS = {
    "assets/about-avatar.png",
    "docs/screenshots/pvf-editor.png",
    "docs/screenshots/pvf-tags.png",
    "docs/screenshots/pvf-quests.png",
    "docs/screenshots/npk-image.png",
    "docs/screenshots/showcase-bookmarks.png",
    "docs/screenshots/showcase-modern-quest.png",
    "docs/screenshots/showcase-npc-shop.png",
    "docs/screenshots/showcase-npk-frames.png",
    "docs/screenshots/showcase-quest-chain.png",
    "docs/screenshots/showcase-script-editor.png",
    "docs/screenshots/showcase-skill-tree.png",
    "docs/screenshots/showcase-tag-picker.png",
    "docs/screenshots/showcase-tile-asrahan.png",
    "docs/screenshots/showcase-tile-whitenight.png",
}


def png_has_only_image_data(data: bytes) -> bool:
    if not data.startswith(b'\x89PNG\r\n\x1a\n'):
        return False
    pos = 8
    while pos + 12 <= len(data):
        size, kind = unpack_from('>I4s', data, pos)
        pos += size + 12
        if kind == b'IEND':
            return size == 0 and pos == len(data)
        if kind not in (b'IHDR', b'IDAT', b'PLTE', b'tRNS'):
            return False
    return False


def is_reviewed_image_format(name: str, data: bytes) -> bool:
    if name in REVIEWED_PNGS:
        return png_has_only_image_data(data)
    if not name.startswith('assets/icons/'):
        return False
    if name.endswith('.png'):
        return png_has_only_image_data(data)
    if not name.endswith('.ico') or len(data) < 6 or data[:4] != b'\0\0\x01\0':
        return False
    count = unpack_from('<H', data, 4)[0]
    first_image = 6 + 16 * count
    if count == 0 or first_image > len(data):
        return False
    for index in range(count):
        size, offset = unpack_from('<II', data, 14 + 16 * index)
        if offset != first_image or not png_has_only_image_data(data[offset:offset + size]):
            return False
        first_image += size
    return first_image == len(data)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staged", action="store_true", help="inspect complete staged tree, not only diff lines")
    args = parser.parse_args()
    root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"]).decode().strip())
    cmd = ["git", "ls-files", "-z"] if args.staged else ["git", "ls-files", "-co", "--exclude-standard", "-z"]
    files = sorted(set(filter(None, subprocess.check_output(cmd, cwd=root).decode().split("\0"))))
    count = 0
    for name in files:
        if name == "tools/check_privacy.py":
            continue  # The scanner itself necessarily contains signature literals.
        if args.staged:
            data = subprocess.check_output(["git", "show", f":{name}"], cwd=root)
        else:
            path = root / name
            if not path.is_file():
                continue
            data = path.read_bytes()
        relative_path = Path(name.lower())
        filename = relative_path.name
        if (
            (filename in LOCAL_NAMES and name not in BUNDLED_DICTIONARIES)
            or (filename == ".env" or filename.startswith(".env.") and filename != ".env.example")
            or ".local." in filename
            or relative_path.suffix in LOCAL_SUFFIXES
            or LOCAL_DIRS.intersection(relative_path.parts[:-1])
        ):
            print(f"{name}: local input or generated file")
            count += 1
            continue
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            if is_reviewed_image_format(name, data):
                continue
            print(f"{name}: binary file requires manual privacy review")
            count += 1
            continue
        if name == PUBLIC_TAG_LIBRARY:
            for line, row in enumerate(text.splitlines(), 1):
                if len(row.split("\t")) != 4:
                    print(f"{name}:{line}: expected four public tag fields")
                    count += 1
        for label, pattern in PATTERNS.items():
            for match in pattern.finditer(text):
                line = text.count("\n", 0, match.start()) + 1
                print(f"{name}:{line}: {label}")
                count += 1
        for match in EMAIL.finditer(text):
            domain = match[1].lower()
            if domain not in EXAMPLE_DOMAINS and not domain.endswith(".invalid"):
                line = text.count("\n", 0, match.start()) + 1
                print(f"{name}:{line}: email address requires review")
                count += 1
    print(f"Privacy scan: {len(files)} files, {count} findings; values suppressed")
    return int(count != 0)

if __name__ == "__main__":
    raise SystemExit(main())
