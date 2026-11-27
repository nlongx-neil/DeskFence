"""多轮「点宠物→点桌面」交替点击 + DXGI 逐帧采集，量化顶部带状闪烁。

用法: python acceptance/flash/capture_rounds.py [轮数]
输出: acceptance/flash/run-<时间戳>/
  - events.json    每帧变化量化数据 + 每轮点击上下文 + 关联结果
  - band-*.png     事件帧顶部带状区域原图（含前一帧对照）
  - context-*.png  事件帧整屏 1/4 缩略图
"""
import ctypes
import json
import os
import sys
import threading
import time
from ctypes import wintypes

import dxcam
import numpy as np
from PIL import Image

OUT_ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)))

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

# ---- DPI 感知（必须最早调用，否则坐标被虚拟化） ----
ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))

user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.GetForegroundWindow.restype = wintypes.HWND
user32.WindowFromPoint.restype = wintypes.HWND
user32.WindowFromPoint.argtypes = [wintypes.POINT]
user32.GetAncestor.restype = wintypes.HWND
user32.SendInput.restype = ctypes.c_uint

PETS = "DeskKeeper · 桌面宠物"
BUBBLE = "DeskKeeper · 宠物提示"

PET_CENTER = (2574, 836)
DESKTOP_POINTS = [(1400, 1300), (1950, 1650), (1150, 1850), (2300, 1250), (850, 1150), (2050, 350)]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [("dx", ctypes.c_long), ("dy", ctypes.c_long), ("mouseData", wintypes.DWORD),
                ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD),
                ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong))]


class INPUT(ctypes.Structure):
    class _U(ctypes.Union):
        _fields_ = [("mi", MOUSEINPUT)]
    _fields_ = [("type", wintypes.DWORD), ("u", _U)]


MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_ABSOLUTE = 0x8000
MOUSEEVENTF_VIRTUALDESK = 0x4000
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004

SCREEN_W, SCREEN_H = 3840, 2160


def send_mouse(flags, x=None, y=None):
    inp = INPUT()
    inp.type = 0
    inp.u.mi = MOUSEINPUT(0, 0, 0, flags, 0, None)
    if x is not None:
        inp.u.mi.dx = int(round(x * 65535 / (SCREEN_W - 1)))
        inp.u.mi.dy = int(round(y * 65535 / (SCREEN_H - 1)))
    user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))


def move_to(x, y, steps=6):
    pos = wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(pos))
    sx, sy = pos.x, pos.y
    for i in range(1, steps + 1):
        nx = sx + (x - sx) * i / steps
        ny = sy + (y - sy) * i / steps
        send_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny)
        time.sleep(0.004)


def cursor_pos():
    p = wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(p))
    return (p.x, p.y)


def win_title(hwnd):
    b = ctypes.create_unicode_buffer(256)
    user32.GetWindowTextW(hwnd, b, 256)
    return b.value


def win_class(hwnd):
    b = ctypes.create_unicode_buffer(128)
    user32.GetClassNameW(hwnd, b, 128)
    return b.value


def win_rect(hwnd):
    r = wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(r))
    return (r.left, r.top, r.right, r.bottom)


def window_at(x, y):
    h = user32.WindowFromPoint(wintypes.POINT(x, y))
    if not h:
        return None
    root = user32.GetAncestor(h, 2)
    return dict(cls=win_class(root), title=win_title(root), rect=win_rect(root))


def find(title):
    return user32.FindWindowW(None, title)


def ctx_snapshot():
    fg = user32.GetForegroundWindow()
    pet = find(PETS)
    bub = find(BUBBLE)
    return dict(
        fg=dict(cls=win_class(fg) if fg else "", title=win_title(fg) if fg else ""),
        pet_rect=win_rect(pet) if pet else None,
        bubble=dict(visible=bool(user32.IsWindowVisible(bub)) if bub else False,
                    rect=win_rect(bub) if bub else None),
        cursor=cursor_pos(),
    )


