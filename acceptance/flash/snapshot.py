"""抓一帧桌面截图，用于确认可点击的空白区域。"""
import sys
import dxcam
from PIL import Image

cam = dxcam.create(output_idx=0, output_color="RGB")
frame = None
for _ in range(60):
    frame = cam.grab()
    if frame is not None:
        break
if frame is None:
    print("no frame")
    sys.exit(1)
Image.fromarray(frame).save(sys.argv[1] if len(sys.argv) > 1 else "snapshot.png")
print("saved", frame.shape)
