# Lunoriy Share

One folder on two computers, in any network. What one of you puts in appears on the other side about a second later. For Linux with GNOME (GTK 4), with a core in Rust.

![Window](images/window.png)

No account, no server of your own, no router settings: the computers find each other and connect directly and encrypted with [iroh](https://www.iroh.computer).

## Install (both of you)
```sh
git clone https://github.com/Lunoriy/Lunoriy-Share.git && cd Lunoriy-Share
./install.sh            # ./install.sh --remove takes it away again
```
Needs GTK 4 for Python and libadwaita 1.5 or newer; the script says which packages are missing. It downloads the finished core (checked against `core.sha256`) and needs no root. With `--build` it is compiled on your computer.

Update: `git pull && ./install.sh`. Both of you should have the same version.

## Connect (once)
1. One of you opens Lunoriy Share, presses **Copy my code** and sends the code to the other one, privately.
2. The other one pastes it and presses **Connect**.

From then on everything in `~/Share` is on both computers. The window is a small file manager for it: open, rename, move by dragging, new folders. Putting files in the folder with any other app works just as well. It works in the background and goes on after a restart.

## Good to know
- **Deleting is only for you.** A deleted file stays on the other computer. Renaming and moving happens on both, also for whole folders.
- **Changes replace** the file on the other side. If both of you changed the same file, both versions are kept.
- Interrupted transfers go on where they stopped.
- Left out: hidden files, links, empty folders, unfinished downloads (`.part`, `.crdownload`, `.tmp`).
- If no direct way between the two networks is found, the data goes through public relays of iroh. They cannot read it, but it is slow (we measured about 40 KB/s). The window shows which way is used.
- A code works for one person and 24 hours. Who is connected can add and change files in the shared folder and sees nothing else. To find each other, the computers use the public address service of iroh, which learns their key and network addresses.

In the terminal: `lunoriy-share invite`, `join <code>`, `status`, `folder <path>`, `name <name>`, `remove <id>`.

## For developers
- `core/src/files.rs` folder and decisions, `core/src/sync.rs` connections and transfers, `lunoriyshare/app.py` the window, `lunoriyshare/files.py` the file manager. They talk through a socket in `~/.local/share/lunoriy-share`.
- Tests: `cargo test` in `core`, `python3 tests/test_sync.py <core>` (real pairs over the internet), `tests/headless.sh 1200x900 python3 tests/shots.py <core> <folder>` (window)

MIT, see [LICENSE](LICENSE).
