"""单次点击宠物后，轮询气泡窗口状态，确认点击是否被应用识别。"""
import ctypes
import time
from ctypes import wintypes

ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
u = ctypes.WinDLL("user32")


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


def rect(h):
    r = wintypes.RECT()
    u.GetWindowRect(h, ctypes.byref(r))
    return (r.left, r.top, r.right, r.bottom)


pet = u.FindWindowW(None, "DeskKeeper · 桌面宠物")
bub = u.FindWindowW(None, "DeskKeeper · 宠物提示")
print("pet", pet, rect(pet) if pet else None)
print("bubble", bub, rect(bub) if bub else None, "vis", u.IsWindowVisible(bub) if bub else None)

x, y = 2574, 836
send(x, y, 0x0001 | 0x8000 | 0x4000)
time.sleep(0.15)
send(0, 0, 0x0002)
time.sleep(0.08)
send(0, 0, 0x0004)
for i in range(20):
    time.sleep(0.1)
    print(i, "vis", u.IsWindowVisible(bub) if bub else None, rect(bub) if bub else None,
          "fg", u.GetWindowTextW(u.GetForegroundWindow(), ctypes.create_unicode_buffer(64), 64))
