"""Run only the fake PoE2 window (no overlay), so another implementation can be tested against it.

    python tools/demo_window.py [seconds]
"""
import os
import sys
from pathlib import Path

os.environ.setdefault("QT_ENABLE_HIGHDPI_SCALING", "0")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from PySide6.QtCore import QTimer
from PySide6.QtWidgets import QApplication

from lootlens.demo import DemoWindow
from PySide6.QtGui import QPixmap, QPainter

app = QApplication([])
if len(sys.argv) > 2:  # show a real screenshot instead of the synthetic scene
    class ImageWindow(DemoWindow):
        def __init__(self, path):
            super().__init__()
            self.img = QPixmap(path)
        def paintEvent(self, _):
            p = QPainter(self)
            p.drawPixmap(self.rect(), self.img)
            p.end()
    w = ImageWindow(sys.argv[2])
else:
    w = DemoWindow()
screens = app.screens()
target = next((s for s in screens if s != app.primaryScreen()), app.primaryScreen())
g = target.geometry()
w.move(g.x() + 40, g.y() + 40)
w.resize(min(1600, g.width() - 80), min(900, g.height() - 120))
w.show()
QTimer.singleShot(int(float(sys.argv[1]) * 1000) if len(sys.argv) > 1 else 60000, app.quit)
app.exec()
