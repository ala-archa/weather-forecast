"""The table of a library: table.py <answers> <prefix> <file of LIBRARY.md>."""
import json
import struct
import sys

import numpy as np

answers, prefix, path = sys.argv[1:]
b = open(path, "rb").read()
count = struct.unpack_from("<I", b, 48)[0]
n = 235
directions = np.frombuffer(b, "<f4", count, 256)
states = np.frombuffer(b, "<u4", count, 256 + 4 * count)
planes = np.frombuffer(b, "<f4", 3 * count * n * n, 256 + 8 * count).reshape(3, count, n, n)
marks = np.frombuffer(b, "u1", count * n * n, 256 + 8 * count + 12 * count * n * n).reshape(count, n, n)
print("| Откуда | Шагов | Последнее изменение | Состояние | Метка 1 | Метка 2 | Метка 4 | Хижина: доля | метка | k |\n|---|---|---|---|---|---|---|---|---|---|")
for i, d in enumerate(directions):
    name = f"{int(d):03d}" + ("" if d % 1 == 0 else f"{d % 1:g}"[1:])
    change = json.load(open(f"{answers}/{prefix}_{name}/state.json"))["change"] if states[i] else {"0": 0}
    step = max(change, key=int)
    share = [((marks[i] & m) > 0).mean() * 100 for m in (1, 2, 4)]
    hut = np.hypot(*planes[:2, i, 51, 59])
    print(f"| {d:g} | {step} | {change[step]:.4f} | {states[i]} | {share[0]:.2f} % | {share[1]:.1f} % | {share[2]:.1f} % | {hut:.2f} | {marks[i, 51, 59]} | {planes[2, i, 51, 59]:.4f} |".replace(".", ","))
