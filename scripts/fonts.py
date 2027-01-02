#!/usr/bin/env python3
"""The fonts of fonts/ that come from a release as they are, and the one that is cut from a larger one.

  scripts/fonts.py check              the files are those that SOURCES and CUT give
  scripts/fonts.py make [--from DIR]  fetch the releases into DIR, check them, and write the files again

Each release is named by its address, which has a version in it, and by its SHA-256. docs/gui/fonts.md says what each
file is for and what it costs. The cut (`cut`) is written from the OpenType specification 1.9.1: "glyf", "gvar", with
"OpenType Font Variations Common Table Formats", "avar", "cmap", "GSUB", and "name".
"""
import argparse
import hashlib
import struct
import sys
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOTO = 'https://github.com/notofonts'
CJK = 'https://raw.githubusercontent.com/notofonts/noto-cjk/Sans2.004'

# name: (address, SHA-256)
RELEASES = {
    'NotoSans-v2.015.zip': (
        f'{NOTO}/latin-greek-cyrillic/releases/download/NotoSans-v2.015/NotoSans-v2.015.zip',
        '0c34df072a3fa7efbb7cbf34950e1f971a4447cffe365d3a359e2d4089b958f5'),
    'NotoSerif-v2.015.zip': (
        f'{NOTO}/latin-greek-cyrillic/releases/download/NotoSerif-v2.015/NotoSerif-v2.015.zip',
        '0e9a43c8a4b94ac76f55069ed1d7385bbcaf6b99527a94deb5619e032b7e76c1'),
    'NotoSansMath-v3.000.zip': (
        f'{NOTO}/math/releases/download/NotoSansMath-v3.000/NotoSansMath-v3.000.zip',
        'ac351837b41f8a897f020b97fb0f075ad574c1e9669fb5839ada1f92fd748356'),
    'dejavu-fonts-ttf-2.37.zip': (
        'https://github.com/dejavu-fonts/dejavu-fonts/releases/download/version_2_37/dejavu-fonts-ttf-2.37.zip',
        '7576310b219e04159d35ff61dd4a4ec4cdba4f35c00e002a136f00e96a908b0a'),
    'Noto-COLRv1.ttf': (
        'https://raw.githubusercontent.com/googlefonts/noto-emoji/v2.051/fonts/Noto-COLRv1.ttf',
        '0ae57fe58645638523ba35f388d93739d292539a9acb84df5700c81b1e1a28d2'),
}
# The same glyphs in three files, each with the forms of one language for the letters that they share.
CJK_FILES = {
    'jp': '240c9b83bf7b386edbae39995ae7e068ed4583f484d92e4a74c34158b5f27b1a',
    'sc': '990c807e79c25662a5a9ecf7f971baeb2bf2eab9a559e5ecf15cdfdb8561d21f',
    'tc': '6b40dd16cf1b73b5a7a0ed2472d641b60e3e85e87211abd20009f67d841425da',
}
for language, digest in CJK_FILES.items():
    file = f'NotoSansCJK{language}-VF.ttf'
    RELEASES[file] = (f'{CJK}/Sans/Variable/TTF/{file}', digest)

STYLES = ('Bold', 'Italic', 'BoldItalic')
SLANTED = ('Bold', 'Oblique', 'BoldOblique')

# file of fonts/: (release, member of its archive)
SOURCES = {
    **{f'NotoSans-{s}.ttf': ('NotoSans-v2.015.zip', f'NotoSans/unhinted/ttf/NotoSans-{s}.ttf') for s in STYLES},
    **{f'NotoSerif-{s}.ttf': ('NotoSerif-v2.015.zip', f'NotoSerif/unhinted/ttf/NotoSerif-{s}.ttf') for s in STYLES},
    **{f'{family}-{s}.ttf': ('dejavu-fonts-ttf-2.37.zip', f'dejavu-fonts-ttf-2.37/ttf/{family}-{s}.ttf')
       for family in ('DejaVuSans', 'DejaVuSansMono') for s in SLANTED},
    'NotoSansMath-Regular.ttf': ('NotoSansMath-v3.000.zip', 'NotoSansMath/unhinted/ttf/NotoSansMath-Regular.ttf'),
    'NotoColorEmoji-Regular.ttf': ('Noto-COLRv1.ttf', None),
}
CUT = 'NotoSansCJK-Regular.ttf'
WEIGHT = 400