def click(x, y, hold=0.032):
    path = []
    pos = wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(pos))
    sx, sy = pos.x, pos.y
    for i in range(1, 7):
        nx = sx + (x - sx) * i / 6
        ny = sy + (y - sy) * i / 6
        send_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny)
        path.append((round(nx), round(ny)))
        time.sleep(0.004)
    time.sleep(0.04)
    before = ctx_snapshot()
    hit = window_at(x, y)
    t_down = time.perf_counter()
    send_mouse(MOUSEEVENTF_LEFTDOWN)
    time.sleep(hold)
    send_mouse(MOUSEEVENTF_LEFTUP)
    t_up = time.perf_counter()
    time.sleep(0.02)
    after = ctx_snapshot()
    return dict(x=x, y=y, t_down=t_down, t_up=t_up, hit=hit, before=before, after=after,
                move_from=(sx, sy), move_path=path)


# ---------------- WinEvent 时间线（窗口显示/隐藏/层级/位置变化） ----------------
WINEVENTPROC = ctypes.WINFUNCTYPE(None, wintypes.HANDLE, wintypes.DWORD, wintypes.HWND,
                                  wintypes.LONG, wintypes.LONG, wintypes.DWORD, wintypes.DWORD)
user32.SetWinEventHook.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE,
                                   WINEVENTPROC, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD]
user32.SetWinEventHook.restype = wintypes.HANDLE
user32.GetMessageW.argtypes = [ctypes.POINTER(wintypes.MSG), wintypes.HWND, wintypes.UINT, wintypes.UINT]
user32.UnhookWinEvent.argtypes = [wintypes.HANDLE]

EVENT_NAMES = {
    0x0003: "FOREGROUND", 0x000A: "MOVESIZESTART", 0x000B: "MOVESIZEEND",
    0x0016: "MINIMIZESTART", 0x0017: "MINIMIZEEND",
    0x8000: "CREATE", 0x8001: "DESTROY", 0x8002: "SHOW", 0x8003: "HIDE",
    0x8004: "REORDER", 0x800B: "LOCATIONCHANGE", 0x800C: "NAMECHANGE",
    0x8017: "CLOAKED", 0x8018: "UNCLOAKED",
}
WATCH_CLASSES = {"Window Class", "Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd",
                 "Chrome_WidgetWin_1"}


class WinEventLog:
    def __init__(self):
        self.records = []
        self.known = {}
        self.hooks = []
        self.lock = threading.Lock()

    def label(self, hwnd):
        for name, h in self.known.items():
            if h and h == hwnd:
                return name
        return ""

    def start(self):
        self.known = {
            "overlay": find("DeskKeeper 桌面整理层"),
            "pet": find(PETS),
            "bubble": find(BUBBLE),
        }

        def cb(_hook, event, hwnd, _obj, _child, _thread, _ms):
            cls = win_class(hwnd) if hwnd else ""
            if cls not in WATCH_CLASSES:
                return
            try:
                r = win_rect(hwnd)
            except Exception:
                r = None
            with self.lock:
                self.records.append(dict(t=time.perf_counter(), event=event,
                                         name=EVENT_NAMES.get(event, hex(event)),
                                         cls=cls, label=self.label(hwnd), hwnd=hwnd, rect=r))

        self.proc = WINEVENTPROC(cb)

        def loop():
            # 必须在本线程安装钩子并在本线程泵消息，否则 out-of-context 事件不会投递。
            for lo, hi in ((0x0001, 0x0020), (0x8000, 0x8020)):
                h = user32.SetWinEventHook(lo, hi, None, self.proc, 0, 0, 0)
                if h:
                    self.hooks.append(h)
            msg = wintypes.MSG()
            while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
                user32.TranslateMessage(ctypes.byref(msg))
                user32.DispatchMessageW(ctypes.byref(msg))

        threading.Thread(target=loop, daemon=True).start()

    def stop(self):
        for h in self.hooks:
            user32.UnhookWinEvent(h)
        self.hooks.clear()


