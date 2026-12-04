#!/usr/bin/env python3
"""Extract one complete, checksum-verified JPEG from a serial monitor log."""

import argparse
import base64
import binascii
from pathlib import Path
import re
import zlib


def extract_jpeg(log):
    headers = list(re.finditer(rb"^JPEG_BEGIN bytes=([0-9]+) crc32=([0-9a-f]{8})$", log, re.M))
    ends = list(re.finditer(rb"^P4_CAMERA_V1_OK$", log, re.M))
    if len(headers) != 1 or len(ends) != 1 or headers[0].end() >= ends[0].start():
        raise ValueError("expected exactly one complete capture")
    header = headers[0]
    lines = log[header.end() + 1 : ends[0].start()].splitlines()
    prefix = b"JPEG_DATA "
    try:
        jpeg = b"".join(
            base64.b64decode(line[len(prefix) :], validate=True)
            for line in lines
            if line.startswith(prefix)
        )
    except binascii.Error as error:
        raise ValueError("invalid base64 payload") from error
    if len(jpeg) != int(header[1]) or zlib.crc32(jpeg) != int(header[2], 16):
        raise ValueError("JPEG length or CRC mismatch")
    if not jpeg.startswith(b"\xff\xd8") or not jpeg.endswith(b"\xff\xd9"):
        raise ValueError("missing JPEG markers")
    return jpeg


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial_log", type=Path)
    parser.add_argument("jpeg", type=Path, help="new output file")
    args = parser.parse_args()
    try:
        data = extract_jpeg(b"\n".join(args.serial_log.read_bytes().splitlines()))
        with args.jpeg.open("xb") as output:
            output.write(data)
    except (ValueError, OSError) as error:
        parser.exit(1, f"{error}\n")
    print(f"{args.jpeg}: {len(data)} bytes, CRC32 {zlib.crc32(data):08x}")


if __name__ == "__main__":
    main()
