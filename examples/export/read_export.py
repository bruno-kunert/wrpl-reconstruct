"""Reads a directory written by wrpl-export. Only the standard library is needed.

Usage: read_export.py DIRECTORY movement [VEHICLE]
       read_export.py DIRECTORY events [PLAYER]
       read_export.py DIRECTORY statistic PLAYER STAT
       read_export.py DIRECTORY missiles
       read_export.py DIRECTORY tickets OUT.svg
"""

import csv
import json
import math
import pathlib
import sys


def manifest(directory):
    """Fails for a directory that is not a whole export."""
    text = (pathlib.Path(directory) / "manifest.json").read_text(encoding="utf-8")
    found = json.loads(text)
    if found["schema"] != "wrpl-export" or found["schema_version"] != 1:
        raise SystemExit("not an export of a known version")
    if not found["complete"]:
        print("note: the recording or this export is not complete", file=sys.stderr)
    return found


def cell(column, value):
    """A CSV cell as the value that JSON Lines would have."""
    if value == "":
        return None
    if column in ("name", "model"):  # Text of the recording, protected from spreadsheets.
        return value.removeprefix("'")
    try:
        return json.loads(value)
    except ValueError:
        return value


def rows(directory, name):
    """The rows of a collection in either format, one at a time."""
    files = {c["name"]: c for c in manifest(directory)["collections"]}
    if name not in files:
        raise SystemExit(f"export {name} as well: wrpl-export --only {name},...")
    path = pathlib.Path(directory) / files[name]["file"]
    with open(path, encoding="utf-8", newline="") as file:
        if files[name]["format"] == "csv":
            for row in csv.DictReader(file):
                yield {column: cell(column, value) for column, value in row.items()}
        else:
            for line in file:
                yield json.loads(line)


def clock(ms):
    return "    ?   " if ms is None else f"{ms // 60000:3}:{ms % 60000 / 1000:04.1f}"


def movement(directory, vehicle=None):
    """The distance between recorded positions of each vehicle."""
    distances, last = {}, {}
    for row in rows(directory, "movement"):
        if vehicle not in (None, row["vehicle"]) or row["x"] is None:
            continue
        # Heights of the two frames differ, so only x and z are used. Each carrier is
        # a series of its own.
        series = (row["vehicle"], row["carrier"])
        place = (row["x"], row["z"])
        distances.setdefault(series, 0.0)
        if series in last:
            distances[series] += math.dist(last[series], place)
        last[series] = place
    for (vehicle, carrier), metres in distances.items():
        print(f"{vehicle} {carrier}: {metres:.0f} m")


def events(directory, player=None):
    """Gameplay in the order of the recording, or what concerns one player."""
    for row in rows(directory, "events"):
        roles = [f"{p['player']} {p['role']}" for p in row["players"] if player in (None, p["player"])]
        is_repeat = row["repeat_of_packet"] is not None
        if is_repeat or (player is not None and not roles):
            continue
        print(clock(row["time_ms"]), row["kind"], ", ".join(roles))


def statistic(directory, player, stat):
    """The recorded values of one statistic."""
    for row in rows(directory, "statistics"):
        if (row["player"], row["stat"]) == (player, stat):
            print(clock(row["time_ms"]), row["value"])


def missiles(directory):
    """Guided rockets with their launcher, their hits and how the record ends."""
    hits = {}
    for row in rows(directory, "events"):
        if row["kind"] == "hit" and row["projectile"] and row["repeat_of_packet"] is None:
            hits.setdefault(row["projectile"], []).append(row["data"]["victim"]["vehicle"])
    for row in rows(directory, "projectiles"):
        if row["class"] != "rocket" or row["guidance"] is None:
            continue
        launcher = row["launcher"]["vehicle"] or row["launcher"]["gap"]
        hit = hits.get(row["projectile"], [])
        at_most = "unknown" if row["hits_incomplete"] else "none"
        print(
            clock(row["created"]["time_ms"]),
            f"{row['projectile']} {row['guidance']} from {launcher}",
            f"player {row['launcher']['player']}, {row['samples']} samples,",
            f"hits: {', '.join(map(str, hit)) or at_most}, end: {row['end']}",
        )


def tickets(directory, out):
    """The tickets of both teams as steps, because values between records are not known."""
    points = {1: [], 2: []}
    for row in rows(directory, "mission_events"):
        if row["kind"] == "tickets" and row["time_ms"] is not None:
            points.setdefault(row["team"], []).append((row["time_ms"], row["after"]))
    every = [p for series in points.values() for p in series]
    if not every:
        raise SystemExit("no tickets were recorded")
    last, most = max(t for t, _ in every) or 1, max(n for _, n in every) or 1
    lines = []
    for color, series in zip(("#1f77b4", "#d62728"), points.values()):
        path, before = [], None
        for ms, left in series:
            x, y = 800 * ms / last, 300 - 300 * left / most
            path += [f"{x:.1f},{before:.1f}"] if before is not None else []
            path.append(f"{x:.1f},{y:.1f}")
            before = y
        lines.append(f'<polyline fill="none" stroke="{color}" points="{" ".join(path)}"/>')
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="-5 -5 810 310">{"".join(lines)}</svg>'
    with open(out, "x", encoding="utf-8") as file:
        file.write(svg)


COMMANDS = {f.__name__: f for f in (movement, events, statistic, missiles, tickets)}

if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    if len(sys.argv) < 3 or sys.argv[2] not in COMMANDS:
        raise SystemExit(__doc__)
    COMMANDS[sys.argv[2]](sys.argv[1], *sys.argv[3:])
