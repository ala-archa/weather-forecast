"""Takes the satellite maps for the example surface_archive out of the archive of the research.

surface_archive.py <archive.zip> <new directory>

The archive is not trusted: it is only read, nothing of it is run. Keep the directory below
target/ and out of git.
"""

import csv
import io
import sys
import zipfile
from pathlib import Path

import numpy as np

STUDY = 'ala-archa-joint-weather-2026/snow/'
SIDE = 252


def main():
    archive, directory = sys.argv[1:]
    directory = Path(directory)
    directory.mkdir(parents=True)
    with zipfile.ZipFile(archive) as study, (directory / 'scenes.csv').open('w') as out:
        print('t,id,created,file', file=out)
        for year in (2024, 2025, 2026):
            rows = csv.DictReader(io.StringIO(study.read(f'{STUDY}sources{year}.csv').decode()))
            rows = list(rows)
            maps = np.load(io.BytesIO(study.read(f'{STUDY}scl{year}.npz')), allow_pickle=False)
            maps = maps['core']
            if maps.shape != (len(rows), SIDE, SIDE) or maps.dtype != np.uint8:
                raise ValueError(f'{year}: {maps.shape} {maps.dtype}')
            for number, (row, codes) in enumerate(zip(rows, maps)):
                name = f'{year}-{number:03}.scl8'
                (directory / name).write_bytes(codes.tobytes())
                print(row['t'], row['id'], row['created'], name, sep=',', file=out)
        # What the research had: the share of the cells that were seen lately.
        (directory / 'runs.csv').write_bytes(study.read(STUDY + 'runs.csv'))


if __name__ == '__main__':
    main()
