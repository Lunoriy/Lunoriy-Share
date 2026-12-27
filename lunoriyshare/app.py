"""Lunoriy Share: the window. The daemon (core/) does the work and is asked through its socket."""
import json
import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path

import gi

for _n, _v in (("Gtk", "4.0"), ("Adw", "1"), ("Gdk", "4.0")):
    gi.require_version(_n, _v)
from gi.repository import Adw, Gdk, Gio, GLib, Gtk, Pango  # noqa: E402

ID = "io.github.lunoriy.Share"
HOME = Path(os.environ.get("LUNORIY_SHARE_HOME") or Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "lunoriy-share")
V, H = Gtk.Orientation.VERTICAL, Gtk.Orientation.HORIZONTAL
CENTER, START = Gtk.Align.CENTER, Gtk.Align.START


def ask(cmd, arg=""):
    """One question to the daemon. Blocks, so never call it from the main thread."""
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(60)
        s.connect(str(HOME / "socket"))
        s.sendall(json.dumps({"cmd": cmd, "arg": arg}).encode() + b"\n")
        with s.makefile() as f:
            return json.loads(f.readline())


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


def copy_in(path, folder):
    """Copies out of sight first, so the other side never sees half a file. Existing names are kept."""
    src, hidden = Path(path), Path(folder) / ".lunoriy-share" / f"in-{uuid.uuid4().hex}"
    hidden.parent.mkdir(parents=True, exist_ok=True)
    try:
        if src.is_dir():
            shutil.copytree(src, hidden, symlinks=True)
        else:
            shutil.copy2(src, hidden)
        n, target = 1, Path(folder) / src.name
        while target.exists():
            n += 1
            target = Path(folder) / (f"{src.name} {n}" if src.is_dir() else f"{src.stem} {n}{src.suffix}")
        hidden.rename(target)
    finally:
        if hidden.is_dir():
            shutil.rmtree(hidden, ignore_errors=True)
        else:
            hidden.unlink(missing_ok=True)


