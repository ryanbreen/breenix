"""E25 u3: retain every case boundary and exact pictures through bounded G12 uploads."""
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts/metal'))
import gt710_upload as upload
API = runpy.run_path(str(ROOT / 'scripts/metal/gt710-suite'))
# The BreenGL case count, as the suite runs them.
TOTAL = len(API['breengel_names']())
PRIORITY = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []


def rust(source, directory, name, args=()):
    path = directory / (name + '.rs')
    path.write_text(source)
    subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings', str(path),
                              '-o', str(directory / name)] + list(args), check=True,
                   env=dict(os.environ, CARGO_BUILD_JOBS='4'))
    return subprocess.check_output([str(directory / name)], text=True)


def composition_capture():
    from gt710_breengel_selection_test import capture, NAMES
    sample = dict(schema=1, observations=0, latched_confirmed=0, refused=0,
                  pending=0, wait_ns=0, wait_max_ns=0, last_latched_resource=0,
                  last_record_resource=0, mismatches=0, wrong_bindings=0,
                  wrong_requested_resource=0, wrong_latched_resource=0, wrong_record_resource=0)
    rows = []
    for index, name in enumerate([''] + NAMES):
        if name.startswith('scanout/'):
            sample['observations'] += 1
            sample['latched_confirmed'] += 1
            sample['last_latched_resource'] = sample['last_record_resource'] = 44
        if name == 'scanout/fault-wrong-resource':
            # The clean successor has already replaced the last observation.
            sample['observations'] += 1; sample['latched_confirmed'] += 1
            sample.update(wrong_bindings=1, wrong_requested_resource=42,
                          wrong_latched_resource=43, wrong_record_resource=43)
        values = dict.fromkeys(API['CASE_HEAP_FIELDS'], 0); values['schema'] = 1
        rows.append(dict(schema=1, boundary=index, case=name, values=values, scanout=sample.copy()))
    return capture() + ''.join('GT710_CASE_HEAP ' + json.dumps(r) + '\n' for r in rows)


def composition_score(serial):
    from gt710_breengel_selection_test import boot
    return API['cases']('breengel-composition', '', {'breengel': dict(serial=serial, boot=boot())})[0]


