# Blender 5.3.1: blender -b -t 2 --factory-startup --python-exit-code 1 \
#   --python generate.py -- OUTPUT_DIRECTORY /path/to/blender/tests/files/render/openvdb/cube.vdb
import pathlib
import runpy
import shutil
import subprocess
import sys
import tarfile

import bpy

assert bpy.app.version == (5, 3, 1), bpy.app.version_string
scratch, cube = map(pathlib.Path, sys.argv[sys.argv.index('--') + 1:])
scratch = scratch.resolve()
scratch.mkdir(parents=True)
shutil.copyfile(cube, scratch / 'cube.vdb')
sources = pathlib.Path(__file__).resolve().parent
for case in ('reference', 'disk', 'loops', 'still', 'extended', 'sockets'):
    runpy.run_path(str(sources / f'{case}.py'), init_globals={'fixture_dir': scratch})

# One zstd frame shares Blender's DNA and other common data across scenes.
files = sorted(path for path in scratch.rglob('*') if path.is_file() and (
    path.suffix in {'.blend', '.vdb', '.json'} or
    'stock_disk' in path.relative_to(scratch).parts))
archive = scratch / 'fixtures.tar'
with tarfile.open(archive, 'w', format=tarfile.USTAR_FORMAT) as tar:
    for path in files:
        info = tarfile.TarInfo(path.relative_to(scratch).as_posix())
        info.size = path.stat().st_size
        with path.open('rb') as stream:
            tar.addfile(info, stream)
result = subprocess.check_output(['zstd', '-q', '--long=23', '-19', '-c', str(archive)])
assert len(result) <= 150_000, len(result)
(sources / 'fixtures.tar.zst').write_bytes(result)
print(f'Simulation fixtures: {len(files)} files, {len(result)} bytes compressed')
