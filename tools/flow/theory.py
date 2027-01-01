"""Potential flow over a low hill against the exact linear answer, and the first layer at Askervein's kind of ridge."""
import numpy as np

from mass import solve


def low_hill(dx, first, high=10.0, half=300.0, size=6000.0):
    at = (np.arange(int(size / dx)) + 0.5) * dx - size / 2
    x, y = np.meshgrid(at, at)
    z = high * np.exp(-(x**2 + y**2) / half**2 / 2)
    k = 2 * np.pi * np.fft.fftfreq(len(at), dx)
    kx, ky = np.meshgrid(k, k)
    size = np.hypot(kx, ky)
    size[0, 0] = 1
    exact = np.fft.ifft2(np.fft.fft2(z) * kx**2 / size * np.exp(-size * first / 2)).real
    m, _ = solve(z, dx, first=first, growth=1.2, top=4000.0, sheared=False)
    mine = m[0, 0] - 1
    return mine.max() / exact.max(), np.sqrt(((mine - exact) ** 2).mean()) / exact.std()


for dx, first in ((120.0, 40.0), (60.0, 20.0)):
    print("linear theory: dx", dx, "speed-up at the top against exact, error over the spread", low_hill(dx, first))

at = (np.arange(120) + 0.5) * 30 - 1800
z = 116 / (1 + (at / 215) ** 2) ** 1.5 * np.ones((120, 1))
for how in (dict(), dict(first=10.0), dict(sheared=False), dict(vertical=0.25), dict(vertical=4.0), dict(z0=0.3)):
    m, facts = solve(z, 30.0, top=1800.0, **how)
    print("ridge 116 m", how, "speed-up at the crest", (m[0, 0][60].max() - 1).round(2))
