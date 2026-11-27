"""对比：同一线程 vs 跨线程 SetWindowSubclass 的返回值与消息是否被拦截。"""
import ctypes
import threading
import time
from ctypes import wintypes

user32 = ctypes.WinDLL("user32", use_last_error=True)
comctl32 = ctypes.WinDLL("comctl32", use_last_error=True)

LRESULT = ctypes.c_ssize_t
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)
SUBCLASSPROC = ctypes.WINFUNCTYPE(LRESULT, wintypes.HWND, wintypes.UINT, wintypes.WPARAM,
                                  wintypes.LPARAM, ctypes.c_size_t, ctypes.c_size_t)

user32.RegisterClassW.argtypes = [ctypes.c_void_p]
user32.CreateWindowExW.restype = wintypes.HWND
user32.DefWindowProcW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.DefWindowProcW.restype = LRESULT
user32.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.SendMessageW.restype = LRESULT
comctl32.SetWindowSubclass.argtypes = [wintypes.HWND, SUBCLASSPROC, ctypes.c_size_t, ctypes.c_size_t]
comctl32.SetWindowSubclass.restype = wintypes.BOOL
comctl32.DefSubclassProc.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
comctl32.DefSubclassProc.restype = LRESULT

WM_TEST = 0x8000 + 10
sub_seen = []


class WNDCLASSW(ctypes.Structure):
    _fields_ = [("style", wintypes.UINT), ("lpfnWndProc", WNDPROC), ("cbClsExtra", ctypes.c_int),
                ("cbWndExtra", ctypes.c_int), ("hInstance", wintypes.HINSTANCE),
                ("hIcon", wintypes.HICON), ("hCursor", wintypes.HANDLE),
                ("hbrBackground", wintypes.HBRUSH), ("lpszMenuName", wintypes.LPCWSTR),
                ("lpszClassName", wintypes.LPCWSTR)]


@SUBCLASSPROC
def sub(h, msg, wp, lp, _id, _data):
    if msg == WM_TEST:
        sub_seen.append(threading.get_ident())
        return 99
    return comctl32.DefSubclassProc(h, msg, wp, lp)


state = {}


def owner_thread():
    hinst = ctypes.windll.kernel32.GetModuleHandleW(None)

    @WNDPROC
    def proc(h, msg, wp, lp):
        return user32.DefWindowProcW(h, msg, wp, lp)

    wc = WNDCLASSW()
    wc.lpfnWndProc = proc
    wc.hInstance = hinst
    wc.lpszClassName = "DK_SubclassTest2"
    user32.RegisterClassW(ctypes.byref(wc))
    h = user32.CreateWindowExW(0, "DK_SubclassTest2", "t", 0, 0, 0, 100, 100, None, None, hinst, None)
    state["hwnd"] = h
    # 同线程安装
    ok = comctl32.SetWindowSubclass(h, sub, 1, 0)
    state["same_ok"] = bool(ok)
    state["same_ret"] = int(user32.SendMessageW(h, WM_TEST, 0, 0))
    sub_seen.clear()
    state["ready"] = True
    msg = wintypes.MSG()
    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))


th = threading.Thread(target=owner_thread, daemon=True)
th.start()
while not state.get("ready"):
    time.sleep(0.01)
h = state["hwnd"]
print("same-thread: ok=", state["same_ok"], "SendMessage=", state["same_ret"], "sub_seen_after_clear=", sub_seen)

# 跨线程安装（不同 id，避免同 id 重复）
ok = comctl32.SetWindowSubclass(h, sub, 2, 0)
ret = user32.SendMessageW(h, WM_TEST, 0, 0)
print("cross-thread: ok=", bool(ok), "SendMessage=", int(ret), "sub_seen=", sub_seen,
      "err=", ctypes.get_last_error())
