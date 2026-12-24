"""Run with Blender 5.3.1: blender -b -t 2 --python-exit-code 1 --python generate.py -- WORKDIR.

WORKDIR must be an existing scratch directory. Requires zstd on PATH.
The compressed records are filename, byte length (each newline terminated), then the bytes.
"""
import pathlib
import subprocess
import sys

import bpy

source = pathlib.Path(__file__).resolve().parent
work = pathlib.Path(sys.argv[sys.argv.index('--') + 1]).resolve(strict=True)
if bpy.app.version != (5, 3, 1):
    raise RuntimeError('These fixtures require Blender 5.3.1')
records = []
for case in ('coupled', 'motion', 'fields', 'paths', 'sph', 'influences'):
    name = f'reference_{case}.py'
    script = source / name
    exec(compile(script.read_bytes(), str(script), 'exec'), {'__file__': str(work / name)})

for filename in ['moving_emitter', 'deforming_emitter', 'moving_floor', 'deforming_floor']:
    records.append(work / (filename + '.blend'))
for prefix in ('field', 'paths', 'sph', 'influence', 'final'):
    records.extend(sorted(work.glob(prefix + '-*.blend')))
for name in ('motion', 'fields', 'sph', 'paths', 'influences', 'final'):
    records.append(work / f'stock-{name}.json')

archive = work / 'stock.zst'
with subprocess.Popen(['zstd', '-q', '-f', '-19', '--long=24', '-o', str(archive)], stdin=subprocess.PIPE) as zstd:
    for path in records:
        data = path.read_bytes()
        if path.suffix == '.blend' and not data.startswith(b'BLENDER'):
            data = subprocess.check_output(['zstd', '-dc', str(path)])
        zstd.stdin.write(f'{path.name}\n{len(data)}\n'.encode('ascii'))
        zstd.stdin.write(data)
    zstd.stdin.close()
    if zstd.wait():
        raise RuntimeError('Failed to pack particle stock fixtures')
if archive.stat().st_size > 150_000:
    raise RuntimeError('Regenerated stock fixture archive exceeds 150 KB')
print(archive)
