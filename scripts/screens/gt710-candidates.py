#!/usr/bin/env python3
"""Compare R240 GPU checkpoints with approved ARM64 pixels (Pillow required).

Use a retained metal-run boot directory and one or more retained PNG manifests
or their parent directories. Output boxes are half-open in top-left screen
coordinates. Regions join differences along shared pixel edges. Large boxes
are tiled without resampling, with the candidate on the left and transparent
padding where a mode has no pixel at that coordinate.
For native intent pages with a single full-size ARM64 source, the comparison
uses that verified source laid out at scale one in the native mode.
"""
import argparse
import hashlib
import json
import os
import re
import runpy
import tempfile
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
MAX_CROP = 1568
INTENT = runpy.run_path(str(ROOT / 'scripts/metal/intent_manifest.py'))
CASE = re.compile(r'SUITE gpu CASE (\S+) (PASS|(?P<failed>FAIL)) ms=\d+'
                  r'(?: sha256=[0-9a-f]{64})?(?(failed) msg=\S.*)')


def difference_mask(candidate, reference):
    width = max(candidate.width, reference.width)
    height = max(candidate.height, reference.height)
    mask = Image.new('L', (width, height))
    draw = ImageDraw.Draw(mask)
    for image in (candidate, reference):
        draw.rectangle((0, 0, image.width - 1, image.height - 1), fill=255)
    overlap = (0, 0, min(candidate.width, reference.width), min(candidate.height, reference.height))
    native, arm = candidate.crop(overlap), reference.crop(overlap)
    red, green, blue = ImageChops.difference(native.convert('RGB'), arm.convert('RGB')).split()
    changed = ImageChops.lighter(ImageChops.lighter(red, green), blue).point([0] + [255] * 255)
    if arm.mode == 'RGBA':
        changed = ImageChops.lighter(changed, ImageChops.invert(arm.getchannel('A')))
    mask.paste(changed, (0, 0))
    return mask


def component_boxes(mask):
    """Merge overlapping row runs, retaining a single bounding box per component."""
    def root(index):
        while parents[index] != index:
            parents[index] = parents[parents[index]]
            index = parents[index]
        return index

    parents, boxes, previous = [], [], []
    width = mask.width
    pixels = mask.tobytes()
    for y in range(mask.height):
        current = []
        prior = 0
        for span in re.finditer(b'\xff+', pixels[y * width:(y + 1) * width]):
            left, right = span.span()
            index = len(parents)
            current.append((left, right, index))
            parents.append(index)
            boxes.append((left, y, right, y + 1))
            while prior < len(previous) and previous[prior][1] <= left:
                prior += 1
            for offset in range(prior, len(previous)):
                old_left, _, old_index = previous[offset]
                if old_left >= right:
                    break
                first, second = root(index), root(old_index)
                if first == second:
                    continue
                x0, y0, x1, y1 = boxes[first]
                a0, b0, a1, b1 = boxes[second]
                boxes[first] = (min(x0, a0), min(y0, b0), max(x1, a1), max(y1, b1))
                parents[second] = first
        previous = current
    return sorted((box for i, box in enumerate(boxes) if parents[i] == i),
                  key=lambda box: (box[1], box[0], box[3], box[2]))


