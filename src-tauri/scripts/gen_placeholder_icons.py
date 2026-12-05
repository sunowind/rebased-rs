#!/usr/bin/env python3
"""Generate placeholder RGBA PNG app icons for the Tauri bundle check."""
import struct
import zlib

COLOR = (63, 81, 181, 255)  # placeholder indigo


def chunk(tag: bytes, data: bytes) -> bytes:
    body = tag + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)


def write_png(path: str, size: int) -> None:
    row = b"".join(struct.pack("4B", *COLOR) for _ in range(size))
    raw = b"".join(b"\x00" + row for _ in range(size))
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )
    with open(path, "wb") as f:
        f.write(png)
    print(f"wrote {path} ({size}x{size})")


if __name__ == "__main__":
    write_png("icons/32x32.png", 32)
    write_png("icons/128x128.png", 128)
    write_png("icons/128x128@2x.png", 256)
    write_png("icons/icon.png", 512)
