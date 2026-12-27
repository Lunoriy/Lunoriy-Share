"""The file manager for the shared folder."""
import shutil
import time
import uuid
from pathlib import Path

import gi

for _n, _v in (("Gtk", "4.0"), ("Adw", "1"), ("Gdk", "4.0")):
    gi.require_version(_n, _v)
from gi.repository import Adw, Gdk, Gio, GLib, GObject, Graphene, Gtk  # noqa: E402

from .parts import CENTER, H, V, box, button, size, text  # noqa: E402

HIDDEN = ".lunoriy-share"
SKIPPED = (".part", ".crdownload", ".tmp", "~")   # what the core does not share


def free(folder, name, is_dir):
    """A name that is not taken yet: "a.txt", "a 2.txt" ..."""
    p, n = Path(folder) / name, 1
    while p.exists() or p.is_symlink():
        n += 1
        p = Path(folder) / (f"{name} {n}" if is_dir else f"{Path(name).stem} {n}{Path(name).suffix}")
    return p


def copy_in(path, folder, root):
    """Copies out of sight first, so the other side never sees half a file. Existing names are kept."""
    src, hidden = Path(path), Path(root) / HIDDEN / f"in-{uuid.uuid4().hex}"
    if src.is_dir() and Path(root).resolve().is_relative_to(src.resolve()):
        raise ValueError("This folder contains the shared folder itself.")
    hidden.parent.mkdir(parents=True, exist_ok=True)
    try:
        if src.is_dir():
            shutil.copytree(src, hidden, symlinks=True)
        else:
            shutil.copy2(src, hidden)
        hidden.rename(free(folder, src.name, src.is_dir()))
    finally:
        if hidden.is_dir():
            shutil.rmtree(hidden, ignore_errors=True)
        else:
            hidden.unlink(missing_ok=True)


def move_to(path, folder):
    """Moves inside the shared folder."""
    src, folder = Path(path), Path(folder)
    if src.parent == folder or src == folder:
        return
    if folder.is_relative_to(src):
        raise ValueError("A folder cannot be moved into itself.")
    src.rename(free(folder, src.name, src.is_dir()))


def bad_name(name):
    if not name or name in (".", "..") or "/" in name:
        return "This name is not possible."
    if name.startswith(".") or name.endswith(SKIPPED):
        return "Files with such a name are not shared."
    return "This name is too long." if len(name.encode()) > 255 else None


class Item(GObject.Object):
    def __init__(self, path, is_dir, bytes_, when):
        super().__init__()
        self.path, self.is_dir, self.bytes, self.when = path, is_dir, bytes_, when

    key = property(lambda s: (s.path, s.is_dir, s.bytes, s.when))


def read(folder):
    out = []
    for p in folder.iterdir():
        try:
            if p.name.startswith(".") or p.is_symlink():
                continue
            st = p.stat()
            out.append(Item(p, p.is_dir(), sum(1 for c in p.iterdir() if not c.name.startswith(".")) if p.is_dir() else st.st_size, st.st_mtime))
        except OSError:
            continue   # gone in between, or not readable
    return sorted(out, key=lambda i: (not i.is_dir, GLib.utf8_collate_key_for_filename(i.path.name.casefold(), -1)))


