#!/usr/bin/env python3
"""Đo một trình quản lý file mở một thư mục: lúc cửa sổ xuất hiện, lúc hết bận CPU (đã liệt kê xong), RSS, CPU.

Dùng:  fmbench.py NHÃN THƯ_MỤC TÊN_TIẾN_TRÌNH -- lệnh {dir} ...
       fmbench.py NHÃN THƯ_MỤC pid:PID -- lệnh {dir}      (app chạy sẵn dạng dịch vụ, vd. Nautilus)
Ví dụ: fmbench.py kde 100k kde-files -- target/release/kde-files {dir}
       fmbench.py cosmic 100k cosmic-files -- cosmic-files --no-daemon {dir}
       fmbench.py nautilus 100k pid:$(pgrep -f 'nautilus --gapplication-service') -- nautilus --new-window {dir}
Cần: xprop, và bench/xclose (gcc bench/xclose.c -o bench/xclose -lX11) để đóng cửa sổ sau khi đo.
"Liệt kê xong" = cuối cửa sổ 200 ms cuối cùng app còn dùng ≥ 25% một lõi CPU."""
import os, sys, time, subprocess, signal

HZ = os.sysconf("SC_CLK_TCK")

def cpu(pid):
    try:
        f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
        return int(f[11]) + int(f[12])
    except Exception:
        return None

def children(pid):
    out = []
    try:
        for t in os.listdir(f"/proc/{pid}/task"):
            for c in open(f"/proc/{pid}/task/{t}/children").read().split():
                out.append(int(c)); out += children(int(c))
    except Exception:
        pass
    return out

def comm(pid):
    try: return open(f"/proc/{pid}/comm").read().strip()
    except Exception: return ""

def rss_kb(pid):
    for l in open(f"/proc/{pid}/status"):
        if l.startswith("VmRSS"): return int(l.split()[1])
    return 0

BASE = None
def client_ids():
    try:
        out = subprocess.run(["xprop", "-root", "_NET_CLIENT_LIST"], capture_output=True, text=True).stdout
        return set(w.strip() for w in out.split("#",1)[1].split(","))
    except Exception:
        return set()

def windows_of(pids):
    # Cửa sổ mới so với lúc bắt đầu (một số app không đặt _NET_WM_PID).
    return bool(client_ids() - BASE)
    try:
        out = subprocess.run(["xprop", "-root", "_NET_CLIENT_LIST"], capture_output=True, text=True).stdout
        ids = [w.strip() for w in out.split("#",1)[1].split(",")]
    except Exception:
        return False
    for w in ids:
        o = subprocess.run(["xprop", "-id", w, "_NET_WM_PID"], capture_output=True, text=True).stdout
        if "=" in o and int(o.split("=")[1]) in pids:
            return True
    return False

def main():
    name, d = sys.argv[1], sys.argv[2]
    target_comm = sys.argv[3]
    cmd = [a.replace("{dir}", d) for a in sys.argv[sys.argv.index("--")+1:]]
    global BASE
    subprocess.run(["sync"])
    BASE = client_ids()
    t0 = time.perf_counter()
    p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    timeline = []
    cpu0 = 0; rss0 = 0
    app = None; t_win = None; last_cpu = None; t_last = t0
    deadline = t0 + 60
    while time.perf_counter() < deadline:
        if app is None and target_comm.startswith("pid:"):
            app = int(target_comm[4:]); cpu0 = cpu(app); rss0 = rss_kb(app)
        if app is None:
            for c in [p.pid] + children(p.pid):
                if comm(c).startswith(target_comm[:15]): app = c
        if app:
            if t_win is None and windows_of({app}):
                t_win = time.perf_counter() - t0
            c = cpu(app)
            now = time.perf_counter()
            if c is not None:
                timeline.append((now, c))
            if t_win and len(timeline) > 300 and now - timeline[-300][0] < 3.5 and (c - timeline[-300][1]) / HZ < 0.1:
                break
            if t_win and now - t0 > t_win + 30:
                break
        time.sleep(0.01)
    # Sẵn sàng = cuối cửa sổ 200 ms cuối cùng mà app dùng >= 25% một lõi.
    busy = t_win or 0
    j = 0
    for i,(t,c) in enumerate(timeline):
        while timeline[j][0] < t - 0.2: j += 1
        if (c - timeline[j][1]) / HZ >= 0.05 and t - timeline[j][0] > 0.15:
            busy = max(busy, t - t0)
    rss = rss_kb(app) if app else 0
    cpu_s = ((cpu(app) or 0) - cpu0) / HZ if app else 0
    if rss0: print(f"  (rss tăng thêm {(rss - rss0)/1024:.0f}MB)")
    print(f"{name}\twin={t_win if t_win else -1:.3f}s\tready={busy:.3f}s\trss={rss/1024:.0f}MB\tcpu={cpu_s:.2f}s", flush=True)
    for w in client_ids() - BASE:
        subprocess.run([os.path.join(os.path.dirname(os.path.abspath(__file__)), "xclose"), w])
    if target_comm.startswith("pid:"):
        time.sleep(1); return
    os.killpg(p.pid, signal.SIGTERM)
    time.sleep(0.5)
    try: os.killpg(p.pid, signal.SIGKILL)
    except Exception: pass

main()