# ---------------- 采集 ----------------
class Collector:
    def __init__(self, out_dir):
        self.out = out_dir
        self.cam = dxcam.create(output_idx=0, output_color="RGB")
        self.frames = 0
        self.events = []
        self.frames_meta = []
        self.t0 = None
        self.running = False
        self.prev_small = None
        self.prev_top = None
        self.prev_top_s = None
        self.event_seq = 0
        self.last_event_t = -1.0
        self.gaps = []
        self.static = 0

    def run(self, stop_evt):
        cam = self.cam
        self.t0 = time.perf_counter()
        self.running = True
        prev_full = None
        last_t = None
        while not stop_evt.is_set():
            f = cam.grab()
            if f is None:
                continue
            t = time.perf_counter() - self.t0
            self.frames += 1
            fi = self.frames
            if last_t is not None:
                self.gaps.append(t - last_t)
            last_t = t
            small = f[::8, ::8]
            top_s = f[0:240:4, ::4]
            if self.prev_top_s is None:
                self.prev_small = small.copy()
                self.prev_top_s = top_s.copy()
                prev_full = f[0:240].copy()
                continue
            changed_top = (top_s != self.prev_top_s).any(axis=2)
            if changed_top.size and not changed_top.any():
                self.static += 1
            row_cnt = changed_top.sum(axis=1)
            wide = np.where(row_cnt >= int(top_s.shape[1] * 0.25))[0]
            changed_all = (small != self.prev_small).any(axis=2)
            all_cnt = int(changed_all.sum())
            if all_cnt:
                ys, xs = np.where(changed_all)
                all_bbox = (int(ys.min()) * 8, int(ys.max()) * 8, int(xs.min()) * 8, int(xs.max()) * 8)
            else:
                all_bbox = None
            if wide.size:
                self.on_event(f, prev_full, t, fi, wide, row_cnt, all_cnt, all_bbox)
            self.prev_small = small.copy()
            self.prev_top_s = top_s.copy()
            prev_full = f[0:240].copy()

    def on_event(self, frame, prev_full, t, fi, wide, row_cnt, all_cnt, all_bbox):
        top = frame[0:240]
        diff = np.abs(top.astype(np.int16) - prev_full.astype(np.int16)).max(axis=2)
        mask = diff > 6
        ys, xs = np.where(mask)
        if ys.size == 0:
            return
        r0, r1 = int(ys.min()), int(ys.max())
        c0, c1 = int(xs.min()), int(xs.max())
        rows = np.where(mask.sum(axis=1) > 0)[0]
        # 每行变化像素占比（只看整行）
        row_frac = (mask.sum(axis=1) / mask.shape[1])
        wide_rows = np.where(row_frac > 0.5)[0]
        band = None
        if wide_rows.size:
            band = dict(row0=int(wide_rows.min()), row1=int(wide_rows.max()),
                        height=int(wide_rows.max() - wide_rows.min() + 1),
                        coverage=float(row_frac[wide_rows].mean()))
        same = (t - self.last_event_t) < 0.12
        self.last_event_t = t
        self.event_seq += 1
        seq = self.event_seq
        meta = dict(seq=seq, t=round(t, 4), frame=fi, merged=same,
                    coarse_wide_rows=[int(x) * 4 for x in wide],
                    band=band, diff_bbox=dict(row0=r0, row1=r1, col0=c0, col1=c1),
                    changed_px=int(mask.sum()), changed_rows=int(rows.size),
                    all_changed_px=all_cnt, all_bbox=all_bbox,
                    ctx=ctx_snapshot(),
                    mean_rgb_before=[round(float(v), 1) for v in top[r0:r1 + 1].reshape(-1, 3).mean(axis=0)],
                    mean_rgb_after=[round(float(v), 1) for v in frame[r0:r1 + 1].reshape(-1, 3).mean(axis=0)],
                    row_frac_max=float(row_frac.max()))
        self.events.append(meta)
        if not same or wide_rows.size >= 3:
            pad0 = max(0, r0 - 24)
            pad1 = min(240, r1 + 24)
            Image.fromarray(frame[pad0:pad1]).save(
                os.path.join(self.out, f"band-{seq:03d}-f{fi}.png"))
            Image.fromarray(prev_full[pad0:pad1]).save(
                os.path.join(self.out, f"band-{seq:03d}-f{fi-1}.png"))
            Image.fromarray(frame[::4, ::4]).save(
                os.path.join(self.out, f"context-{seq:03d}.png"))

    def close(self):
        try:
            self.cam.stop()
        except Exception:
            pass


