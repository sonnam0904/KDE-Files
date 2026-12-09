#!/usr/bin/env python3
"""Sao chép đệ quy bằng GIO g_file_copy — cùng engine Nautilus dùng (mỗi file một lần g_file_copy, tuần tự).
Dùng: giocopy.py SRC DST  → in thời gian (giây)."""
import os, sys, time, shutil
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio

FLAGS = Gio.FileCopyFlags.NOFOLLOW_SYMLINKS | Gio.FileCopyFlags.ALL_METADATA

def copy(src, dst):
    if os.path.isdir(src) and not os.path.islink(src):
        os.mkdir(dst)
        for n in os.listdir(src):
            copy(os.path.join(src, n), os.path.join(dst, n))
    else:
        Gio.File.new_for_path(src).copy(Gio.File.new_for_path(dst), FLAGS, None, None, None)

src, dst = sys.argv[1], sys.argv[2]
times = []
for _ in range(int(sys.argv[3]) if len(sys.argv) > 3 else 1):
    if os.path.lexists(dst):
        shutil.rmtree(dst) if os.path.isdir(dst) else os.remove(dst)
    os.sync()
    t = time.perf_counter()
    copy(src, dst)
    times.append(time.perf_counter() - t)
    shutil.rmtree(dst) if os.path.isdir(dst) else os.remove(dst)
    os.sync()
print(" ".join(f"{t:.3f}" for t in times))