def table_of(font):
    """The tables of an sfnt file, by name."""
    count = struct.unpack_from('>H', font, 4)[0]
    records = (struct.unpack_from('>4sIII', font, 12 + 16 * i) for i in range(count))
    return {tag.decode(): font[at:at + size] for tag, _, at, size in records}


def characters(font):
    """Each code point of a font's cmap subtable of format 12, with its glyph."""
    cmap = table_of(font)['cmap']
    for i in range(struct.unpack_from('>H', cmap, 2)[0]):
        platform, encoding, at = struct.unpack_from('>HHI', cmap, 4 + 8 * i)
        if (platform, encoding) == (3, 10):
            groups = struct.unpack_from('>I', cmap, at + 12)[0]
            found = {}
            for g in range(groups):
                first, last, glyph = struct.unpack_from('>III', cmap, at + 16 + 12 * g)
                found.update(zip(range(first, last + 1), range(glyph, glyph + last - first + 1)))
            return found
    raise ValueError('no cmap subtable of format 12')


def standard(codec, leads=range(0xA1, 0xFF)):
    """The letters of a national standard, two bytes each, as Python's codec has them."""
    found = set()
    for lead in leads:
        for trail in range(0x40, 0xFF):
            try:
                text = bytes((lead, trail)).decode(codec)
            except UnicodeDecodeError:
                continue
            found.update(map(ord, text))
    return found


def choice(maps):
    """code point: glyph, and for each of OpenType's languages the code points whose glyph is another one there.

    The letters are those that schools, newspapers, and nearly all pages use: JIS X 0208 for Japanese, GB 2312 for
    simplified Chinese, the first level of Big5 for traditional Chinese, and KS X 1001 with every syllable of Hangul for
    Korean. A letter that several of them have gets the Japanese form, and the form of simplified Chinese too, for a text
    that says its language. Those of Taiwan and Korea differ less, and would add 1.5 MB.
    """
    japanese, simplified = standard('euc_jp'), standard('gb2312')
    traditional = standard('big5', range(0xA1, 0xC7))
    korean = standard('euc_kr') | set(range(0xAC00, 0xD7A4))
    blocks = ((0x20, 0x7F), (0x3000, 0x3100), (0x3100, 0x3130), (0x3131, 0x3190), (0x31A0, 0x31C0), (0x31F0, 0x3200), (0xFF00, 0xFFF0))
    common = {c for first, end in blocks for c in range(first, end)}
    # What is not of these scripts is in the other fonts, with forms that go with their letters.
    ours = lambda c: c < 0x7F or c >= 0x2E80
    order = ((japanese | common, 'jp'), (simplified, 'sc'), (traditional, 'tc'), (korean, 'jp'))
    glyphs = {}
    for letters, language in order:
        for c in sorted(filter(ours, letters)):
            if c in maps[language]:
                glyphs.setdefault(c, maps[language][c])
    chinese = (c for c in sorted(filter(ours, simplified | common)) if c in glyphs and c in maps['sc'])
    return glyphs, {'ZHS ': {c: maps['sc'][c] for c in chinese if maps['sc'][c] != glyphs[c]}}


def place(tables, weight):
    """Where `weight` is on the font's one axis, from 0 to 1 (fvar, and avar's map)."""
    low, default, high = (v / 65536 for v in struct.unpack_from('>iii', tables['fvar'], 20))
    assert struct.unpack_from('>H', tables['fvar'], 8)[0] == 1 and low == default <= weight <= high
    at = (weight - default) / (high - default)
    count = struct.unpack_from('>H', tables['avar'], 8)[0]
    points = [(a / 16384, b / 16384) for a, b in struct.iter_unpack('>hh', tables['avar'][10:10 + 4 * count])]
    for (a, b), (c, d) in zip(points, points[1:]):
        if a <= at <= c:
            return b + (d - b) * (at - a) / (c - a)
    raise ValueError('a place outside of avar')


def outline(data):
    """A simple glyph: the last point of each contour, the flags, and the places. An empty one has none."""
    if not data:
        return [], [], []
    contours = struct.unpack_from('>h', data)[0]
    assert contours >= 0, 'a glyph of parts'
    ends = list(struct.unpack_from(f'>{contours}H', data, 10))
    at = 10 + 2 * contours
    at += 2 + struct.unpack_from('>H', data, at)[0]
    count = ends[-1] + 1 if ends else 0
    flags = []
    while len(flags) < count:
        flag, at = data[at], at + 1
        times = 1
        if flag & 8:
            times, at = data[at] + 1, at + 1
        flags += [flag] * times
    axes = []
    for short, same in ((2, 16), (4, 32)):
        value, values = 0, []
        for flag in flags:
            if flag & short:
                value, at = value + (data[at] if flag & same else -data[at]), at + 1
            elif not flag & same:
                value, at = value + struct.unpack_from('>h', data, at)[0], at + 2
            values.append(value)
        axes.append(values)
    return ends, flags, list(zip(*axes))


