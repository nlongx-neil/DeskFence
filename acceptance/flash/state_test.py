"""用 Shell.Application 显示桌面，并验证点击空白处后是否真的落在桌面整理层。"""
import ctypes
import sys
import time
from ctypes import wintypes

ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
user32 = ctypes.WinDLL("user32", use_last_error=True)


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [("dx", ctypes.c_long), ("dy", ctypes.c_long), ("mouseData", wintypes.DWORD),
                ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD),
                ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong))]


class INPUT(ctypes.Structure):
    class _U(ctypes.Union):
        _fields_ = [("mi", MOUSEINPUT)]
    _fields_ = [("type", wintypes.DWORD), ("u", _U)]


def send(x=None, y=None, flags=0):
    i = INPUT()
    i.type = 0
    i.u.mi = MOUSEINPUT(0, 0, 0, flags, 0, None)
    if x is not None:
        i.u.mi.dx = int(round(x * 65535 / 3839))
        i.u.mi.dy = int(round(y * 65535 / 2159))
    user32.SendInput(1, ctypes.byref(i), ctypes.sizeof(INPUT))


def name(h):
    t = ctypes.create_unicode_buffer(200)
    c = ctypes.create_unicode_buffer(120)
    user32.GetWindowTextW(h, t, 200)
    user32.GetClassNameW(h, c, 120)
    return f"{c.value}|{t.value}"


action = sys.argv[1] if len(sys.argv) > 1 else "min"
import subprocess
if action == "min":
    subprocess.run(["powershell", "-NoProfile", "-Command",
                    "(New-Object -ComObject Shell.Application).MinimizeAll()"], check=False)
elif action == "undo":
    subprocess.run(["powershell", "-NoProfile", "-Command",
                    "(New-Object -ComObject Shell.Application).UndoMinimizeAll()"], check=False)
time.sleep(0.7)
fg = user32.GetForegroundWindow()
print("foreground:", fg, name(fg))
px, py = 1400, 1300
print("before hit:", name(user32.WindowFromPoint(wintypes.POINT(px, py))))
send(px, py, 0x0001 | 0x8000 | 0x4000)
time.sleep(0.05)
send(flags=0x0002)
time.sleep(0.05)
send(flags=0x0004)
time.sleep(0.4)
fg = user32.GetForegroundWindow()
print("after  hit:", name(user32.WindowFromPoint(wintypes.POINT(px, py))), "fg:", name(fg))
