"""dxcam 采集吞吐测试（去掉 md5，用抽样校验和）。"""
import sys
import time
import dxcam
import numpy as np

mode = sys.argv[1] if len(sys.argv) > 1 else "grab"

cam = dxcam.create(output_idx=0, output_color="RGB")
print("create ok", cam.width, cam.height, flush=True)


def checksum(f):
    return int(f[::37, ::37].astype(np.int64).sum())


if mode == "grab":
    t0 = time.perf_counter()
    n = 0
    sums = set()
    gaps = []
    last = None
    while time.perf_counter() - t0 < 3.0:
        f = cam.grab()
        if f is not None:
            now = time.perf_counter()
            if last is not None:
                gaps.append(now - last)
            last = now
            n += 1
            sums.add(checksum(f))
    gaps.sort()
    print(f"grab n={n} sums={len(sums)} fps={n/3.0:.1f} p50gap={gaps[len(gaps)//2]*1000:.1f}ms maxgap={gaps[-1]*1000:.1f}ms", flush=True)
else:
    region = (0, 0, 3840, 600) if mode == "region" else None
    cam.start(target_fps=240, video_mode=True, region=region)
    t0 = time.perf_counter()
    n = 0
    none = 0
    sums = set()
    gaps = []
    last = None
    while time.perf_counter() - t0 < 3.0:
        f = cam.get_latest_frame()
        if f is None:
            none += 1
            continue
        now = time.perf_counter()
        if last is not None:
            gaps.append(now - last)
        last = now
        n += 1
        sums.add(checksum(f))
    cam.stop()
    gaps.sort()
    print(f"mode={mode} n={n} none={none} sums={len(sums)} fps={n/3.0:.1f} p50gap={gaps[len(gaps)//2]*1000:.1f}ms maxgap={gaps[-1]*1000:.1f}ms", flush=True)