def point_numbers(data, at):
    """Packed point numbers: None for all of them."""
    count, at = data[at], at + 1
    if count == 0:
        return None, at
    if count & 0x80:
        count, at = (count & 0x7F) << 8 | data[at], at + 1
    numbers, value = [], 0
    while len(numbers) < count:
        control, at = data[at], at + 1
        for _ in range((control & 0x7F) + 1):
            step = struct.unpack_from('>H', data, at)[0] if control & 0x80 else data[at]
            at += 2 if control & 0x80 else 1
            value += step
            numbers.append(value)
    return numbers, at


def deltas(data, at, count):
    values = []
    while len(values) < count:
        control, at = data[at], at + 1
        run = (control & 0x3F) + 1
        if control & 0x80:
            values += [0] * run
        elif control & 0x40:
            values += struct.unpack_from(f'>{run}h', data, at)
            at += 2 * run
        else:
            values += struct.unpack_from(f'>{run}b', data, at)
            at += run
    return values, at


def between(places, moves, ends):
    """The move of each point that has none, from its neighbors of the same contour that have one."""
    first = 0
    for end in ends:
        known = [p for p in range(first, end + 1) if moves[p] is not None]
        for p in range(first, end + 1):
            if not known:
                moves[p] = (0, 0)
            elif moves[p] is None:
                before = max((k for k in known if k < p), default=known[-1])
                after = min((k for k in known if k > p), default=known[0])
                moves[p] = tuple(one(places[p][i], places[before][i], places[after][i], moves[before][i], moves[after][i])
                                 for i in (0, 1))
        first = end + 1
    return moves


def one(at, a, b, move_a, move_b):
    if a == b:
        return move_a if move_a == move_b else 0
    if a > b:
        a, b, move_a, move_b = b, a, move_b, move_a
    if at <= a:
        return move_a
    if at >= b:
        return move_b
    return move_a + (at - a) * (move_b - move_a) / (b - a)


