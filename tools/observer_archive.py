"""Takes the tables for the examples of the crate ala out of the archive of the research.

observer_archive.py <archive.zip> <new directory>

The measurements are for the team only: keep the directory below target/ and out of git.
"""

import gzip
import io
import sys
import zipfile
from pathlib import Path

import numpy as np

STUDY = 'ala-archa-joint-weather-2026/'
TABLES = [
    'trip/synop.csv.gz',
    'trip/stations.csv.gz',
    'trip/wind.csv.gz',
    'trip/rain_fit.csv',
    'trip/return.csv',
    'storm/messages.csv',
    'storm/exact.csv.gz',
    'storm/metar.csv.gz',
]


def main():
    archive, directory = sys.argv[1:]
    directory = Path(directory)
    directory.mkdir(parents=True)
    with zipfile.ZipFile(archive) as study:
        for name in TABLES:
            content = study.read(STUDY + name)
            if name.endswith('.gz'):
                content = gzip.decompress(content)
            (directory / Path(name).name.removesuffix('.gz')).write_bytes(content)
        fields = np.load(io.BytesIO(study.read(STUDY + 'trip/ensemble.npz')))
    # Leads of 3, 6 ... 84 h and the members from 0 to 50, all in one line.
    for field in 'TPW':
        with (directory / f'{field}.csv').open('w') as out:
            for run, values in zip(fields['d' + field], fields[field]):
                numbers = values.astype(float).ravel().tolist()
                print(run, *map(repr, numbers), sep=',', file=out)


if __name__ == '__main__':
    main()
