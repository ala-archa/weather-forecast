#!/usr/bin/env python3
"""Runs the cases of a queue in containers, or under the unpacked image in FLOW_IMAGE, goes on from where it stopped. Needs no numpy.

drive.py <root> <cores in total>; the queue is <root>/queue.txt with lines "<case> <cores>", new lines are taken on the way."""
import array
import json
import os
import re
import subprocess
import sys
import threading
import time

IMAGE = "opencfd/openfoam-default@sha256:33fb575aa9980d2bc42fd58c75ae698c489293ba30c991380fe3f899c622f319"
CHUNK, START, FIRST, LAST = 250, 500, 1500, 4000
root, total = os.path.abspath(sys.argv[1]), int(sys.argv[2])
lock, used, seen = threading.Condition(), [0], set()


def note(text):
    with lock, open(f"{root}/drive.log", "a") as file:
        file.write(time.strftime("%FT%TZ ", time.gmtime()) + text + "\n")


UNPACKED = os.environ.get("FLOW_IMAGE")
# Everything is mounted in the space of this case alone: the runs of MPI must not share /tmp and /dev/shm.
INSIDE = """set -e
mount -t proc proc "$0/proc"
mount --rbind /dev "$0/dev"
mount -t tmpfs -o size=2g tmpfs "$0/dev/shm"
mount -t tmpfs -o size=1g tmpfs "$0/tmp"
mount --bind "$1" "$0/mnt"
exec chroot "$0" /usr/bin/env -i HOME=/tmp PATH=/usr/bin:/bin OMPI_ALLOW_RUN_AS_ROOT=1 OMPI_ALLOW_RUN_AS_ROOT_CONFIRM=1 \
    OMPI_MCA_btl_vader_single_copy_mechanism=none /bin/bash -c "$2"
"""


def foam(case, cores, command, log):
    if UNPACKED:
        line = ["unshare", "--mount", "--propagation", "private", "/bin/bash", "-c", INSIDE, UNPACKED, f"{root}/{case}",
                "cd /mnt; source /usr/lib/openfoam/openfoam2512/etc/bashrc; set -eo pipefail; " + command]
        with open(f"{root}/{case}/{log}", "a") as file:
            return subprocess.run(line, stdout=file, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL).returncode
    name = "flow-calc-" + re.sub(r"[^A-Za-z0-9_.-]", "-", case)
    line = ["nice", "-n", "19", "docker", "run", "--rm", "--name", name, "--network", "none", "--user", f"{os.getuid()}:{os.getgid()}",
            "--cpus", str(cores), "--cpu-shares", "64", "--memory", f"{max(2, cores * 24 // total)}g", "--shm-size", "1g", "--env", "HOME=/tmp",
            # The container forbids reading the memory of another process, which Open MPI tries by default.
            "--env", "OMPI_MCA_btl_vader_single_copy_mechanism=none",
            "--volume", f"{root}/{case}:/case", "--workdir", "/case", "--entrypoint", "/bin/bash", IMAGE, "-c",
            "source /usr/lib/openfoam/openfoam2512/etc/bashrc; set -eo pipefail; " + command]
    with open(f"{root}/{case}/{log}", "a") as file:
        return subprocess.run(line, stdout=file, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL).returncode


def drop_unfinished(folder, joined):
    """A step counts only when the solver has ended well, its mark says so. Others go aside and are done again."""
    for part in [d for d in os.listdir(folder) if re.fullmatch(r"processor\d+", d)]:
        for step in [int(t) for t in os.listdir(f"{folder}/{part}") if t.isdigit()]:
            if step > joined and not os.path.exists(f"{folder}/done_{step}"):
                os.rename(f"{folder}/{part}/{step}", f"{folder}/{part}/unfinished_{step}_{int(time.time())}")


def drop_old(folder):
    """Leaves the start and the last two records of every processor. purgeWrite forgets those of earlier runs."""
    for part in [d for d in os.listdir(folder) if re.fullmatch(r"processor\d+", d)]:
        for step in sorted(int(t) for t in os.listdir(f"{folder}/{part}") if t.isdigit() and t != "0")[:-2]:
            for place, _, files in os.walk(f"{folder}/{part}/{step}", topdown=False):
                for name in files:
                    os.remove(f"{place}/{name}")
                os.rmdir(place)


