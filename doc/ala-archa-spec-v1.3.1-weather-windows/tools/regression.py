#!/usr/bin/env python3
"""Optional release test. Compile isolated copies and expect specific Rust test failures."""
from pathlib import Path
from tempfile import TemporaryDirectory
import os
import random
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def run(directory, target, expected_failure=None, suite=None):
    cmd = ['cargo', 'test', '--locked', '--offline', '--manifest-path', 'kernel/Cargo.toml']
    if suite:
        cmd.extend(['--test', suite])
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    result = subprocess.run(cmd, cwd=directory, env=env, text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT)
    if expected_failure:
        ok = (result.returncode != 0 and 'test result: FAILED' in result.stdout and
              'test replay_2026 ... FAILED' in result.stdout and expected_failure in result.stdout)
    else:
        ok = result.returncode == 0 and 'test replay_2026 ... ok' in result.stdout
    if not ok:
        raise RuntimeError(result.stdout)


def copy_fixture(temp, label):
    here = temp / label
    for part in ('kernel', 'reference'):
        shutil.copytree(ROOT / part, here / part, ignore=shutil.ignore_patterns('target'))
    return here


def main():
    with TemporaryDirectory(prefix='window131-') as root:
        temp = Path(root)
        good = copy_fixture(temp, 'reordered')
        rng = random.Random(3370)
        for csv in sorted((good / 'reference').glob('*.csv')):
            title, *lines = csv.read_text().splitlines()
            rng.shuffle(lines)
            csv.write_text('\n'.join([title] + lines) + '\n')
        run(good, temp / 'build-reordered')
        print('OK: shuffled input matches the original expectations.')
        for label, src, old, new, marker in [
            ('same', 'src/lib.rs', 'let same = (0..4)', 'let same = (2..4)', '2026-'),
            ('cold', 'tests/replay.rs', 'let c = o[1..6]',
             'let c = o[0] != "2026-12-07" && o[1..6]', '2026-12-07'),
        ]:
            here = copy_fixture(temp, label)
            file = here / 'kernel' / src
            text = file.read_text()
            if text.count(old) != 1:
                raise RuntimeError(f'Check the mutation site in {src}')
            file.write_text(text.replace(old, new))
            run(here, temp / ('build-' + label), marker, 'replay')
            print(f'OK: replay_2026 rejected the {label} mutation.')
        for label in ('duplicate', 'missing'):
            here = copy_fixture(temp, label)
            file = here / 'reference/partial.csv'
            rows = file.read_text().splitlines()
            rows.pop()
            if label == 'duplicate':
                rows.append(rows[1])
            file.write_text('\n'.join(rows) + '\n')
            run(here, temp / ('build-' + label),
                'duplicate' if label == 'duplicate' else '255', 'replay')
            print(f'OK: replay_2026 rejected {label} decision data.')


if __name__ == '__main__':
    main()
