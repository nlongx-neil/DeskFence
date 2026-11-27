"""列出本项目相关窗口（物理像素，Per-Monitor DPI Aware）。"""
import ctypes
from ctypes import wintypes

ctypes.windll.user32.SetProcessDpiAwarenessContext(-4)  # PER_MONITOR_AWARE_V2
user32 = ctypes.WinDLL("user32", use_last_error=True)
user32.EnumWindows.argtypes = [ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM), wintypes.LPARAM]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.GetForegroundWindow.restype = wintypes.HWND


def info(hwnd):
    buf = ctypes.create_unicode_buffer(512)
    user32.GetWindowTextW(hwnd, buf, 512)
    title = buf.value
    cbuf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, cbuf, 256)
    cls = cbuf.value
    r = wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(r))
    style = user32.GetWindowLongW(hwnd, -16) & 0xFFFFFFFF
    ex = user32.GetWindowLongW(hwnd, -20) & 0xFFFFFFFF
    return dict(hwnd=hwnd, title=title, cls=cls, rect=(r.left, r.top, r.right, r.bottom),
                visible=bool(user32.IsWindowVisible(hwnd)), style=hex(style), ex=hex(ex),
                topmost=bool(ex & 0x8), noactivate=bool(ex & 0x08000000), layered=bool(ex & 0x80000))


found = []


@ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM)
def cb(hwnd, _):
    d = info(hwnd)
    if d["visible"] and (d["title"].startswith("DeskKeeper") or d["cls"] in ("Progman", "WorkerW", "Shell_TrayWnd")):
        found.append(d)
    return True


user32.EnumWindows(cb, 0)
for d in found:
    print(d)
fg = user32.GetForegroundWindow()
print("foreground:", info(fg))
r = wintypes.RECT()
print("virtual screen:", user32.GetSystemMetrics(76), user32.GetSystemMetrics(77), user32.GetSystemMetrics(78), user32.GetSystemMetrics(79))