def main():
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 40
    mode = sys.argv[2] if len(sys.argv) > 2 and not sys.argv[2].startswith("--") else "alternate"
    keep_state = "--keep-state" in sys.argv
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out = os.path.join(OUT_ROOT, f"run-{stamp}")
    os.makedirs(out, exist_ok=True)

    kernel32.SetThreadExecutionState(0x80000003)  # ES_CONTINUOUS|SYSTEM_REQUIRED|DISPLAY_REQUIRED
    coll = Collector(out)
    stop_evt = threading.Event()
    th = threading.Thread(target=coll.run, args=(stop_evt,), daemon=True)

    clicks = []
    hits = {}
    winlog = WinEventLog() if "--wevents" in sys.argv else None
    try:
        # 先把桌面显示出来（最小化所有窗口），否则命中测试落在被遮挡的 IDE 窗口上。
        import subprocess
        subprocess.run(["powershell", "-NoProfile", "-Command",
                        "(New-Object -ComObject Shell.Application).MinimizeAll()"], check=False)
        time.sleep(0.9)
        move_to(*PET_CENTER)
        time.sleep(0.2)
        hits["pet"] = window_at(*PET_CENTER)
        hits["desktop"] = {}
        for p in DESKTOP_POINTS:
            hits["desktop"][str(p)] = window_at(*p)
        print("pet hit:", hits["pet"], flush=True)
        for p, h in hits["desktop"].items():
            print("desktop hit:", p, h, flush=True)
        bad = [p for p, h in hits["desktop"].items() if not h or "桌面整理层" not in h["title"]]
        if bad:
            print("WARN: 以下桌面点未命中整理层:", bad, flush=True)
        th.start()
        if winlog is not None:
            winlog.start()
        time.sleep(0.6)  # 预热采集
        gaps1 = [0.16, 0.30, 0.55, 1.1]
        gaps2 = [0.22, 0.45, 0.9, 1.6]
        if mode == "alternate":
            for i in range(rounds):
                g1 = gaps1[i % len(gaps1)]
                g2 = gaps2[(i * 3) % len(gaps2)]
                px, py = DESKTOP_POINTS[i % len(DESKTOP_POINTS)]
                # 偶尔在宠物边缘点击，偶尔连点两下宠物
                petx = PET_CENTER[0] + (12 if i % 3 == 2 else 0)
                pety = PET_CENTER[1] + (8 if i % 4 == 1 else 0)
                clicks.append(dict(round=i, kind="pet", **click(petx, pety)))
                time.sleep(g1)
                if i % 5 == 4:
                    clicks.append(dict(round=i, kind="pet2", **click(*PET_CENTER)))
                    time.sleep(0.12)
                clicks.append(dict(round=i, kind="desktop", **click(px, py)))
                time.sleep(g2)
                if i % 7 == 6:
                    clicks.append(dict(round=i, kind="desktop2", **click(px + 30, py + 20)))
                    time.sleep(0.2)
                if i % 10 == 9:
                    print(f"round {i + 1}/{rounds} frames={coll.frames} events={len(coll.events)}", flush=True)
        elif mode == "bubble-cycle":
            # 让气泡自然超时隐藏，再点宠物重新弹出；隐藏期间再点一次桌面。
            for i in range(rounds):
                px, py = DESKTOP_POINTS[i % len(DESKTOP_POINTS)]
                clicks.append(dict(round=i, kind="pet", **click(*PET_CENTER)))
                time.sleep(1.0)
                clicks.append(dict(round=i, kind="desktop-visible", **click(px, py)))
                time.sleep(3.9)  # 气泡 4s 超时隐藏
                clicks.append(dict(round=i, kind="desktop-hidden", **click(px + 40, py + 30)))
                time.sleep(0.9)
                print(f"cycle {i + 1}/{rounds} frames={coll.frames} events={len(coll.events)}", flush=True)
        elif mode == "bubble-visible":
            # 对照组：气泡一直可见时反复点桌面。
            for i in range(rounds):
                px, py = DESKTOP_POINTS[i % len(DESKTOP_POINTS)]
                clicks.append(dict(round=i, kind="pet", **click(*PET_CENTER)))
                time.sleep(1.0)
                clicks.append(dict(round=i, kind="desktop-visible", **click(px, py)))
                time.sleep(1.2)
                print(f"cycle {i + 1}/{rounds} frames={coll.frames} events={len(coll.events)}", flush=True)
        elif mode == "bubble-only":
            # 只让气泡显隐，不点桌面。
            for i in range(rounds):
                clicks.append(dict(round=i, kind="pet", **click(*PET_CENTER)))
                time.sleep(5.0)
                print(f"cycle {i + 1}/{rounds} frames={coll.frames} events={len(coll.events)}", flush=True)
        elif mode == "desktop-only":
            # 只点桌面，不点宠物。
            for i in range(rounds):
                px, py = DESKTOP_POINTS[i % len(DESKTOP_POINTS)]
                clicks.append(dict(round=i, kind="desktop", **click(px, py)))
                time.sleep(0.8)
                print(f"cycle {i + 1}/{rounds} frames={coll.frames} events={len(coll.events)}", flush=True)
        else:
            raise SystemExit(f"unknown mode {mode}")
    finally:
        stop_evt.set()
        th.join(timeout=3)
        coll.close()
        if winlog is not None:
            time.sleep(0.1)
            winlog.stop()
        kernel32.SetThreadExecutionState(0x80000000)  # ES_CONTINUOUS
        if not keep_state:
            import subprocess
            subprocess.run(["powershell", "-NoProfile", "-Command",
                            "(New-Object -ComObject Shell.Application).UndoMinimizeAll()"], check=False)

    gaps = sorted(coll.gaps)
    stats = dict(frames=coll.frames, static=coll.static,
                 gap_p50=round(gaps[len(gaps) // 2] * 1000, 2) if gaps else None,
                 gap_p95=round(gaps[int(len(gaps) * 0.95)] * 1000, 2) if gaps else None,
                 gap_max=round(gaps[-1] * 1000, 2) if gaps else None,
                 duration=round(coll.gaps and sum(coll.gaps), 2))
    print("capture stats:", stats, flush=True)

    # 关联：每个事件找到最近的点击
    for ev in coll.events:
        te = ev["t"] + coll.t0
        best = None
        for c in clicks:
            for key in ("t_down", "t_up"):
                dt = te - c[key]
                if dt >= -0.02 and (best is None or dt < best[0]):
                    best = (dt, c["kind"], c["round"], key)
        ev["nearest_click"] = None if best is None else dict(delay=round(best[0], 4), kind=best[1],
                                                             round=best[2], edge=best[3])
    out_json = dict(frames=coll.frames, rounds=rounds, stats=stats, hits=hits,
                    events=coll.events, clicks=clicks)
    if winlog is not None:
        with winlog.lock:
            recs = winlog.records
        out_json["win_events"] = [
            dict(t=round(r["t"] - coll.t0, 4), name=r["name"], cls=r["cls"],
                 label=r["label"], hwnd=r["hwnd"], rect=r["rect"]) for r in recs
        ]
    with open(os.path.join(out, "events.json"), "w", encoding="utf-8") as fh:
        json.dump(out_json, fh, ensure_ascii=False, indent=1, default=str)

    print(f"frames={coll.frames} events={len(coll.events)} out={out}", flush=True)
    for ev in coll.events:
        print(json.dumps({k: ev[k] for k in ("seq", "t", "band", "diff_bbox", "nearest_click",
                                             "changed_px", "row_frac_max", "merged")},
                         ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