class Evidence(unittest.TestCase):
    def test_composition_accepts_matching_latched_observations(self):
        self.assertEqual(composition_score(composition_capture())['result'], 'PASS')

    def test_composition_rejects_unconfirmed_observation(self):
        serial = composition_capture()
        lines = serial.splitlines()
        index = next(i for i, line in enumerate(lines) if line.startswith('GT710_CASE_HEAP ') and
                     json.loads(line.removeprefix('GT710_CASE_HEAP '))['case'] == 'scanout/binding')
        row = json.loads(lines[index].removeprefix('GT710_CASE_HEAP '))
        row['scanout']['observations'] += 1
        row['scanout']['last_record_resource'] = 42  # requested, rather than latched
        lines[index] = 'GT710_CASE_HEAP ' + json.dumps(row)
        result = composition_score('\n'.join(lines) + '\n')
        self.assertEqual(result['result'], 'FAIL')
        self.assertIn('latched', result['reason'])

    def test_composition_rejects_missing_scanout_row(self):
        serial = composition_capture()
        serial = '\n'.join(line for line in serial.splitlines() if not
            (line.startswith('GT710_CASE_HEAP ') and
             json.loads(line.removeprefix('GT710_CASE_HEAP '))['case'] == 'scanout/completion')) + '\n'
        result = composition_score(serial)
        self.assertEqual(result['result'], 'FAIL')
        self.assertIn('boundaries', result['reason'])

    def test_composition_rejects_wrong_binding_record_naming_requested_resource(self):
        lines = composition_capture().splitlines()
        for index, line in enumerate(lines):
            if line.startswith('GT710_CASE_HEAP '):
                row = json.loads(line.removeprefix('GT710_CASE_HEAP '))
                if row['case'] == 'scanout/fault-wrong-resource':
                    row['scanout']['wrong_record_resource'] = row['scanout']['wrong_requested_resource']
                    lines[index] = 'GT710_CASE_HEAP ' + json.dumps(row)
        result = composition_score('\n'.join(lines) + '\n')
        self.assertEqual(result['result'], 'FAIL')
        self.assertIn('wrong binding', result['reason'])

    def test_cumulative_provenance_survives_drain_and_clean_successor(self):
        code = r'''
extern crate alloc;
#[path="TIMING"]mod timing;
fn main(){
 let mut r=timing::Recorder::new();
 r.scanout_wait(true,17);r.scanout_result(false);
 r.scanout_binding(42,43);r.scanout_latched(43);r.scanout_published(43);r.scanout_result(true);
 let before=r.scanout_snapshot();assert_eq!(&before[1..7],&[1,1,1,1,17,17]);
 assert!(r.drain(1).is_some());assert_eq!(r.scanout_snapshot(),before);
 r.scanout_binding(44,44);r.scanout_latched(44);r.scanout_published(44);r.scanout_result(true);
 let after=r.scanout_snapshot();assert_eq!(&after[7..9],&[44,44]);
 assert_eq!(&after[10..14],&[1,42,43,43],"clean successor must retain wrong-binding provenance");
 r.scanout_binding(42,43);r.scanout_latched(43);r.scanout_published(42);
 let bad=r.scanout_snapshot();assert_eq!(bad[1],3);assert_eq!(bad[2],2);assert_eq!(bad[9],1);
 assert_eq!(&bad[11..14],&[42,43,42],"retain the published lie as evidence, not as confirmation");
}
'''.replace('TIMING', str(ROOT/'kernel/src/gpu/gk208/timing.rs'))
        with tempfile.TemporaryDirectory() as tmp:
            # The production timing module also exposes unrelated diagnostics.
            rust(code, Path(tmp), 'scanout', ['-Adead_code'])

    def test_every_case_heap_boundary_round_trips_and_refuses_over_bound(self):
        source = (ROOT / 'userspace/programs/src/gt710_heap.rs').read_text()
        code = r'''
extern crate self as libbreenix;
pub mod gpu {pub use gpu_abi as abi;}
mod heap {SOURCE
pub fn fixture()->Vec<u8>{
 let _=boundary as fn(usize,usize,&str);assert!(encode().is_err());
 let mut values=[u64::MAX;wire::WORDS];values[0]=1;
 for i in 2..wire::WORDS{values[i]-=i as u64;}
 let mut s=Store::new();s.prepare(@TOTAL@).unwrap();
 assert_eq!(s.rows.len(),@ROWS@,"baseline preparation must initialize the full first-touch store");
 let capacity=s.rows.capacity();s.record(0,@TOTAL@,"",Ok(values));
 for n in 1..=@TOTAL@{s.record(n,@TOTAL@,&format!("raster/case-{n}"),Ok(values));}
 assert_eq!(s.rows.capacity(),capacity);
 for (index,row) in s.rows.iter_mut().enumerate(){
  row.scanout[0]=1;row.scanout[1]=index as u64;row.scanout[2]=index as u64;
 }
 let bytes=s.encode().expect("every case plus the initial boundary must fit");
 let mut bad=Store::new();bad.record(0,usize::MAX,"",Ok(values));
 assert!(bad.encode().is_err(),"overflow must refuse, never truncate");
 bytes
}}
fn main(){print!("{}",String::from_utf8(heap::fixture()).unwrap());}
'''.replace('SOURCE', source).replace('@TOTAL@', str(TOTAL)).replace('@ROWS@', str(TOTAL + 1))
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '--crate-name', 'gpu_abi',
                '--cfg', 'feature="alloc"', '--crate-type', 'rlib',
                str(ROOT / 'libs/gpu-abi/src/lib.rs'), '-o', str(p / 'libgpu_abi.rlib')], check=True)
            text = rust(code, p, 'heap', ['--extern', f'gpu_abi={p / "libgpu_abi.rlib"}'])
        self.assertTrue('words_v1' in text, 'compact the complete ABI words so allocation evidence fits the final slot')
        rows = [API['expand_case_heap'](json.loads(line.removeprefix('GT710_CASE_HEAP ')))
                for line in text.splitlines()]
        self.assertEqual([r['boundary'] for r in rows], list(range(TOTAL + 1)))
        self.assertEqual([r['case'] for r in rows], [''] + [f'raster/case-{n}' for n in range(1, TOTAL + 1)])
        self.assertTrue(all(set(r['values']) == API['CASE_HEAP_FIELDS'] for r in rows))
        self.assertEqual(rows[-1]['values']['heap_free'], 2**64 - 1)
        self.assertEqual(rows[-1]['scanout']['observations'], TOTAL)
        wire=(ROOT/'libs/gpu-abi/src/heap_trace.rs').read_text()
        import re
        names=re.findall(r'"([a-z0-9_]+)"',wire[wire.index('pub const NAMES'):])[:84]
        expected={key:(1 if index==0 else 2**64-1-(index if index>1 else 0)) for index,key in enumerate(names)}
        self.assertEqual(rows[-1]['values'],expected)

        # Exercise the receiver's former <=170 check as well as the producer.
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            pixels = bytes([0, 0, 0, 255])*4; digest = hashlib.sha256(pixels).hexdigest()
            payload = b'4:ff000000\n'
            entries = [dict(case=f'raster/case-{n}', picture=n-1, sha256=digest,
                            bytes=len(payload), width=4, height=1, encoding="rle") for n in [1]]
            manifest = ''.join('GT710_BREENGL_PICTURE '+json.dumps(e,separators=(',', ':'))+'\n' for e in entries).encode()
            startup = b'GT710_PIX 0 1:ff003039\n'
            allocations = f'GT710_BREENGL_ALLOCATIONS {{"schema":1,"phase":{TOTAL},"dropped":0,"count":0,"entries":[]}}\n'.encode()
            final = text.encode() + manifest + allocations
            def anchor(label, data):
                return f'{label} {len(data)} {hashlib.sha256(data).hexdigest()}\n'
            serial = 'GT710_MODE {"schema":1}\n'+anchor('GT710_BULK', startup)
            serial += f'SUITE breengel START cases={TOTAL}\n'+anchor('GT710_BREENGL_CHUNK 0', payload)
            serial += ''.join(f'SUITE breengel CASE raster/case-{n} PASS ms=1 sha256={digest}\n' for n in range(1, TOTAL + 1))
            serial += f'SUITE breengel DONE passed={TOTAL} failed=0 skipped=0 total={TOTAL}\n'
            serial += 'SUITE breengel MEMORY reclaimed=PASS free_before=100 free_after=100 allowance=48\n'
            serial += anchor('GT710_CASE_HEAP_BULK', text.encode())+anchor('GT710_BREENGL_MANIFEST_BULK', manifest)+anchor('GT710_ALLOCATIONS_BULK', allocations)+anchor('GT710_FINAL_BULK', final)
            serial += f'GT710_BREENGL_TOTAL bytes={len(startup)+len(payload)+len(final)} uploads=3 picture_bytes={len(payload)} pictures=1 unique=1\n'
            serial += 'SUITE_SEQUENCE READY breengel\n'
            for name, data in [('gt710-pixels.rle', startup), ('gt710-final.rle', final), ('gt710-breengel-0000.rle', payload)]:
                (p/name).write_bytes(data)
            (p/'serial.txt').write_text(serial)
            recovered = API['capture_serial'](p)
            self.assertEqual(recovered.count('GT710_CASE_HEAP {'), TOTAL + 1)
            decoded = [json.loads(line.removeprefix('GT710_CASE_HEAP ')) for line in recovered.splitlines() if line.startswith('GT710_CASE_HEAP ')]
            self.assertEqual(decoded[-1]['scanout'], rows[-1]['scanout'])
            self.assertEqual(recovered.count('GT710_BREENGL_ALLOCATIONS {'),1)
            (p/'serial.txt').write_text(serial.replace(anchor('GT710_ALLOCATIONS_BULK',allocations),
                                                       'GT710_ALLOCATIONS_BULK 1 '+'0'*64+'\n'))
            with self.assertRaises(ValueError):API['capture_serial'](p)


    def test_picture_chunks_round_trip_deduplicate_and_reject_damage(self):
        # Use production RLE/manifest generation and the host consumer, with a
        # picture larger than one slot and a duplicate in the next case.
        path = ROOT / 'userspace/programs/src/gt710_artifacts/pictures.rs'
        self.assertTrue(path.exists(), 'native judged-picture sequence producer is missing')
        code = r'''
extern crate self as libbreenix;
pub mod crypto {#[path="SHA"]pub mod sha256;}
mod pictures {PICTURES
pub fn check_prepared(store:&Pictures) {
 assert_eq!(store.entries.len(),401,"picture identities must be resident at the baseline");
 assert_eq!(store.buffer.len(),MAX_UPLOAD,"reusable encoding buffer must be resident");
}}

fn main(){
 let dir=std::env::var("EVIDENCE_OUT").unwrap();
 let mut store=pictures::Pictures::new();store.prepare().unwrap();
 pictures::check_prepared(&store);
 let mut chunks=Vec::new();
 let mut send=|data:&[u8]|{chunks.push(data.to_vec());Ok(())};
 let pixels:Vec<u8>=(0..600000u32).flat_map(|v|[v as u8,(v>>8)as u8,(v>>16)as u8,255]).collect();
 for case in ["raster/fill-rect","raster/blit"] {
  store.record(case, true,1000,600,&pixels,crypto::sha256::sha256(&pixels),&mut send).unwrap();
 }
 let manifest=store.manifest().unwrap();
 assert_eq!(chunks.len(),2);assert!(chunks.iter().all(|b|b.len()<=2<<20));
 for (n,b) in chunks.iter().enumerate(){std::fs::write(format!("{dir}/gt710-breengel-{n:04}.rle"),b).unwrap();}
 std::fs::write(format!("{dir}/manifest"),manifest).unwrap();
 let solid=vec![0,0,0,255]; let mut samples=0; let mut sample_send=|_:&[u8]|{samples+=1;Ok(())};
 store.record("text/first",false,1,1,&solid,crypto::sha256::sha256(&solid),&mut sample_send).unwrap();
 store.record("text/later",false,1,1,&solid,crypto::sha256::sha256(&solid),&mut sample_send).unwrap();
 assert_eq!(store.manifest().unwrap().split(|b|*b==b'\n').filter(|b|!b.is_empty()).count(),3);
 assert_eq!(samples,1);
 let patterned:Vec<u8>=(0..250000u32).flat_map(|v| (0..4).flat_map(move |_|[v as u8,(v>>8)as u8,(v>>16)as u8,255])).collect();
 let mut streamed=pictures::Pictures::new();let mut output=Vec::new();
 streamed.record("text/rle",false,1000,1000,&patterned,crypto::sha256::sha256(&patterned),&mut |b|{output.push(b.to_vec());Ok(())}).unwrap();
 assert_eq!(output.len(),2);assert!(output.iter().all(|b|b.len()<=pictures::MAX_UPLOAD));
 let encoded=String::from_utf8(output.concat()).unwrap();assert_eq!(encoded.len(),2750000);
 let mut decoded=Vec::new();
 for token in encoded.trim_end().split(',') {
  let (count,word)=token.split_once(':').unwrap();let count=usize::from_str_radix(count,16).unwrap();
  let word=u32::from_str_radix(word,16).unwrap().to_le_bytes();
  for _ in 0..count{decoded.extend_from_slice(&word);}
 }
 assert_eq!(decoded,patterned,"streaming across slots must retain the exact canonical pixels");
 pictures::check_prepared(&streamed);
 let mut failed=pictures::Pictures::new(); failed.bytes=pictures::MAX_TOTAL-1;
 let mut sent=0;
 let mut sink=|_:&[u8]|{sent+=1;Ok(())};
 let excessive:Vec<u8>=(0..6400000u32).flat_map(|v|[v as u8,(v>>8)as u8,(v>>16)as u8,255]).collect();
 assert!(failed.record("raster/huge",true,3200,2000,&excessive,crypto::sha256::sha256(&excessive),&mut sink).is_err());
 assert_eq!(sent,0,"over-bound pictures must refuse before upload");
 assert!(failed.manifest().is_err(),"a refused picture must never disappear from a successful manifest");
}
'''.replace('SHA', str(ROOT / 'libs/libbreenix/src/crypto/sha256.rs')).replace('PICTURES', path.read_text())
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, EVIDENCE_OUT=tmp):
            p = Path(tmp)
            rust(code, p, 'pictures')
            manifest = (p / 'manifest').read_bytes()
            entries = [json.loads(line.removeprefix('GT710_BREENGL_PICTURE ')) for line in manifest.decode().splitlines()]
            self.assertEqual(len(entries), 2)
            self.assertEqual(entries[0]['sha256'], entries[1]['sha256'])
            self.assertEqual(entries[0]['bytes'], 2400000)
            self.assertEqual(entries[0]['encoding'], 'raw')
            self.assertEqual([e['picture'] for e in entries], [0, 1])
            startup = b'GT710_PIX 0 1:ff003039\n'
            final = manifest
            (p / 'gt710-pixels.rle').write_bytes(startup)
            (p / 'gt710-final.rle').write_bytes(final)
            def anchor(label, data):
                return f'{label} {len(data)} {hashlib.sha256(data).hexdigest()}\n'
            serial = 'GT710_MODE {"schema":1}\n' + anchor('GT710_BULK', startup)
            serial += 'SUITE breengel START cases=2\n'
            for index, entry in enumerate(entries):
                serial += f"SUITE breengel CASE {entry['case']} {'PASS' if index == 0 else 'FAIL'} ms=1 sha256={entry['sha256']}\n"
                if index == 0:
                    for n in range(2):
                        data = (p / f'gt710-breengel-{n:04}.rle').read_bytes()
                        serial += anchor(f'GT710_BREENGL_CHUNK {n}', data)
            serial += 'SUITE breengel DONE passed=1 failed=1 skipped=0 total=2\n'
            serial += 'SUITE breengel MEMORY reclaimed=PASS free_before=100 free_after=100 allowance=48\n'
            serial += anchor('GT710_BREENGL_MANIFEST_BULK', manifest) + anchor('GT710_FINAL_BULK', final)
            serial += f'GT710_BREENGL_TOTAL bytes={len(startup)+len(final)+2400000} uploads=4 picture_bytes=2400000 pictures=2 unique=1\n'
            serial += 'SUITE_SEQUENCE READY breengel\n'
            (p / 'serial.txt').write_text(serial)
            result = API['capture_serial'](p)
            records = manifest.decode().splitlines()
            with self.assertRaisesRegex(ValueError, 'G28 samples and failing CASE'):
                API['breengel_picture_evidence'](p, serial, records[:1], len(startup), len(final))
            with self.assertRaisesRegex(ValueError, 'judged CASE digest missing'):
                API['breengel_picture_evidence'](p, serial.replace(' sha256='+entries[0]['sha256'], '', 1), records, len(startup), len(final))
            self.assertIn('GT710_BREENGL_PICTURE ', result)
            self.assertNotIn('1:ff000000', serial, 'serial must contain digests, never pixel runs')
            for bad in [serial.replace(entries[1]['sha256'], '0'*64, 1),
                        serial.replace('GT710_BREENGL_CHUNK 1 ', 'GT710_BREENGL_CHUNK 2 '),
                        serial.replace('uploads=4', 'uploads=3'),
                        serial.replace('picture_bytes=2400000', 'picture_bytes=1'),
                        serial + manifest.decode()]:
                (p / 'serial.txt').write_text(bad)
                with self.assertRaises(ValueError): API['capture_serial'](p)
            (p / 'serial.txt').write_text(serial)
            file = p / 'gt710-breengel-0001.rle'
            original = file.read_bytes()
            for data in [original[:-1], bytes([original[0] ^ 1]) + original[1:]]:
                file.write_bytes(data)
                with self.assertRaises(ValueError): API['capture_serial'](p)
            # Re-sign the transport anchor: the picture's judged digest must
            # still reject changed canonical pixels, beyond HTTP/chunk integrity.
            damaged = bytes([original[0] ^ 1]) + original[1:]
            file.write_bytes(damaged)
            (p/'serial.txt').write_text(serial.replace(hashlib.sha256(original).hexdigest(),
                                                       hashlib.sha256(damaged).hexdigest()))
            with self.assertRaisesRegex(ValueError, 'raw picture differs from canonical judged SHA-256'):
                API['capture_serial'](p)

    def test_receiver_enforces_sequence_lease_slot_and_per_boot_bounds(self):
        class Handler:
            def __init__(self, route, data, length=None):
                self.path = route; self.rfile = io.BytesIO(data); self.code = None
                self.connection = type('Connection', (), {'settimeout': lambda *_: None,
                                                            'shutdown': lambda *_: None})()
                self.headers = {'Content-Length': str(len(data) if length is None else length),
                                'X-Content-SHA256': hashlib.sha256(data).hexdigest()}
            def send_error(self, code, *_): self.code = code
            def send_response(self, code): self.code = code
            def send_header(self, *_): pass
            def end_headers(self): pass
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp); boot = state / 'boots/sample'; boot.mkdir(parents=True)
            route = '/gt710-upload/' + 'a'*64
            with patch.object(upload.m, 'STATE', state), patch.object(upload.m, 'read_lease', return_value=dict(id='sample', state='powered')):
                def reset(**changes):
                    intent = dict(id='sample', route=route, complete=True, suite='breengel', bytes=10,
                                  pictureUploads=0, pictureBytes=0)
                    intent.update(changes)
                    (state / 'gt710-upload.json').write_text(json.dumps(intent))
                reset()
                h = Handler(route+'/pictures/0', b'1:ff000000\n'); upload.receive(h)
                self.assertEqual(h.code, 200, 'BreenGL needs sequential picture uploads after startup')
                self.assertEqual((boot/'gt710-breengel-0000.rle').read_bytes(), b'1:ff000000\n')
                for suffix in ('/pictures/0', '/pictures/2'):
                    h = Handler(route+suffix, b'1:ff000000\n'); upload.receive(h)
                    self.assertEqual(h.code, 404)
                for length, changes in [(2**21+1, {}), (20, {'bytes': 64*2**20-10})]:
                    reset(pictureUploads=1, **changes)
                    h = Handler(route+'/pictures/1', b'x'*20, length); upload.receive(h)
                    self.assertEqual(h.code, 400)
                reset(complete=False)
                h = Handler(route+'/pictures/0', b'1:ff000000\n'); upload.receive(h)
                self.assertEqual(h.code, 404)
                reset()
                with patch.object(upload.m, 'read_lease', return_value=dict(id='other', state='powered')):
                    h = Handler(route+'/pictures/1', b'1:ff000000\n'); upload.receive(h)
                    self.assertEqual(h.code, 404)

    def test_hooks_are_x86_only_and_route_is_staged_for_breengel(self):
        source = (ROOT / 'userspace/programs/src/suite_breengel/main.rs').read_text()
        for module in ('gt710_heap', 'gt710_artifacts', 'gt710_allocs'):
            self.assertRegex(source, r'#\[cfg\(target_arch\s*=\s*"x86_64"\)\]\s*#\[path\s*=\s*"../'+module+r'.rs"\]\s*mod '+module)
        self.assertIn('.with_case_observer(', source)
        self.assertIn('.with_judged_observer(', source)
        self.assertIn('.with_finalizer(', source)
        self.assertIn('gt710_artifacts::upload()', source)
        self.assertIn('gt710_heap::encode()', source)
        evidence = source[source.index('fn evidence<'):source.index('fn heap_boundary')]
        self.assertNotIn('panic!', evidence, 'G28 refuses evidence without stopping the suite')
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        self.assertLess(runner.index('if let Err(error) = result {'), runner.index('observe(&name, frame,'))
        self.assertIn('matches!(outcome, Outcome::Fail', runner[runner.index('observe(&name, frame,'):])
        # The guest-side module imports and callback storage must be compiled out
        # on ARM; target ELF inspection accompanies the requested ARM build.
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        self.assertRegex(runner, r'#\[cfg\(target_arch\s*=\s*"x86_64"\)\]\s*judged_observer:')
        disk = (ROOT / 'scripts/metal/metal_disk.py').read_text()
        self.assertIn("'breengel'", disk[disk.index('native_suite ='):disk.index('staged =')])


if __name__ == '__main__': unittest.main()