class Files(Gtk.Box):
    def __init__(self, app):
        super().__init__(orientation=V, vexpand=True)
        self.app, self.root, self.at, self.monitor, self.waiting, self.shown = app, None, None, None, 0, None
        self.crumbs = box(H, gap=2, hexpand=True)
        way = Gtk.ScrolledWindow(child=self.crumbs, vscrollbar_policy=Gtk.PolicyType.NEVER, hscrollbar_policy=Gtk.PolicyType.EXTERNAL, hexpand=True, valign=CENTER)
        self.up_button = Gtk.Button(icon_name="go-up-symbolic", css_classes=["round"], valign=CENTER, tooltip_text="Up (Backspace)")
        self.up_button.connect("clicked", lambda *_: self.up())
        self.append(box(H, self.up_button, way, button("New folder", self.new_folder), button("Add files", self.choose, "go"), gap=8, css=["pathbar"]))

        self.store = Gio.ListStore(item_type=Item)
        self.picked = Gtk.MultiSelection(model=self.store)
        make = Gtk.SignalListItemFactory()
        make.connect("setup", self.setup)
        make.connect("bind", self.bind)
        self.list = Gtk.ListView(model=self.picked, factory=make, css_classes=["files"], enable_rubberband=True)
        self.list.connect("activate", lambda _l, n: self.open(self.store.get_item(n)))
        self.scroll = Gtk.ScrolledWindow(child=self.list, vexpand=True, hscrollbar_policy=Gtk.PolicyType.NEVER)
        self.empty = box(V, text("Nothing here yet", "title", halign=CENTER), text("Drop files here. They appear on the other computer right away.", "dim", halign=CENTER), gap=5, valign=CENTER, halign=CENTER)
        self.empty.set_can_target(False)
        over = Gtk.Overlay(child=self.scroll, css_classes=["glass", "browser"], vexpand=True, overflow=Gtk.Overflow.HIDDEN)
        over.add_overlay(self.empty)
        self.append(over)
        self.over = over
        self.append(text("", "dim", "small", margin_start=34, margin_bottom=12))
        self.count = self.get_last_child()

        self.accept_drops(over, lambda: self.at, over)
        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", self.key)
        self.list.add_controller(keys)
        click = Gtk.GestureClick(button=3)
        click.connect("pressed", lambda _g, _n, x, y: self.menu(None, over, x, y))
        over.add_controller(click)

    # ---- where we are
    def set_root(self, root):
        root = Path(root)
        if root != self.root:
            self.root = root
            self.go(root)

    def go(self, folder):
        folder = Path(folder)
        if not folder.is_relative_to(self.root) or not folder.is_dir():
            folder = self.root
        self.at, self.shown = folder, None
        while k := self.crumbs.get_first_child():
            self.crumbs.remove(k)
        steps = [self.root] + [self.root.joinpath(*folder.relative_to(self.root).parts[:n + 1]) for n in range(len(folder.relative_to(self.root).parts))]
        for n, p in enumerate(steps):
            if n:
                self.crumbs.append(text("›", "dim"))
            b = button(p.name, lambda p=p: self.go(p), "crumb")
            self.accept_drops(b, lambda p=p: p, b)
            self.crumbs.append(b)
        self.up_button.set_sensitive(folder != self.root)
        if self.monitor:
            self.monitor.cancel()
        try:
            self.monitor = Gio.File.new_for_path(str(folder)).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, None)
            self.monitor.connect("changed", lambda *_: self.soon())
        except GLib.Error:
            self.monitor = None
        self.load()

    def up(self):
        if self.at and self.at != self.root:
            was = self.at
            self.go(self.at.parent)
            self.select(was.name)

    def soon(self):
        if not self.waiting:
            self.waiting = GLib.timeout_add(120, self.load)

    def load(self):
        if self.waiting:
            GLib.source_remove(self.waiting)
        self.waiting = 0
        try:
            items = read(self.at)
        except OSError:   # renamed or removed, by us or by the other one
            if self.at != self.root:
                self.go(next(p for p in (*self.at.parents, self.root) if p.is_dir() or p == self.root))
                return False
            items = []
        keys = [i.key for i in items]
        if keys != self.shown:
            kept = {i.path.name for i in self.chosen()} if self.shown is not None else set()
            self.shown = keys
            self.store.splice(0, self.store.get_n_items(), items)
            for n, i in enumerate(items):
                if i.path.name in kept:
                    self.picked.select_item(n, False)
            self.empty.set_visible(not items)
            dirs = sum(i.is_dir for i in items)
            some = [f"{dirs} folder" + "s" * (dirs != 1)] * bool(dirs) + [f"{len(items) - dirs} file" + "s" * (len(items) - dirs != 1) + f", {size(sum(i.bytes for i in items if not i.is_dir))}"] * (len(items) > dirs)
            self.count.set_label("  ·  ".join(some))
        return False

    def chosen(self):
        s = self.picked.get_selection()
        return [self.store.get_item(s.get_nth(n)) for n in range(s.get_size())]

    def select(self, name):
        for n in range(self.store.get_n_items()):
            if self.store.get_item(n).path.name == name:
                self.picked.select_item(n, True)
                self.list.scroll_to(n, Gtk.ListScrollFlags.FOCUS, None)

    # ---- rows
    def setup(self, _f, cell):
        icon, name, about, when = Gtk.Image(pixel_size=32), text("", hexpand=True), text("", "dim", "small", "num"), text("", "dim", "small", "num", width_chars=16)
        when.set_xalign(1)
        row = box(H, icon, name, about, when, gap=14, css=["file"])
        row.parts = icon, name, about, when
        row.cell = cell
        click = Gtk.GestureClick(button=3)
        click.connect("pressed", lambda g, _n, x, y: (g.set_state(Gtk.EventSequenceState.CLAIMED), self.menu(cell, row, x, y)))
        row.add_controller(click)
        drag = Gtk.DragSource(actions=Gdk.DragAction.COPY | Gdk.DragAction.MOVE)
        drag.connect("prepare", lambda *_: self.dragged(cell))
        row.add_controller(drag)
        self.accept_drops(row, lambda: cell.get_item().path if cell.get_item() and cell.get_item().is_dir else None, row)
        cell.set_child(row)

    def bind(self, _f, cell):
        i, (icon, name, about, when) = cell.get_item(), cell.get_child().parts
        if i.is_dir:
            icon.set_from_icon_name("folder")
        else:
            kind, _sure = Gio.content_type_guess(i.path.name, None)
            icon.set_from_gicon(Gio.content_type_get_icon(kind))
        name.set_label(i.path.name)
        about.set_label((f"{i.bytes} item" + "s" * (i.bytes != 1) if i.bytes else "empty") if i.is_dir else size(i.bytes))
        t = time.localtime(i.when)
        when.set_label(time.strftime("%H:%M" if time.localtime()[:3] == t[:3] else "%d %b %Y", t))

    def dragged(self, cell):
        if not self.picked.is_selected(cell.get_position()):
            self.picked.select_item(cell.get_position(), True)
        files = Gdk.FileList.new_from_list([Gio.File.new_for_path(str(i.path)) for i in self.chosen()])
        return Gdk.ContentProvider.new_for_value(files)

    def accept_drops(self, widget, where, glow):
        target = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY | Gdk.DragAction.MOVE)

        def enter(*_):
            if where() is None:
                return 0
            glow.add_css_class("over")
            return Gdk.DragAction.COPY
        target.connect("enter", enter)
        target.connect("motion", lambda *_: Gdk.DragAction.COPY if where() is not None else 0)
        target.connect("leave", lambda *_: glow.remove_css_class("over"))

        def drop(_t, files, _x, _y):
            glow.remove_css_class("over")
            paths, to = [f.get_path() for f in files.get_files() if f.get_path()], where()
            if to is None or not paths:
                return False
            self.take(paths, to)
            return True
        target.connect("drop", drop)
        widget.add_controller(target)

    # ---- doing things
    def take(self, paths, to=None):
        """From outside it is copied, from the shared folder it is moved."""
        to, root = to or self.at, self.root

        def work():
            for p in paths:
                if Path(p).is_relative_to(root):
                    move_to(p, to)
                else:
                    copy_in(p, to, root)
        self.app.later(work, lambda _r: self.load())

    def open(self, item):
        if item.is_dir:
            return self.go(item.path)

        def done(l, r):
            try:
                l.launch_finish(r)
            except GLib.Error as e:
                if not e.matches(Gtk.dialog_error_quark(), Gtk.DialogError.DISMISSED):
                    self.app.toast("No app opens this file")
        Gtk.FileLauncher(file=Gio.File.new_for_path(str(item.path))).launch(self.app.window, None, done)

    def choose(self):
        if not self.at:
            return

        def done(d, r):
            try:
                self.take([f.get_path() for f in d.open_multiple_finish(r) if f.get_path()])
            except GLib.Error:
                pass   # closed without choosing
        Gtk.FileDialog(title="Add files").open_multiple(self.app.window, None, done)

    def ask_name(self, title, action, value, do):
        entry = Gtk.Entry(text=value, activates_default=True)
        d = Adw.AlertDialog(heading=title, extra_child=entry)
        d.add_response("no", "Cancel")
        d.add_response("yes", action)
        d.set_response_appearance("yes", Adw.ResponseAppearance.SUGGESTED)
        d.set_default_response("yes")
        d.connect("response", lambda _d, r: r == "yes" and do(entry.get_text().strip()))
        d.present(self.app.window)
        entry.grab_focus()
        stem = Path(value).stem if Path(value).suffix else value
        GLib.idle_add(lambda: entry.select_region(0, len(stem)) and False)

    def new_folder(self):
        if self.at:
            self.ask_name("New folder", "Create", free(self.at, "New folder", True).name, self.make_folder)

    def make_folder(self, name):
        wrong = bad_name(name) or ("This name is already taken." if (self.at / name).exists() else None)
        if wrong:
            return self.app.toast(wrong)
        try:
            (self.at / name).mkdir()
        except OSError as e:
            return self.app.toast(e.strerror)
        self.load()
        self.select(name)

    def rename(self, item, name):
        wrong = bad_name(name) or ("This name is already taken." if name != item.path.name and item.path.with_name(name).exists() else None)
        if wrong or name == item.path.name:
            return wrong and self.app.toast(wrong)
        try:
            item.path.rename(item.path.with_name(name))
        except OSError as e:
            return self.app.toast(e.strerror)
        self.load()
        self.select(name)

    def trash(self, items):
        try:
            for i in items:
                Gio.File.new_for_path(str(i.path)).trash(None)
            what = items[0].path.name if len(items) == 1 else f"{len(items)} things"
            self.app.toast(f"{what} moved to the trash. The other computer keeps its copy.")
        except GLib.Error as e:
            self.app.toast(e.message)
        self.load()

    def menu(self, cell, widget, x, y):
        if not self.at:
            return
        if cell and not self.picked.is_selected(cell.get_position()):
            self.picked.select_item(cell.get_position(), True)
        items = self.chosen() if cell else []
        pop = Gtk.Popover(has_arrow=False, halign=Gtk.Align.START, css_classes=["menu", "sharemenu"])
        entries = [("Open", lambda: self.open(items[0]))] * (len(items) == 1) + [("Rename …", lambda: self.ask_rename(items[0]))] * (len(items) == 1)
        entries += [("Move to trash", lambda: self.trash(items))] * bool(items)
        entries += [("New folder …", self.new_folder), ("Add files …", self.choose)] * (not items)
        entries += [("Show in Files", lambda: Gtk.FileLauncher(file=Gio.File.new_for_path(str(items[0].path if items else self.at))).open_containing_folder(self.app.window, None, lambda *_: None))]
        kids = box(V)
        for label, do in entries:
            b = Gtk.Button(child=text(label), css_classes=["flat", "entry"])
            b.connect("clicked", lambda *_, do=do: (pop.popdown(), do()))
            kids.append(b)
        pop.set_child(kids)
        pop.set_parent(self.over)
        ok, at = widget.compute_point(self.over, Graphene.Point().init(x, y))
        r = Gdk.Rectangle()
        r.x, r.y, r.width, r.height = int(at.x), int(at.y), 1, 1
        pop.set_pointing_to(r)
        pop.connect("closed", lambda p: GLib.idle_add(lambda: p.unparent()))
        pop.popup()
        self.open_menu = pop

    def ask_rename(self, item):
        self.ask_name("Rename", "Rename", item.path.name, lambda name: self.rename(item, name))

    def key(self, _c, key, _code, state):
        name, items = Gdk.keyval_name(key), self.chosen()
        if name == "BackSpace" or (name in ("Left", "Up") and state & Gdk.ModifierType.ALT_MASK):
            self.up()
        elif name == "F2" and len(items) == 1:
            self.ask_rename(items[0])
        elif name == "Delete" and items:
            self.trash(items)
        elif name == "F5":
            self.shown = None
            self.load()
        else:
            return False
        return True