class Thick:
    """The font at one weight: its glyphs, made from those of the thinnest by `gvar`."""

    def __init__(self, tables, weight):
        self.glyf, self.gvar = tables['glyf'], tables['gvar']
        self.count = struct.unpack_from('>H', tables['maxp'], 4)[0]
        self.loca = struct.unpack(f'>{self.count + 1}I', tables['loca'])
        wide = struct.unpack_from('>H', tables['hhea'], 34)[0]
        metrics = list(struct.iter_unpack('>Hh', tables['hmtx'][:4 * wide]))
        self.advances = [metrics[min(g, wide - 1)][0] for g in range(self.count)]
        axes, self.shared, shared_at, glyphs, flags, self.data = struct.unpack_from('>HHIHHI', self.gvar, 4)
        assert axes == 1 and glyphs == self.count and flags & 1
        self.peaks = struct.unpack_from(f'>{self.shared}h', self.gvar, shared_at)
        self.offsets = struct.unpack_from(f'>{glyphs + 1}I', self.gvar, 20)
        self.at = place(tables, weight)

    def scale(self, peak, span):
        """How much of a variation counts at this weight."""
        low, high = span if span else (min(peak, 0), max(peak, 0))
        if peak == 0 or self.at == peak:
            return 1
        if not low < self.at < high:
            return 0
        return (self.at - low) / (peak - low) if self.at < peak else (high - self.at) / (high - peak)

    def glyph(self, number):
        """The glyph's bytes, its advance, and its left edge."""
        ends, flags, places = outline(self.glyf[self.loca[number]:self.loca[number + 1]])
        # Four more points stand for the glyph's origin, its advance, and the same from top to bottom.
        whole = places + [(0, 0), (self.advances[number], 0), (0, 0), (0, 0)]
        moved = [[float(x), float(y)] for x, y in whole]
        data = self.gvar[self.data + self.offsets[number]:self.data + self.offsets[number + 1]]
        if data:
            count, at = struct.unpack_from('>HH', data)
            header, every = 4, None
            if count & 0x8000:
                every, at = point_numbers(data, at)
            for _ in range(count & 0x0FFF):
                size, index = struct.unpack_from('>HH', data, header)
                header += 4
                if index & 0x8000:
                    peak, header = struct.unpack_from('>h', data, header)[0] / 16384, header + 2
                else:
                    peak = self.peaks[index & 0x0FFF] / 16384
                span = None
                if index & 0x4000:
                    span, header = [v / 16384 for v in struct.unpack_from('>hh', data, header)], header + 4
                part, at = at, at + size
                named = every
                if index & 0x2000:
                    named, part = point_numbers(data, part)
                much = self.scale(peak, span)
                if not much:
                    continue
                listed = range(len(whole)) if named is None else named
                across, part = deltas(data, part, len(listed))
                up, part = deltas(data, part, len(listed))
                moves = [None] * len(whole)
                for p, move in zip(listed, zip(across, up)):
                    moves[p] = move
                edge = len(places)
                moves = between(places, moves[:edge], ends) + [m or (0, 0) for m in moves[edge:]]
                for point, move in zip(moved, moves):
                    point[0] += much * move[0]
                    point[1] += much * move[1]
        nearest = [(int((x + 0.5) // 1), int((y + 0.5) // 1)) for x, y in moved]
        origin = nearest[len(places)][0]
        advance = nearest[len(places) + 1][0] - origin
        return packed(ends, flags, [(x - origin, y) for x, y in nearest[:len(places)]]) + (advance,)


def packed(ends, flags, places):
    """A simple glyph without instructions, in as few bytes as the format allows, and its box."""
    if not places:
        return b'', (0, 0, 0, 0), 0, 0
    columns, rows = zip(*places)
    box = min(columns), min(rows), max(columns), max(rows)
    marks, across, up, before = [], b'', b'', (0, 0)
    for flag, here in zip(flags, places):
        mark = flag & 0x41  # on the curve, and contours that overlap
        for axis, short, same in ((0, 2, 16), (1, 4, 32)):
            step = here[axis] - before[axis]
            if step == 0:
                mark, more = mark | same, b''
            elif -256 < step < 256:
                mark, more = mark | short | (same if step > 0 else 0), bytes((abs(step),))
            else:
                more = struct.pack('>h', step)
            across, up = (across + more, up) if axis == 0 else (across, up + more)
        marks.append(mark)
        before = here
    runs, i = bytearray(), 0
    while i < len(marks):
        last = i
        while last + 1 < len(marks) and marks[last + 1] == marks[i] and last - i < 255:
            last += 1
        if last - i > 0:
            runs += bytes((marks[i] | 8, last - i))
        else:
            runs.append(marks[i])
        i = last + 1
    data = struct.pack('>5h', len(ends), *box) + struct.pack(f'>{len(ends)}HH', *ends, 0) + bytes(runs) + across + up
    return data + bytes(-len(data) % 2), box, len(places), len(ends)


def groups(pairs):
    """Runs of code points whose glyphs follow one another."""
    runs = []
    for c, glyph in sorted(pairs.items()):
        if runs and c == runs[-1][1] + 1 and glyph == runs[-1][2] + c - runs[-1][0]:
            runs[-1][1] = c
        else:
            runs.append([c, c, glyph])
    return runs


def cmap_table(pairs):
    """Formats 4 and 12: every letter here is in the Basic Multilingual Plane."""
    # A segment of format 4 takes eight bytes, and a glyph in its list two: runs that have a small hole between
    # them share a segment.
    segments = []
    for c in sorted(pairs):
        if segments and c - segments[-1][-1] <= 4:
            segments[-1].append(c)
        else:
            segments.append([c])
    count = len(segments) + 1
    listed, rows = [], []
    for at, segment in enumerate(segments):
        first, last = segment[0], segment[-1]
        glyphs = [pairs.get(c, 0) for c in range(first, last + 1)]
        if glyphs == list(range(glyphs[0], glyphs[0] + len(glyphs))):
            rows.append((last, first, (glyphs[0] - first) % 65536, 0))
        else:
            rows.append((last, first, 0, 2 * (count - at + len(listed))))
            listed += glyphs
    rows.append((0xFFFF, 0xFFFF, 1, 0))
    last, first, delta, ranges = zip(*rows)
    search = 2 * (1 << (count.bit_length() - 1))
    body = struct.pack('>HHHH', 2 * count, search, count.bit_length() - 1, 2 * count - search)
    body += struct.pack(f'>{count}HH', *last, 0)
    body += b''.join(struct.pack(f'>{count}H', *values) for values in (first, delta, ranges))
    body += struct.pack(f'>{len(listed)}H', *listed)
    four = struct.pack('>HHH', 4, 6 + len(body), 0) + body
    runs = groups(pairs)
    twelve = struct.pack('>HHIII', 12, 0, 16 + 12 * len(runs), 0, len(runs)) + b''.join(struct.pack('>III', *r) for r in runs)
    return struct.pack('>HHHHIHHI', 0, 2, 3, 1, 20, 3, 10, 20 + len(four)) + four + twelve


def gsub_table(other):
    """`locl` for each language: the form that it has of a letter which several share."""
    tags = sorted(other)
    languages = [struct.pack('>HHHH', 0, 0xFFFF, 1, i) for i in range(len(tags))]
    none = struct.pack('>HHH', 0, 0xFFFF, 0)
    script = struct.pack('>HH', 4 + 6 * len(tags), len(tags))
    at = 4 + 6 * len(tags) + len(none)
    for tag, language in zip(tags, languages):
        script += struct.pack('>4sH', tag.encode(), at)
        at += len(language)
    script += none + b''.join(languages)
    # The scripts of these letters, and the one for all that a font does not name.
    scripts = ('DFLT', 'hang', 'hani', 'kana')
    script_list = struct.pack('>H', len(scripts)) + b''.join(
        struct.pack('>4sH', s.encode(), 2 + 6 * len(scripts)) for s in scripts) + script
    feature_list = struct.pack('>H', len(tags)) + b''.join(
        struct.pack('>4sH', b'locl', 2 + 6 * len(tags) + 6 * i) for i in range(len(tags))) + b''.join(
        struct.pack('>HHH', 0, 1, i) for i in range(len(tags)))
    lookups = []
    for tag in tags:
        pairs = sorted(other[tag].items())
        cover = struct.pack(f'>HH{len(pairs)}H', 1, len(pairs), *(a for a, _ in pairs))
        single = struct.pack(f'>HHH{len(pairs)}H', 2, 6 + 2 * len(pairs), len(pairs), *(b for _, b in pairs))
        lookups.append(struct.pack('>HHHH', 1, 0, 1, 8) + single + cover)
    lookup_list, at = struct.pack('>H', len(lookups)), 2 + 2 * len(lookups)
    for lookup in lookups:
        lookup_list += struct.pack('>H', at)
        at += len(lookup)
    lookup_list += b''.join(lookups)
    head = struct.pack('>HHHHH', 1, 0, 10, 10 + len(script_list), 10 + len(script_list) + len(feature_list))
    return head + script_list + feature_list + lookup_list


def name_table(old):
    """The names of a font at its regular weight, with the notices that the license asks to keep."""
    count, strings = struct.unpack_from('>HH', old, 2)
    kept = {}
    for i in range(count):
        platform, encoding, language, name, size, at = struct.unpack_from('>6H', old, 6 + 12 * i)
        if (platform, encoding, language) == (3, 1, 0x409):
            kept[name] = old[strings + at:strings + at + size].decode('utf-16-be')
    names = {n: kept[n] for n in (0, 7, 8, 9, 10, 11, 13, 14) if n in kept}
    names.update({
        1: 'Noto Sans CJK', 2: 'Regular', 3: '2.004;Breenix;NotoSansCJK-Regular', 4: 'Noto Sans CJK Regular',
        5: 'Version 2.004; the common letters, cut for Breenix', 6: 'NotoSansCJK-Regular',
    })
    records, data = b'', b''
    for n, text in sorted(names.items()):
        text = text.encode('utf-16-be')
        records += struct.pack('>6H', 3, 1, 0x409, n, len(text), len(data))
        data += text
    return struct.pack('>HHH', 0, len(names), 6 + len(records)) + records + data


def checksum(data):
    data += bytes(-len(data) % 4)
    return sum(struct.unpack(f'>{len(data) // 4}I', data)) & 0xFFFFFFFF


def sfnt(tables):
    count = len(tables)
    power = count.bit_length() - 1
    head = struct.pack('>IHHHH', 0x00010000, count, 16 << power, power, 16 * (count - (1 << power)))
    at, records, body = 12 + 16 * count, b'', b''
    for tag, data in sorted(tables.items()):
        records += struct.pack('>4sIII', tag.encode(), checksum(data), at + len(body), len(data))
        body += data + bytes(-len(data) % 4)
    font = bytearray(head + records + body)
    where = bytes(font).index(tables['head'], 12 + 16 * count)
    struct.pack_into('>I', font, where + 8, (0xB1B0AFBA - checksum(bytes(font))) & 0xFFFFFFFF)
    return bytes(font)


def cut(files):
    """The common letters of Chinese, Japanese, and Korean at one weight, as a font without axes."""
    maps = {language: characters(font) for language, font in files.items()}
    glyphs, other = choice(maps)
    tables = table_of(files['jp'])
    thick = Thick(tables, WEIGHT)
    order = [0] + [g for _, g in sorted(glyphs.items())] + [g for tag in sorted(other) for _, g in sorted(other[tag].items())]
    order = list(dict.fromkeys(order))
    new = {old: i for i, old in enumerate(order)}
    pieces, loca, metrics, boxes, most = [], [0], [], [], (0, 0)
    for old in order:
        data, box, points, contours, advance = thick.glyph(old)
        pieces.append(data)
        loca.append(loca[-1] + len(data))
        metrics.append((advance, box[0]))
        if data:
            boxes.append((box, advance))
        most = max(most[0], points), max(most[1], contours)
    head = bytearray(tables['head'])
    struct.pack_into('>I', head, 8, 0)
    edges = [min(b[0] for b, _ in boxes), min(b[1] for b, _ in boxes), max(b[2] for b, _ in boxes), max(b[3] for b, _ in boxes)]
    struct.pack_into('>4h', head, 36, *edges)
    struct.pack_into('>h', head, 50, 1)
    hhea = bytearray(tables['hhea'])
    struct.pack_into('>H', hhea, 10, max(a for a, _ in metrics))
    struct.pack_into('>3h', hhea, 12, edges[0], min(a - b[2] for b, a in boxes), edges[2])
    struct.pack_into('>H', hhea, 34, len(metrics))
    os2 = bytearray(tables['OS/2'])
    struct.pack_into('>H', os2, 4, WEIGHT)
    struct.pack_into('>HH', os2, 64, min(glyphs), max(glyphs))
    pairs = {c: new[g] for c, g in glyphs.items()}
    return sfnt({
        'head': bytes(head), 'hhea': bytes(hhea), 'OS/2': bytes(os2), 'glyf': b''.join(pieces),
        'maxp': struct.pack('>IHHH11H', 0x00010000, len(order), *most, 0, 0, 2, *(0,) * 8),
        'hmtx': b''.join(struct.pack('>Hh', *m) for m in metrics),
        'loca': struct.pack(f'>{len(loca)}I', *loca),
        'cmap': cmap_table(pairs),
        'GSUB': gsub_table({tag: {pairs[c]: new[g] for c, g in found.items()} for tag, found in other.items()}),
        'name': name_table(tables['name']),
        'post': struct.pack('>IIhhIIIII', 0x00030000, 0, *struct.unpack_from('>hh', tables['post'], 8), 0, 0, 0, 0, 0),
    })


def fetched(name, folder):
    """A release's bytes, from `folder` or from its address."""
    address, digest = RELEASES[name]
    file = folder / name
    if not file.exists():
        print('fetching', address)
        with urllib.request.urlopen(address) as answer:
            file.write_bytes(answer.read())
    data = file.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        sys.exit(f'{file}: not the file that was released (its SHA-256 differs)')
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('what', choices=('check', 'make'))
    parser.add_argument('--from', dest='folder', type=Path, default=ROOT / 'target' / 'fonts', help='where the releases are kept')
    args = parser.parse_args()
    sums = ROOT / 'fonts' / 'SHA256SUMS'
    if args.what == 'check':
        for line in sums.read_text().splitlines():
            digest, name = line.split('  ')
            if hashlib.sha256((ROOT / 'fonts' / name).read_bytes()).hexdigest() != digest:
                sys.exit(f'fonts/{name} is not the file that scripts/fonts.py makes')
        return
    args.folder.mkdir(parents=True, exist_ok=True)
    made = {}
    for name, (release, member) in SOURCES.items():
        made[name] = fetched(release, args.folder)
        if member:
            with zipfile.ZipFile(args.folder / release) as archive:
                made[name] = archive.read(member)
    made[CUT] = cut({language: fetched(f'NotoSansCJK{language}-VF.ttf', args.folder) for language in CJK_FILES})
    for name, data in made.items():
        (ROOT / 'fonts' / name).write_bytes(data)
        print(f'{len(data):9} {name}')
    lines = (f'{hashlib.sha256(data).hexdigest()}  {name}\n' for name, data in sorted(made.items()))
    sums.write_text(''.join(lines))


if __name__ == '__main__':
    main()
