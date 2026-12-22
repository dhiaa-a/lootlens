"""Small always-on-top options window (Ctrl+Alt+O). Changes apply live."""
from __future__ import annotations

from PySide6.QtCore import Qt
from PySide6.QtWidgets import (QCheckBox, QComboBox, QDoubleSpinBox, QFormLayout, QHBoxLayout, QLabel,
                               QPushButton, QSpinBox, QVBoxLayout, QWidget)

from .config import UNITS, Config

STYLE = """
QWidget { background: #14110e; color: #e8e4da; font: 10pt 'Segoe UI'; }
QLabel#title { color: #f2b84b; font: bold 13pt 'Segoe UI'; }
QLabel#hint { color: #8a857c; font: 8pt 'Segoe UI'; }
QComboBox, QDoubleSpinBox { background: #221d18; border: 1px solid #4a3f33; border-radius: 4px; padding: 3px 6px; }
QComboBox:hover, QDoubleSpinBox:hover { border-color: #f2b84b; }
QPushButton { background: #2a231c; border: 1px solid #f2b84b; border-radius: 4px; padding: 5px 14px; color: #f2b84b; }
QPushButton:hover { background: #3a2f22; }
QCheckBox::indicator { width: 14px; height: 14px; }
"""
UNIT_LABELS = {"exalted": "Exalted Orbs", "chaos": "Chaos Orbs", "divine": "Divine Orbs"}
THRESH_UNITS = [("ex", "Exalted"), ("c", "Chaos"), ("div", "Divine")]


class OptionsWindow(QWidget):
    def __init__(self, cfg: Config, on_change) -> None:
        super().__init__(None)
        self.cfg, self.on_change = cfg, on_change
        self.setWindowTitle("LootLens options")
        self.setWindowFlags(Qt.Window | Qt.WindowStaysOnTopHint | Qt.WindowCloseButtonHint)
        self.setStyleSheet(STYLE)
        self.setMinimumWidth(380)

        title = QLabel("LootLens options")
        title.setObjectName("title")
        hint = QLabel("In game: Ctrl+Alt+U currency · M minimum value · [ and ] badge motion lead.")
        hint.setObjectName("hint")
        hint.setWordWrap(True)

        self.unit = QComboBox()
        for u in UNITS:
            self.unit.addItem(UNIT_LABELS[u], u)

        self.min_val = QDoubleSpinBox()
        self.min_val.setRange(0, 100000)
        self.min_val.setDecimals(2)
        self.min_val.setSpecialValueText("show everything")
        self.min_unit = QComboBox()
        for k, label in THRESH_UNITS:
            self.min_unit.addItem(label, k)
        min_row = QHBoxLayout()
        min_row.addWidget(self.min_val, 2)
        min_row.addWidget(self.min_unit, 1)

        self.highlight = QDoubleSpinBox()
        self.highlight.setRange(0, 1_000_000)
        self.highlight.setSuffix(" ex")
        self.alert = QDoubleSpinBox()
        self.alert.setRange(0, 1_000_000)
        self.alert.setSuffix(" ex")
        self.alert_on = QCheckBox("beep")
        alert_row = QHBoxLayout()
        alert_row.addWidget(self.alert, 2)
        alert_row.addWidget(self.alert_on, 1)
        self.hover = QCheckBox("Price items I hover in inventory/stash")
        self.lead = QSpinBox()
        self.lead.setRange(-40, 60)
        self.lead.setSuffix(" ms")
        self.lead.setToolTip("How far ahead of the label a badge is drawn while you move.\n"
                             "Lower it if badges run ahead of items, raise it if they trail.")

        form = QFormLayout()
        form.setLabelAlignment(Qt.AlignRight)
        form.addRow("Show prices in", self.unit)
        form.addRow("Only show items worth", min_row)
        form.addRow("Gold border from", self.highlight)
        form.addRow("Sound alert from", alert_row)
        form.addRow("", self.hover)
        form.addRow("Badge motion lead", self.lead)

        close = QPushButton("Done")
        close.clicked.connect(self.close)
        btns = QHBoxLayout()
        btns.addStretch(1)
        btns.addWidget(close)

        lay = QVBoxLayout(self)
        lay.addWidget(title)
        lay.addWidget(hint)
        lay.addSpacing(6)
        lay.addLayout(form)
        lay.addLayout(btns)

        self.load()
        for w in (self.unit, self.min_unit):
            w.currentIndexChanged.connect(self._apply)
        self.lead.valueChanged.connect(self._apply)
        for w in (self.min_val, self.highlight, self.alert):
            w.valueChanged.connect(self._apply)
        for w in (self.alert_on, self.hover):
            w.toggled.connect(self._apply)

    def load(self) -> None:
        """Refresh widgets from the config (hotkeys may have changed it)."""
        self._loading = True
        c = self.cfg
        self.unit.setCurrentIndex(max(0, self.unit.findData(c.display_unit)))
        self.min_val.setValue(c.min_show_value)
        self.min_unit.setCurrentIndex(max(0, self.min_unit.findData(c.min_show_unit)))
        self.highlight.setValue(c.highlight_ex)
        self.alert.setValue(c.alert_ex)
        self.alert_on.setChecked(c.alert_sound)
        self.hover.setChecked(c.show_hover_badges)
        self.lead.setValue(int(round(c.lead_ms)))
        self._loading = False

    def _apply(self, *_):
        if self._loading:
            return
        c = self.cfg
        c.display_unit = self.unit.currentData()
        c.min_show_value = float(self.min_val.value())
        c.min_show_unit = self.min_unit.currentData()
        c.highlight_ex = float(self.highlight.value())
        c.alert_ex = float(self.alert.value())
        c.alert_sound = self.alert_on.isChecked()
        c.show_hover_badges = self.hover.isChecked()
        c.lead_ms = float(self.lead.value())
        c.save()
        self.on_change()

    def open(self) -> None:
        self.load()
        self.show()
        self.raise_()
        self.activateWindow()
