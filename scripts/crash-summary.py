#!/usr/bin/env python3
"""Prints a short summary of macOS crash reports (.ips files).

Usage: crash-summary.py REPORT...

For each report prints the process name and path, the exception and the top
frames of the crashed thread with their image and symbol. Exits 0; reports
that cannot be parsed are named and skipped.
"""

import json
import sys


def summarize(path: str) -> None:
    """Prints the summary of the crash report at `path`.

    Args:
        path: path of an .ips report: one JSON header line, then the JSON body.
    """
    with open(path, encoding="utf-8") as handle:
        handle.readline()
        report = json.load(handle)
    images = report.get("usedImages", [])
    print(f"== {path}")
    print(f"process: {report.get('procName')} ({report.get('procPath')})")
    print(f"exception: {report.get('exception')}")
    asi = report.get("asi")
    if asi:
        print(f"asi: {asi}")
    crashed = next((t for t in report.get("threads", []) if t.get("triggered")), None)
    if crashed is None:
        return
    for frame in crashed.get("frames", [])[:25]:
        index = frame.get("imageIndex")
        image = images[index].get("name", "?") if index is not None and index < len(images) else "?"
        symbol = frame.get("symbol", "?")
        print(f"  {image}: {symbol} +{frame.get('symbolLocation', frame.get('imageOffset'))}")


def main() -> int:
    """Summarizes every report named on the command line.

    Returns:
        0 always.
    """
    for path in sys.argv[1:]:
        try:
            summarize(path)
        except (OSError, ValueError) as error:
            print(f"== {path}: cannot read: {error}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
