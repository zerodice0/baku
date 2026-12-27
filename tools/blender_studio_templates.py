#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Pack Blender's editable text templates, without executing any of them."""
from argparse import ArgumentParser
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument('blender_source', type=Path)
    args = parser.parse_args()
    root = args.blender_source
    scripts = root / 'scripts'
    files = {'COPYING': root / 'COPYING'}
    for suffix in ('py', 'osl', 'toml'):
        folder = scripts / f'templates_{suffix}'
        templates = sorted(folder.rglob(f'*.{suffix}'))
        if not templates:
            parser.error(f'no Blender templates in {folder}')
        files.update((path.relative_to(scripts).as_posix(), path) for path in templates)
    output = Path(__file__).resolve().parents[1] / 'crates/ba-commands/src/native_script_ops/ops/files_presets/studio_templates.zip'
    with ZipFile(output, 'w') as archive:
        for name, source in sorted(files.items()):
            archive.writestr(ZipInfo(name), source.read_bytes(), ZIP_DEFLATED)


if __name__ == '__main__':
    main()