def sick(folder):
    """Why the last steps of the solver cannot be an answer, whatever the points show. None if they can."""
    with open(f"{folder}/log.run", errors="replace") as file:
        text = file.read()
    text = text[text.rfind("Starting time loop"):]
    found = {}
    for name, first, count in re.findall(r"Solving for (\w+), Initial residual = (\S+), Final.*?No Iterations (\d+)", text):
        found.setdefault(name, []).append((float(first), int(count)))
    limits = {"Ux": 0.05, "Uy": 0.05, "Uz": 0.05, "k": 0.05, "epsilon": 0.1, "p": 0.2}
    for name, limit in limits.items():
        last = found.get(name, [])[-50:]
        mean = sum(r for r, _ in last) / len(last) if last else float("nan")
        # A component that the wind does not have is only noise, its residual says nothing.
        if name in ("Ux", "Uy") and last and min(mean, *[sum(r for r, _ in found[n][-50:]) / 50 for n in ("Ux", "Uy") if found.get(n)]) < limit:
            continue
        if not mean <= limit:
            return f"residual of {name} {mean:.2g}"
    still = [count for first, count in found["p"][-100:] if first > 1e-6]
    if still and sum(count == 0 for count in still) > len(still) / 2:
        return "the pressure stands still"
    if max(count for _, count in found["p"][-100:]) > 300:
        return "the pressure does not converge"
    return None


def last_time(folder):
    times = [int(t) for t in os.listdir(f"{folder}/processor0") if t.isdigit()]
    return max(times)


