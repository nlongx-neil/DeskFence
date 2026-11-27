"""测量不同粒度逐帧差异核的耗时，决定采集循环的预算。"""
import time
import numpy as np
from PIL import Image

frame = np.asarray(Image.open("acceptance/flash/desktop-before.png").convert("RGB")).copy()
prev4 = frame[::4, ::4].astype(np.int16)
prev_top = frame[:200].astype(np.int16)
f4 = frame[::4, ::4]

N = 60


def bench(name, fn):
    fn()
    t0 = time.perf_counter()
    for _ in range(N):
        fn()
    dt = (time.perf_counter() - t0) / N * 1000
    print(f"{name}: {dt:.2f} ms")


bench("coarse stride4 int16 diff", lambda: (np.abs(f4.astype(np.int16) - prev4).max(axis=2) > 6))
bench("top200 full int16 diff", lambda: (np.abs(frame[:200].astype(np.int16) - prev_top).max(axis=2) > 6))
bench("top200 stride2 int16 diff", lambda: (np.abs(frame[:200, ::2].astype(np.int16) - prev_top[:, ::2]).max(axis=2) > 6))
bench("sum stride8", lambda: int(frame[::8, ::8].astype(np.int64).sum()))
