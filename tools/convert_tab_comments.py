#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Export a local tag_comments.tsv from a read-only PvfTabComments.bin database."""

import sqlite3
import sys
from pathlib import Path
from urllib.parse import quote


def escape_tsv(val: str) -> str:
    return (
        val.replace("\\", "\\\\")
        .replace("\t", "\\t")
        .replace("\r", "\\r")
        .replace("\n", "\\n")
    )


def main() -> int:
    if len(sys.argv) < 2:
        print("Usage: convert_tab_comments.py SOURCE.bin [OUTPUT.tsv]", file=sys.stderr)
        return 2
    src = Path(sys.argv[1])
    dst = Path(sys.argv[2]) if len(sys.argv) > 2 else src.with_name("tag_comments.tsv")

    if not src.is_file():
        print(f"ERROR: source file not found: {src}", file=sys.stderr)
        return 1

    # Open strictly read-only via SQLite URI
    uri = "file:" + quote(src.as_posix()) + "?mode=ro"
    conn = sqlite3.connect(uri, uri=True)
    cur = conn.cursor()

    cur.execute("SELECT COUNT(*) FROM pvf_comment")
    total_rows = cur.fetchone()[0]

    cur.execute(
        """
        SELECT Section, PvfCommentType, FileType, Comment, Authors
        FROM pvf_comment
        ORDER BY Id ASC
        """
    )

    dst.parent.mkdir(parents=True, exist_ok=True)
    written = 0
    empty_sections = 0

    with dst.open("w", encoding="utf-8", newline="\n") as f:
        for section, comment_type, file_type, comment, authors in cur.fetchall():
            sec = "" if section is None else str(section).strip()
            if not sec:
                empty_sections += 1
                continue
            ct = "" if comment_type is None else str(comment_type)
            ft = "" if file_type is None else str(file_type)
            cmt = "" if comment is None else str(comment)
            auth = "" if authors is None else str(authors)
            f.write(
                f"{escape_tsv(sec)}\t{escape_tsv(ct)}\t{escape_tsv(ft)}\t{escape_tsv(cmt)}\t{escape_tsv(auth)}\n"
            )
            written += 1

    conn.close()
    size = dst.stat().st_size
    print(f"total={total_rows}, empty_sections={empty_sections}, written={written}, size={size} B")
    if written != total_rows - empty_sections:
        print("ERROR: written count mismatch!", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
