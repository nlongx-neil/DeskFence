"""按 z 序自顶向下 dump 顶层窗口（含可见性/透明度/矩形），定位点击实际命中的层级。"""
import ctypes
from ctypes import wintypes

ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
user32 = ctypes.WinDLL("user32", use_last_error=True)
user32.GetTopWindow.restype = wintypes.HWND
user32.GetWindow.restype = wintypes.HWND
user32.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]


def info(h):
    t = ctypes.create_unicode_buffer(200)
    c = ctypes.create_unicode_buffer(120)
    user32.GetWindowTextW(h, t, 200)
    user32.GetClassNameW(h, c, 120)
    r = wintypes.RECT()
    user32.GetWindowRect(h, ctypes.byref(r))
    ex = user32.GetWindowLongW(h, -20) & 0xFFFFFFFF
    return t.value, c.value, (r.left, r.top, r.right, r.bottom), ex


h = user32.GetTopWindow(None)
i = 0
while h and i < 25:
    title, cls, rect, ex = info(h)
    print(f"{i:2d} hwnd={h:>10} vis={int(bool(user32.IsWindowVisible(h)))} lay={int(bool(ex & 0x80000))} "
          f"tr={int(bool(ex & 0x20))} top={int(bool(ex & 0x8))} noact={int(bool(ex & 0x8000000))} "
          f"rect={rect} cls={cls!r} title={title!r}")
    h = user32.GetWindow(h, 2)  # GW_HWNDNEXT
    i += 1
