"""Small building blocks of the window."""
import time

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gtk, Pango  # noqa: E402

V, H = Gtk.Orientation.VERTICAL, Gtk.Orientation.HORIZONTAL
CENTER, START = Gtk.Align.CENTER, Gtk.Align.START


def size(n):
    for unit in ("B", "KB", "MB", "GB"):
        if n < 1000 or unit == "GB":
            return f"{n:.0f} {unit}" if unit in ("B", "KB") else f"{n:.1f} {unit}"
        n /= 1000


def ago(t):
    d = max(0, time.time() - t)
    return "just now" if d < 60 else f"{d // 60:.0f} min ago" if d < 3600 else f"{d // 3600:.0f} h ago" if d < 86400 else f"{d // 86400:.0f} days ago"


def text(s, *css, wrap=False, **kw):
    label = Gtk.Label(label=s, xalign=0, css_classes=list(css), **kw)
    if wrap:
        label.set_wrap(True)
    else:
        label.set_ellipsize(Pango.EllipsizeMode.MIDDLE)
    return label


def box(way, *kids, gap=0, css=(), **kw):
    b = Gtk.Box(orientation=way, spacing=gap, css_classes=list(css), **kw)
    for k in kids:
        b.append(k)
    return b


def button(label, do, css="chip", **kw):
    b = Gtk.Button(label=label, css_classes=[css], valign=CENTER, **kw)
    b.connect("clicked", lambda *_: do())
    return b