def compare(candidate, reference, prefix):
    mask = difference_mask(candidate, reference)
    count = mask.histogram()[255]
    regions = []
    if count:
        candidate, reference = candidate.convert('RGBA'), reference.convert('RGBA')
    for number, box in enumerate(component_boxes(mask) if count else []):
        left, top, right, bottom = box
        crops = []
        for y in range(top, bottom, MAX_CROP):
            for x in range(left, right, MAX_CROP // 2):
                tile = (x, y, min(x + MAX_CROP // 2, right), min(y + MAX_CROP, bottom))
                if not mask.crop(tile).getbbox():
                    continue
                width, height = tile[2] - x, tile[3] - y
                pair = Image.new('RGBA', (2 * width, height))
                pair.paste(candidate.crop(tile), (0, 0))
                pair.paste(reference.crop(tile), (width, 0))
                path = prefix.with_name(f'{prefix.name}-{number}-{len(crops)}.png').resolve()
                pair.save(path)
                crops.append(dict(bbox=tile, png=str(path)))
        regions.append(dict(bbox=box, crops=crops))
    return dict(identical=count == 0, differing_pixels=count, regions=regions)


def reference_paths(inputs):
    paths = {}
    for source in inputs:
        manifests = sorted(source.glob('*/manifest.json')) if source.is_dir() else [source]
        for manifest in manifests:
            for row in json.loads(manifest.read_text())['rows']:
                key = tuple(row[field] for field in ('suite', 'case', 'checkpoint', 'mode', 'sha256'))
                path = (manifest.parent / row['png']).resolve()
                if path.is_file():
                    paths.setdefault(key, path)
    return paths


def load_reference(path, width, height, digest):
    with Image.open(path) as image:
        if image.format != 'PNG' or image.mode != 'RGB' or image.size != (width, height):
            raise ValueError(f'ARM64 PNG format or mode differs: {path}')
        if hashlib.sha256(image.convert('RGBA').tobytes('raw', 'BGRA')).hexdigest() != digest:
            raise ValueError(f'ARM64 PNG pixel digest differs: {path}')
        return image.copy()


def render_intent_page(reference, mode, page):
    reference = reference.convert('RGBA')
    image = Image.new('RGBA', mode, (90, 90, 90, 255))
    draw = ImageDraw.Draw(image)
    for y in range(0, image.height, 16):
        for x in range(0, image.width, 16):
            if (x // 16 + y // 16) % 2:
                draw.rectangle((x, y, x + 15, y + 15), fill=(122, 122, 122))
    left, top, right, bottom = page['border']
    draw.rectangle((left, top, right - 1, bottom - 1), fill=(12, 19, 31),
                   outline=(255, 255, 255), width=2)
    for (x, y, _, _), (sx, sy, width, height) in page['tiles']:
        image.paste(reference.crop((sx, sy, sx + width, sy + height)), (x, y))
    return image


def arm64_reference(approved, paths, suite, case, checkpoint):
    entry = approved[('arm64', suite, case, checkpoint)]
    mode, digest = entry['mode'], entry['sha256']
    path = paths[(suite, case, checkpoint, mode, digest)]
    pixels = load_reference(path, *map(int, mode.split('x')), digest)
    return pixels, dict(arm64_png=str(path), arm64_mode=mode, arm64_sha256=digest,
                        arm64_checkpoint=checkpoint)


def folded_reference(approved, paths, intent, mode, number):
    suite, case = intent['suite'], intent['case']
    source = Image.new('RGB', intent['size'])
    arm_pages = INTENT['row_plans'](intent)
    evidence = []
    for i, page in enumerate(arm_pages, start=1):
        checkpoint = 'intent' if len(arm_pages) == 1 else f'intent-p{i}'
        pixels, row = arm64_reference(approved, paths, suite, case, checkpoint)
        if pixels.size != intent['mode'] or page['scale'] != 1:
            raise ValueError(f'cannot recover the approved ARM64 source for {case}')
        for (x, y, width, height), (sx, sy, _, _) in page['tiles']:
            source.paste(pixels.crop((x, y, x + width, y + height)), (sx, sy))
        evidence.append(row)
    plans = INTENT['runtime_plans'](intent, INTENT['R240_GPU_MODES'], 1)
    if 'x'.join(map(str, mode)) != INTENT['R240_GPU_MODE'] or not 1 <= number <= len(plans):
        raise ValueError(f'checkpoint is outside the native intent layout for {case}')
    return render_intent_page(source, mode, plans[number - 1]), evidence


def picture_serial(serial, selected, record_pattern):
    """Keep the whole upload inventory and retain out-of-scope nonpictures separately."""
    lines, outside = [], []
    for line in serial.splitlines(keepends=True):
        record = record_pattern.fullmatch(line.rstrip('\n'))
        if record and not record['sha']:
            if record['suite'] == 'gpu' and record['case'] in selected:
                raise ValueError(line.strip())
            outside.append(line.strip())
        else:
            lines.append(line)
    return ''.join(lines), outside


def read_pictures(boot, serial, selected, scorer, exporter):
    pictures_only, outside = picture_serial(serial, selected, scorer['RECORD'])
    if not outside:
        return exporter['metal_records'](boot, None), outside
    # The reused upload verifier expects one picture per SCREEN line. Provide a
    # private view with the same receipts, bytes and digest-bearing records.
    with tempfile.TemporaryDirectory(prefix='gt710-picture-serial-') as temp:
        view = Path(temp)
        (view / 'serial.txt').write_text(pictures_only)
        for pattern in ('run.json', 'gt710-pixels.rle', 'native-suites', 'screen-part-*.bin',
                        'screen-part-upload-*.json'):
            for path in boot.glob(pattern):
                (view / path.name).symlink_to(path.resolve())
        return exporter['metal_records'](view, None), outside


def write_manifest(boot, sources, output, all_gpu=False):
    scorer = runpy.run_path(str(ROOT / 'scripts/screen-verdict.py'))
    exporter = runpy.run_path(str(ROOT / 'tools/screen-gallery/export.py'))
    serial = (boot / 'serial.txt').read_text()
    run = json.loads((boot / 'run.json').read_text())
    if (run.get('platform'), run.get('arch'), run.get('suite'), run.get('mode')) != ('metal', 'x86_64', 'gpu', 'suite'):
        raise ValueError('expected an R240 GPU suite boot')
    if (run.get('kind') != 'boot' or run.get('evidenceEligible') is not True
            or run.get('toolsCommit') != run['commit']
            or run.get('build') != dict(commit=run['commit'], profile='production', features=[])
            or (boot / 'dirty').read_text().strip() != '0'
            or (boot / 'commit').read_text().strip() != run['commit']
            or not (boot / 'ended').read_text().strip()
            or re.search(r'console-gap|capture-incomplete', (boot / 'events.jsonl').read_text())):
        raise ValueError('expected a clean, completed R240 capture without console gaps')
    if not scorer['proof_mode']('gpu', serial, run):
        raise ValueError('expected screen-proof mode')
    table = json.loads((ROOT / 'docs/suites/frames/screens.json').read_text())
    approved, absent = scorer['table_index'](table)
    if all_gpu:
        manifest = json.loads((ROOT / 'docs/suites/gpu.json').read_text())
        selected = {f"{category['id']}/{case['id']}" for category in manifest['categories']
                    for case in category['cases']}
    else:
        steps = [json.loads((ROOT / f'docs/gui/gt710-step-8-{number}.json').read_text()) for number in range(2, 6)]
        selected = {case for step in steps for case in step['cases']}
    (records, pictures, (boot_id, commit)), outside = read_pictures(boot, serial, selected, scorer, exporter)
    verdicts = {}
    for line in serial.splitlines():
        match = CASE.fullmatch(line)
        if match and match[1] in selected:
            if match[1] in verdicts:
                raise ValueError(f'duplicate case verdict: {match[1]}')
            verdicts[match[1]] = dict(result=match[2].lower(), evidence_line=line)
    if selected != verdicts.keys():
        raise ValueError(f'missing GPU step case verdicts: {sorted(selected - verdicts.keys())}')
    observed = {record[:3] for record in records}
    expected_ends = {(suite, case, checkpoint) for target, suite, case, checkpoint in approved
                     if target == 'gt710' and suite == 'gpu' and case in selected and checkpoint == 'end'}
    if expected_ends - observed:
        raise ValueError(f'missing GPU step end checkpoints: {sorted(expected_ends - observed)}')
    if all_gpu:
        folds = INTENT['r240_gpu_folds']()
        expected_intents = {('gpu', case, page) for case, pages in folds.items() for page in pages}
        expected_intents |= {(suite, case, checkpoint) for target, suite, case, checkpoint in approved
                             if target == 'gt710' and suite == 'gpu' and case not in folds
                             and checkpoint.startswith('intent')}
        if expected_intents - observed:
            raise ValueError(f'missing GPU intent checkpoints: {sorted(expected_intents - observed)}')

    paths = reference_paths(sources)
    intents = {(row['suite'], row['case']): row for row in INTENT['inventory']()}
    output.mkdir(parents=True, exist_ok=True)
    rows, matched = [], 0
    for suite, case, checkpoint, digest, mode, _ in records:
        if suite != 'gpu' or case not in selected:
            continue
        key = (suite, case, checkpoint)
        native_key = ('gt710', *key)
        if native_key in absent:
            raise ValueError(f'unexpected hardware-absent checkpoint: {key}')
        existing = approved.get(native_key)
        if existing and (existing['mode'], existing['sha256']) == (mode, digest):
            matched += 1
            continue
        page = re.fullmatch(r'intent-p([1-9][0-9]*)', checkpoint)
        width, height = map(int, mode.split('x'))
        candidate = Image.frombytes('RGB', (width, height), pictures[digest][2], 'raw', 'BGRX')
        prefix = output / f'{len(rows):05d}'
        candidate_path = prefix.with_suffix('.png')
        candidate.save(candidate_path)
        if page and case in INTENT['r240_gpu_folds']():
            reference, sources = folded_reference(approved, paths, intents[(suite, case)],
                                                  (width, height), int(page[1]))
            arm = next((row for row in sources if row['arm64_checkpoint'] == checkpoint), sources[0])
            projected = prefix.with_suffix('.arm64-page.png')
            reference.save(projected)
        else:
            reference, arm = arm64_reference(approved, paths, suite, case, checkpoint)
            projected, sources = None, None
        comparison = compare(candidate, reference, prefix)
        if projected:
            comparison['projected_arm64_page_png'] = str(projected)
            comparison['arm64_source_pages'] = sources
        rows.append(dict(suite=suite, case=case, checkpoint=checkpoint, boot_id=boot_id,
                         mode=mode, width=width, height=height, sha256=digest,
                         candidate_png=str(candidate_path), case_verdict=verdicts[case],
                         comparison=comparison, **arm))
    if not rows and not matched:
        raise ValueError('GPU step capture contains no checkpoints')
    manifest = dict(version=1, boot_id=boot_id, commit=commit,
                    boot_exit_status=int((boot / 'exit-status').read_text()), already_matching=matched,
                    out_of_scope_screen_records=outside, rows=rows)
    with tempfile.NamedTemporaryFile(dir=output, mode='w', delete=False) as staging:
        json.dump(manifest, staging, indent=2)
        staging.write('\n')
    os.replace(staging.name, output / 'manifest.json')
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('boot', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('arm64_manifests', type=Path, nargs='+')
    parser.add_argument('--all-gpu', action='store_true', help='include every GPU checkpoint')
    args = parser.parse_args()
    try:
        manifest = write_manifest(args.boot, args.arm64_manifests, args.output.resolve(), args.all_gpu)
    except (OSError, KeyError, ValueError) as error:
        parser.exit(1, f'{parser.prog}: {error}\n')
    print(f"{manifest['boot_id']}: {len(manifest['rows'])} candidates, "
          f"{manifest['already_matching']} matching GT 710 references")


if __name__ == '__main__':
    main()
