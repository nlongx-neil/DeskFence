"""以 1ms 轮询叠加层窗口样式/矩形，捕捉「点击瞬间是否短暂出现了 WS_CAPTION」。

同时在轮询期间注入 点宠物/点桌面 点击，输出样式变化时间线。
"""
import ctypes
import threading
import time
from ctypes import wintypes

ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
u = ctypes.WinDLL("user32")
WS_CAPTION = 0x00C00000
WS_THICKFRAME = 0x00040000
WS_BORDER = 0x00800000

OVERLAY_TITLE = "DeskKeeper 桌面整理层"


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [("dx", ctypes.c_long), ("dy", ctypes.c_long), ("mouseData", wintypes.DWORD),
                ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD),
                ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong))]


class INPUT(ctypes.Structure):
    class _U(ctypes.Union):
        _fields_ = [("mi", MOUSEINPUT)]
    _fields_ = [("type", wintypes.DWORD), ("u", _U)]


def send(x, y, flags):
    i = INPUT()
    i.type = 0
    i.u.mi = MOUSEINPUT(0, 0, 0, flags, 0, None)
    if x is not None:
        i.u.mi.dx = int(round(x * 65535 / 3839))
        i.u.mi.dy = int(round(y * 65535 / 2159))
    u.SendInput(1, ctypes.byref(i), ctypes.sizeof(INPUT))


def click_at(x, y):
    send(x, y, 0x0001 | 0x8000 | 0x4000)
    time.sleep(0.05)
    send(0, 0, 0x0002)
    time.sleep(0.04)
    send(0, 0, 0x0004)


def rect(h):
    r = wintypes.RECT()
    u.GetWindowRect(h, ctypes.byref(r))
    return (r.left, r.top, r.right, r.bottom)


h = u.FindWindowW(None, OVERLAY_TITLE)
print("overlay", h, rect(h))
stop = threading.Event()
t0 = time.perf_counter()


def poll():
    last = None
    while not stop.is_set():
        st = u.GetWindowLongW(h, -16) & 0xFFFFFFFF
        ex = u.GetWindowLongW(h, -20) & 0xFFFFFFFF
        r = rect(h)
        fg = u.GetForegroundWindow()
        cur = (st, ex, r, fg)
        if cur != last:
            print(f"[{time.perf_counter()-t0:7.3f}] style={st:#010x} cap={int(bool(st & WS_CAPTION))} "
                  f"thick={int(bool(st & WS_THICKFRAME))} ex={ex:#010x} rect={r} fg={fg}", flush=True)
            last = cur
        time.sleep(0.001)


th = threading.Thread(target=poll, daemon=True)
th.start()


def clicks():
    time.sleep(0.5)
    for i in range(6):
        print(f"[{time.perf_counter()-t0:7.3f}] -- pet down", flush=True)
        click_at(2574, 836)
        time.sleep(0.5)
        print(f"[{time.perf_counter()-t0:7.3f}] -- desktop down", flush=True)
        click_at(1400, 1300)
        time.sleep(0.5)


ct = threading.Thread(target=clicks)
ct.start()
ct.join()
stop.set()
th.join(timeout=1)
print("done")