class App(Adw.Application):
    def __init__(self):
        super().__init__(application_id=ID)
        self.window, self.state, self.connecting, self.shape = None, None, False, None

    def do_activate(self):
        if self.window:
            return self.window.present()
        Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.FORCE_DARK)
        css = Gtk.CssProvider()
        css.load_from_path(str(Path(__file__).with_name("style.css")))
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1)
        self.build()
        self.window.present()
        threading.Thread(target=self.listen, daemon=True).start()

    # ---- daemon
    def listen(self):
        started = False
        while True:
            try:
                with socket.socket(socket.AF_UNIX) as s:
                    s.connect(str(HOME / "socket"))
                    s.sendall(b'{"cmd": "watch"}\n')
                    for line in s.makefile():
                        GLib.idle_add(self.show, json.loads(line))
            except (OSError, ValueError):
                pass
            GLib.idle_add(self.show, None)
            if not started and "LUNORIY_SHARE_HOME" not in os.environ:
                started = True
                subprocess.run(["systemctl", "--user", "start", "lunoriy-share"], check=False)
            time.sleep(1)

    def later(self, work, done):
        """work() in a thread, then done(answer) here. Problems become a message."""
        def run():
            try:
                r = work() or {}
            except Exception as e:
                r = {"error": str(e)}
            GLib.idle_add(lambda: (self.toast(r["error"]) if r.get("error") else None, done(r))[0] and False)
        threading.Thread(target=run, daemon=True).start()

    def toast(self, s):
        self.toasts.add_toast(Adw.Toast(title=GLib.markup_escape_text(s), timeout=5))

    # ---- window
    def build(self):
        self.head = box(H, gap=8)
        top = Gtk.CenterBox(css_classes=["headbar"], start_widget=text("Lunoriy Share", "apptitle"), end_widget=box(H, self.head, Gtk.WindowControls(side=Gtk.PackType.END, valign=CENTER), gap=10))
        self.note = text("Starting …", "dim", wrap=True, margin_start=28, margin_end=28)
        self.join = self.make_join()
        self.people = box(V, gap=8)
        self.moves = box(V, gap=8)
        self.past = box(V, css=["glass"])
        self.past_title = text("Lately", "section")
        self.folder = text("", "dim", "small")
        self.drop = box(V, text("Drop files here", "title", halign=CENTER), text("They appear on the other computer right away.", "dim", halign=CENTER),
                        box(H, button("Choose files", self.choose, "go"), button("Open folder", self.open), gap=10, halign=CENTER, margin_top=12), self.folder, gap=5, css=["glass", "drop"])
        self.folder.set_halign(CENTER)
        self.folder.set_margin_top(8)
        self.main = box(V, self.drop, self.moves, self.people, self.past_title, self.past, gap=12)
        page = box(V, self.join, self.main, gap=16, css=["page"])
        scroll = Gtk.ScrolledWindow(child=Adw.Clamp(child=page, maximum_size=760), vexpand=True, hscrollbar_policy=Gtk.PolicyType.NEVER)
        self.toasts = Adw.ToastOverlay(child=box(V, Gtk.WindowHandle(child=top), self.note, scroll))
        self.window = Adw.ApplicationWindow(application=self, title="Lunoriy Share", default_width=680, default_height=720, content=self.toasts, width_request=420, height_request=420)
        self.window.add_css_class("share")
        source = Gio.SettingsSchemaSource.get_default()
        shell = source and source.lookup("org.gnome.shell", True)
        if not (shell and any(x.startswith(("glas@", "liquid-glass@")) for x in Gio.Settings.new("org.gnome.shell").get_strv("enabled-extensions"))):
            self.window.add_css_class("solid")   # nothing blurs behind the window
        target = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY)
        target.connect("enter", lambda *_: (self.main.add_css_class("over"), Gdk.DragAction.COPY)[1])
        target.connect("leave", lambda *_: self.main.remove_css_class("over"))
        target.connect("drop", self.dropped)
        self.window.add_controller(target)
        for keys, do in (("<Ctrl>w", self.window.close), ("<Ctrl>q", self.quit), ("<Ctrl>o", self.choose)):
            a = Gio.SimpleAction.new(keys[-1], None)
            a.connect("activate", lambda *_, do=do: do())
            self.add_action(a)
            self.set_accels_for_action(f"app.{keys[-1]}", [keys])
        self.join.set_visible(False)
        self.main.set_visible(False)

    def make_join(self):
        self.entry = Gtk.Entry(placeholder_text="share-…", hexpand=True)
        self.entry.connect("activate", lambda *_: self.connect_to())
        self.connect_button = button("Connect", self.connect_to, "go")
        self.copy_button = button("Copy my code", self.copy_code, "go", halign=START)
        mine = box(V, text("You invite", "name"), text("Send your code to the other person. It works for one person and 24 hours. Whoever has it can connect, so send it privately.", "dim", "small", wrap=True), self.copy_button, gap=8, css=["glass", "panel"])
        theirs = box(V, text("You were invited", "name"), text("Paste the code of the other person.", "dim", "small", wrap=True), box(H, self.entry, self.connect_button, gap=8), gap=8, css=["glass", "panel"])
        return box(V, text("Connect two computers", "title"), text("One of you copies a code, the other one pastes it. That is needed only once.", "dim", wrap=True), mine, theirs, gap=10)

    # ---- what the daemon says
    def show(self, st):
        self.state = st
        self.drop.set_sensitive(bool(st))
        if not st:
            self.note.set_visible(True)
            self.note.set_label("The background service is not running. Trying to start it …")
            return False
        problem = st["problem"] or (None if st["online"] else "No internet connection")
        self.note.set_visible(bool(problem))
        self.note.set_label(problem or "")
        self.folder.set_label(st["folder"].replace(str(Path.home()), "~", 1) + f"  ·  {st['files']} files, {size(st['bytes'])}")
        self.join.set_visible(not st["peers"] or self.connecting)
        self.main.set_visible(bool(st["peers"]))
        shape = (bool(st["peers"]), self.connecting)
        if shape != self.shape:
            self.shape = shape
            self.fill(self.head, [button("Done" if self.connecting else "Connect another", self.toggle_join)] * bool(st["peers"]) + [button("Settings", self.settings)])
        self.once("people", self.people, [(p["id"], p["name"], p["online"], p["direct"]) for p in st["peers"]], self.person)
        self.once("moves", self.moves, [tuple(m[k] for k in ("path", "peer", "size", "done", "incoming")) for m in st["moves"][:6]], self.moving)
        self.once("past", self.past, [(p["path"], p["peer"], p["size"], p["incoming"], ago(p["when"])) for p in st["past"][:12]], self.passed)
        for w in (self.past_title, self.past):
            w.set_visible(bool(st["past"]))
        return False

    def fill(self, where, kids):
        while k := where.get_first_child():
            where.remove(k)
        for k in kids:
            where.append(k)

    def once(self, key, where, data, make):
        """Builds a list again only when something in it changed."""
        if getattr(self, "seen_" + key, None) != data:
            setattr(self, "seen_" + key, data)
            self.fill(where, [make(*d) for d in data])

    def person(self, id_, name, online, direct):
        spot = Gtk.Box(css_classes=["spot"] + ["on"] * online, valign=CENTER)
        how = ("Connected directly" if direct else "Connected through a relay: encrypted, but slow") if online else "Offline, files follow as soon as both are on"
        return box(H, spot, box(V, text(name, "name"), text(how, "dim", "small"), hexpand=True), button("Remove", lambda: self.remove(id_, name)), gap=14, css=["glass", "panel"])

    def moving(self, path, peer, total, done, incoming):
        bar = Gtk.ProgressBar(fraction=min(1, done / total) if total else 1)
        return box(V, box(H, text(path, "name", hexpand=True), text(f"{size(done)} of {size(total)}", "dim", "small", "num"), gap=10), text(("from " if incoming else "to ") + peer, "dim", "small"), bar, gap=5, css=["glass", "panel"])

    def passed(self, path, peer, total, incoming, when):
        return box(H, box(V, text(path), text(("from " if incoming else "to ") + peer, "dim", "small"), hexpand=True), text(f"{size(total)}  ·  {when}", "dim", "small", "num"), gap=12, css=["fact"])

    # ---- what the person does
    def toggle_join(self):
        self.connecting = not self.connecting
        self.show(self.state)

    def copy_code(self):
        def done(r):
            if r.get("code"):
                self.window.get_clipboard().set(r["code"])
                self.toast("Code copied. Send it to the other person.")
        self.later(lambda: ask("invite"), done)

    def connect_to(self):
        code = self.entry.get_text().strip()
        if not code:
            return
        self.connect_button.set_sensitive(False)
        self.connect_button.set_label("Connecting …")

        def done(r):
            self.connect_button.set_sensitive(True)
            self.connect_button.set_label("Connect")
            if r.get("name"):
                self.entry.set_text("")
                self.connecting = False
                self.toast(f"Connected with {r['name']}")
                if self.state:
                    self.show(self.state)
        self.later(lambda: ask("join", code), done)

    def add(self, paths):
        if not self.state or not paths:
            return
        folder = self.state["folder"]
        self.later(lambda: [copy_in(p, folder) for p in paths] and None, lambda _r: None)

    def dropped(self, _t, files, _x, _y):
        self.main.remove_css_class("over")
        paths = [f.get_path() for f in files.get_files() if f.get_path()]
        self.add(paths)
        return bool(paths)

    def choose(self):
        def done(d, r):
            try:
                self.add([f.get_path() for f in d.open_multiple_finish(r) if f.get_path()])
            except GLib.Error:
                pass   # closed without choosing
        Gtk.FileDialog(title="Choose files").open_multiple(self.window, None, done)

    def open(self):
        Gtk.FileLauncher(file=Gio.File.new_for_path(self.state["folder"])).launch(self.window, None, lambda d, r: None)

    def remove(self, id_, name):
        d = Adw.AlertDialog(heading=f"Remove {name}?", body="Files are no longer exchanged. Everything that is already in your folders stays there.")
        d.add_response("no", "Cancel")
        d.add_response("yes", "Remove")
        d.set_response_appearance("yes", Adw.ResponseAppearance.DESTRUCTIVE)
        d.connect("response", lambda _d, r: r == "yes" and self.later(lambda: ask("remove", id_), lambda _r: None))
        d.present(self.window)

    def settings(self):
        if not self.state:
            return
        name = Gtk.Entry(text=self.state["name"], hexpand=True)
        d = Adw.AlertDialog(heading="Settings", body="Your name, as others see it, and the shared folder.")

        def pick():
            def done(fd, r):
                try:
                    path = fd.select_folder_finish(r).get_path()
                except GLib.Error:
                    return
                d.force_close()
                self.later(lambda: ask("folder", path), lambda r: r.get("error") or self.toast("The folder was changed"))
            Gtk.FileDialog(title="Choose the shared folder").select_folder(self.window, None, done)
        d.set_extra_child(box(V, name, button("Choose another folder", pick), gap=12))
        d.add_response("no", "Cancel")
        d.add_response("yes", "Save")
        d.set_response_appearance("yes", Adw.ResponseAppearance.SUGGESTED)
        d.connect("response", lambda _d, r: r == "yes" and self.later(lambda: ask("name", name.get_text()), lambda _r: None))
        d.present(self.window)


def main():
    GLib.set_prgname(ID)
    GLib.set_application_name("Lunoriy Share")
    sys.exit(App().run(sys.argv))
