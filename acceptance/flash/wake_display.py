"""唤醒显示器：声明 DISPLAY_REQUIRED，并注入少量鼠标移动，然后测试 DXGI 是否恢复出帧。"""
import ctypes
import time

k = ctypes.WinDLL("kernel32")
u = ctypes.WinDLL("user32")
k.SetThreadExecutionState(0x80000003)  # continuous | system required | display required
for i in range(6):
    u.SetCursorPos(100 + i * 20, 100 + i * 10)
    time.sleep(0.2)
time.sleep(2.0)

import dxcam
cam = dxcam.create(output_idx=0, output_color="RGB")
t0 = time.perf_counter()
n = 0
while time.perf_counter() - t0 < 6.0:
    f = cam.grab()
    if f is not None:
        n += 1
print("frames in 6s:", n)
k.SetThreadExecutionState(0x80000000)