def extremes(u, size, flow):
    """The fastest wind of the whole region and the strongest wind back into it through the lee sides."""
    nx, ny = size
    fastest = max(u[i] ** 2 + u[i + 1] ** 2 + u[i + 2] ** 2 for i in range(0, len(u), 3)) ** 0.5
    edge = []
    if abs(flow[0]) > 1e-9:
        column = nx - 1 if flow[0] > 0 else 0
        edge += range(column, len(u) // 3, nx)
    if abs(flow[1]) > 1e-9:
        row, layer = ny - 1 if flow[1] > 0 else 0, nx * ny
        edge += [k + row * nx + i for k in range(0, len(u) // 3, layer) for i in range(nx)]
    return fastest, max(0.0, -min(u[3 * n] * flow[0] + u[3 * n + 1] * flow[1] for n in edge))


def snapshot(folder, now, watch):
    """Keeps the lowest layers of the joined field and, apart, the whole wind and k. Returns the wind at the watched points and the extremes."""
    path = f"{folder}/{now}/U"
    with open(path, "rb") as file:
        data = file.read()
    found = re.search(rb"nonuniform List<vector>\s*(\d+)\s*\(", data)
    near = data[found.end(): found.end() + watch["near"] * 24]
    with open(f"{folder}/near_{now:05d}.bin.part", "wb") as file:
        file.write(near)
    os.replace(f"{folder}/near_{now:05d}.bin.part", f"{folder}/near_{now:05d}.bin")
    whole = array.array("d", data[found.end(): found.end() + int(found[1]) * 24])
    # The wind and k of every cell, for the library: 4 bytes a number, the wind first.
    with open(f"{folder}/{now}/k", "rb") as file:
        data = file.read()
    found = re.search(rb"nonuniform List<scalar>\s*(\d+)\s*\(", data)
    energy = array.array("d", data[found.end(): found.end() + int(found[1]) * 8])
    with open(f"{folder}/full_{now:05d}.f4.part", "wb") as file:
        array.array("f", whole).tofile(file)
        array.array("f", energy).tofile(file)
    os.replace(f"{folder}/full_{now:05d}.f4.part", f"{folder}/full_{now:05d}.f4")
    # The joined step has only its clock besides, the parts stay in the directories of the processors.
    for place, _, files in os.walk(f"{folder}/{now}", topdown=False):
        for name in files:
            os.remove(f"{place}/{name}")
        os.rmdir(place)
    u = array.array("d", near)
    wind = [[(1 - s) * u[3 * a + c] + s * u[3 * b + c] for c in range(3)] for a, b, s in watch["cells"]]
    return wind, extremes(whole, watch["size"], watch["flow"])


def one(case, cores):
    folder = f"{root}/{case}"
    state_file = f"{folder}/state.json"
    state = json.load(open(state_file)) if os.path.exists(state_file) else {"change": {}, "seconds": 0, "wind": None}
    if state.get("result"):
        return
    with open(f"{folder}/watch.json") as file:
        watch = json.load(file)
    if not os.path.exists(f"{folder}/ready"):
        with open(f"{folder}/system/stage", "w") as file:
            file.write(f"endTime {CHUNK};\n")
        with open(f"{folder}/system/transport", "w") as file:
            file.write("div(phi,U) bounded Gauss upwind;\n")
        side = max(d for d in range(1, cores + 1) if cores % d == 0 and d * d <= cores)
        with open(f"{folder}/system/decomposeParDict", "w") as file:
            file.write("FoamFile { version 2.0; format ascii; class dictionary; object decomposeParDict; }\n"
                       f"numberOfSubdomains {cores};\nmethod simple;\ncoeffs {{ n ({cores // side} {side} 1); }}\n")
        if foam(case, 1, "blockMesh && cp points constant/polyMesh/points && checkMesh -constant && decomposePar -force", "log.mesh"):
            state["result"] = "no mesh"
        else:
            open(f"{folder}/ready", "w").close()
    while not state.get("result"):
        joined = max([0, *map(int, state["change"])])
        drop_unfinished(folder, joined)
        now = last_time(folder)
        if now > joined:
            # The step has ended well, but it was not joined before the stop.
            pass
        else:
            target = now + CHUNK
            with open(f"{folder}/system/stage", "w") as file:
                file.write(f"endTime {target};\n")
            with open(f"{folder}/system/transport", "w") as file:
                file.write("div(phi,U) bounded Gauss %s;\n" % ("upwind" if now < START else "limitedLinearV 1"))
            began = time.time()
            code = foam(case, cores, f"mpirun --bind-to none -np {cores} simpleFoam -parallel", "log.run")
            state["seconds"] += time.time() - began
            now = last_time(folder)
            if code or now != target:
                # A stop from outside is not a failure of the calculation.
                with open(f"{folder}/log.run", errors="replace") as file:
                    tail = file.read()[-6000:]
                # No message of a stop may come from an old part of the file.
                tail = tail[tail.rfind("Starting time loop"):] if "Starting time loop" in tail else tail
                broken = "FOAM FATAL" in tail or "Floating point" in tail or "sigFpe" in tail
                state["result"] = "broken" if broken else None
                if broken:
                    break
                note(f"{case} stopped with {code} at {now}, not its own failure")
                return
            open(f"{folder}/done_{target}", "w").close()
        if foam(case, 1, "reconstructPar -latestTime -fields '(U k)'", "log.join"):
            state["result"] = "not joined"
            break
        wind, (fastest, back) = snapshot(folder, now, watch)
        if state["wind"]:
            sums = sum((a - b) ** 2 for one_, two in zip(wind, state["wind"]) for a, b in zip(one_, two))
            change = (sums / len(wind)) ** 0.5 / watch["uref"]
        else:
            change = 9.0
        backs = state.setdefault("back", {})
        # Speeds are in shares of the inlet at 10 m.
        fastest, back = fastest / watch["uref"], back / watch["uref"]
        backs[now] = round(back, 4)
        earlier = backs.get(now - 500, backs.get(str(now - 500)))
        trouble = sick(folder)
        if fastest > 5:
            trouble = f"wind {fastest:.1f} times the inlet"
        elif earlier is not None and now >= FIRST and back > 0.1 and back > 1.25 * earlier:
            trouble = f"flow back through the lee side grows, {earlier:.2f} to {back:.2f}"
        if change != change or fastest > 1000:
            state["result"] = "broken"
        state["change"][now], state["wind"] = round(change, 5), wind
        recent = list(state["change"].values())[-3:]
        if state.get("result"):
            pass
        elif now >= FIRST and max(recent) <= 0.01 and not trouble:
            state["result"] = "settled"
        elif now >= LAST:
            state["result"] = "sways" if recent[-1] <= 0.03 and not trouble else "not settled"
        # Only the last four answers are needed.
        for kind in (r"near_\d+\.bin", r"full_\d+\.f4"):
            for old in sorted(f for f in os.listdir(folder) if re.fullmatch(kind, f))[:-4]:
                os.remove(f"{folder}/{old}")
        drop_old(folder)
        with open(state_file + ".part", "w") as file:
            json.dump(state, file)
        os.replace(state_file + ".part", state_file)
        note(f"{case} {now} change {change:.4f} fastest {fastest:.2f} back {back:.3f} seconds {state['seconds']:.0f} {trouble or ''}")
    with open(state_file, "w") as file:
        json.dump(state, file)
    note(f"{case} result: {state['result']}")


def work(case, cores):
    try:
        one(case, cores)
    except Exception as error:
        note(f"{case} driver error {error!r}")
    with lock:
        used[0] -= cores
        lock.notify_all()


threads = []
note(f"start, {total} cores")
while True:
    waiting = []
    with open(f"{root}/queue.txt") as file:
        for line in file:
            words = line.split("#")[0].split()
            if len(words) == 2 and words[0] not in seen:
                waiting.append((words[0], int(words[1])))
    if not waiting and not any(t.is_alive() for t in threads):
        break
    if os.path.exists(f"{root}/stop"):
        note("asked to stop, running cases go on to their end")
        break
    # The limit may be changed on the way.
    if os.path.exists(f"{root}/cores"):
        with open(f"{root}/cores") as file:
            total = int(file.read())
    if waiting and used[0] + waiting[0][1] <= total:
        case, cores = waiting[0]
        seen.add(case)
        with lock:
            used[0] += cores
        threads.append(threading.Thread(target=work, args=(case, cores)))
        threads[-1].start()
    else:
        time.sleep(3)
for t in threads:
    t.join()
note("end")
