"""确定性探针：向叠加层发送 WM_NCACTIVATE，观察顶部是否被画出一条标题栏。

只做激活/取消激活两种消息，不发送 WM_NCCALCSIZE（需要有效结构体指针）。
"""
import ctypes
import time
from ctypes import wintypes

import dxcam
import numpy as np
from PIL import Image

ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
u = ctypes.WinDLL("user32")
u.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
u.SendMessageW.restype = ctypes.c_ssize_t
WM_NCACTIVATE = 0x0086
overlay = u.FindWindowW(None, "DeskKeeper 桌面整理层")
print("overlay", overlay, flush=True)

cam = dxcam.create(output_idx=0, output_color="RGB")
prev = None


def scan(tag, seconds=1.0):
    global prev
    end = time.perf_counter() + seconds
    hits = []
    while time.perf_counter() < end:
        f = cam.grab()
        if f is None:
            continue
        top = f[0:60]
        if prev is not None:
            m = (top != prev).any(axis=2)
            rows = np.where(m.sum(axis=1) > 1920)[0]
            if rows.size:
                hits.append(int(rows.max()) + 1)
                Image.fromarray(f[0:120]).save(f"acceptance/flash/nc-{tag}-{len(hits)}.png")
        prev = top.copy()
    print(f"{tag}: 整宽带帧数={len(hits)} 带宽={hits}", flush=True)


scan("idle", 0.8)
print("send WM_NCACTIVATE(TRUE)", flush=True)
u.SendMessageW(overlay, WM_NCACTIVATE, 1, 0)
scan("activate", 1.2)
print("send WM_NCACTIVATE(FALSE)", flush=True)
u.SendMessageW(overlay, WM_NCACTIVATE, 0, 0)
scan("deactivate", 1.2)
