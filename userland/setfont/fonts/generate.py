"""Rasterize printable ISO 8859-1 from the repository's DejaVu Sans Mono.

PSF2 layout and UTF-8 separators from PC Screen Font (Wikipedia).
The console contract §1.5 places the left pixel in the high bit.
"""
from pathlib import Path
from struct import pack

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent
SOURCE = HERE.parents[2] / 'fonts' / 'DejaVuSansMono.ttf'


def generate(height):
    face = ImageFont.truetype(str(SOURCE), 13)
    glyphs = bytearray()
    table = bytearray()
    for code in range(256):
        tile = Image.new('L', (8, 16))
        if 32 <= code < 127 or code >= 160:
            ImageDraw.Draw(tile).text((4, 12), chr(code), 255, font=face, anchor='ms')
            table.extend(chr(code).encode())
        table.append(255)
        tile = tile.resize((8, height), Image.Resampling.LANCZOS)
        glyphs.extend(tile.point(lambda v: 255 if v >= 96 else 0, '1').tobytes())
    header = pack('<8I', 0x864AB572, 0, 32, 1, 256, height, height, 8)
    (HERE / f'breen-8x{height}.psf').write_bytes(header + glyphs + table)


for size in (12, 16):
    generate(size)
