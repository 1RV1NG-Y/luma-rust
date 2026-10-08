#!/usr/bin/env python3
"""Install/update Luma Rust for this user; no root privileges or Cargo at launch."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

APP_ID = "luma-rust"
PROJECT = Path(__file__).resolve().parent.parent


def copy_atomic(source, destination, mode):
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as temporary:
        staging = Path(temporary.name)
        with source.open("rb") as stream:
            shutil.copyfileobj(stream, temporary)
    try:
        staging.chmod(mode)
        staging.replace(destination)
    finally:
        staging.unlink(missing_ok=True)


def desktop_exec(path):
    escaped = str(path).replace("\\", "\\\\").replace("%", "%%")
    for character in ('"', '`', '$'):
        escaped = escaped.replace(character, "\\" + character)
    return '"' + escaped + '"'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-build", action="store_true", help="install the existing release build")
    parser.add_argument("--prefix", type=Path, help="override the install prefix (default: ~/.local)")
    args = parser.parse_args()
    prefix = (args.prefix or Path.home() / ".local").expanduser().resolve()
    data = prefix / "share" if args.prefix else Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")).expanduser().resolve()
    executable = prefix / "bin" / APP_ID
    desktop = data / "applications" / (APP_ID + ".desktop")
    icon = data / "icons" / (APP_ID + ".png")
    themed_icon = data / "icons/hicolor/1024x1024/apps" / (APP_ID + ".png")
    if not args.skip_build:
        subprocess.run(["cargo", "build", "--release", "--locked", "--bin", APP_ID], cwd=PROJECT, check=True)
    binary = PROJECT / "target/release" / APP_ID
    if not binary.is_file():
        parser.error("release executable is missing; run without --skip-build")
    # Validate everything before changing the installed application.
    entry = "\n".join([
        "[Desktop Entry]", "Type=Application", "Version=1.0", "Name=Luma Rust",
        "GenericName=Photo Library", "Comment=Browse and organize local photo folders",
        "Exec=" + desktop_exec(executable), "TryExec=" + str(executable),
        "Icon=" + str(icon), "Terminal=false", "Categories=Graphics;Photography;",
        "Keywords=Photos;Images;Gallery;Albums;", "StartupNotify=false",
        "StartupWMClass=" + APP_ID, "",
    ])
    with tempfile.TemporaryDirectory() as staging_dir:
        staging_entry = Path(staging_dir) / desktop.name
        staging_entry.write_text(entry, encoding="utf-8")
        validator = shutil.which("desktop-file-validate")
        if validator:
            subprocess.run([validator, str(staging_entry)], check=True)
        subprocess.run([str(binary), "--help"], check=True, stdout=subprocess.DEVNULL)
        copy_atomic(binary, executable, 0o755)
        copy_atomic(PROJECT / "assets/luma-rust.png", icon, 0o644)
        copy_atomic(PROJECT / "assets/luma-rust.png", themed_icon, 0o644)
        copy_atomic(staging_entry, desktop, 0o644)
    updater = shutil.which("update-desktop-database")
    if updater:
        subprocess.run([updater, str(desktop.parent)], check=True)
    icon_updater = shutil.which("gtk-update-icon-cache")
    if icon_updater:
        subprocess.run([icon_updater, "-f", "-t", str(data / "icons/hicolor")], check=True, stdout=subprocess.DEVNULL)
    print("Installed:", executable)
    print("Launcher:", desktop)
    print("Find ‘Luma Rust’ in the application menu. Catalog and thumbnails keep their existing paths.")


if __name__ == "__main__":
    main()
