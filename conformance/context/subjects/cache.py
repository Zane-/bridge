"""Reference out-of-process subject for the cache interface.

Reads one JSON message per line (protobuf JSON mapping, proto field names):
first a Setup, then Requests. Writes one Response line per Request.
"""

import json
import sys


def main() -> None:
    setup = json.loads(sys.stdin.readline())
    faults = set(setup.get("inject", []))
    entries: dict[str, tuple[str, int]] = {}

    for line in sys.stdin:
        request = json.loads(line)
        now = int(request.get("now_ms", 0))
        response: dict = {"done": {}}

        if "cache_put" in request:
            put = request["cache_put"]
            deadline = now + int(put.get("ttl_ms", 0))
            entries[put.get("key", "")] = (put.get("value", ""), deadline)
        elif "cache_get" in request:
            found = entries.get(request["cache_get"].get("key", ""))
            live = found is not None and now < found[1]
            response = {"cache_value": {"value": found[0]} if live else {}}
        elif "restart" in request:
            snapshot = None
            if request["restart"].get("graceful") and "INJECTION_SNAPSHOT_SAVE_FAILS" not in faults:
                snapshot = json.dumps(entries)
                if "INJECTION_SNAPSHOT_CORRUPT" in faults:
                    snapshot = snapshot[:-1]
            entries = {}
            if snapshot is not None:
                try:
                    entries = {key: (value, deadline) for key, (value, deadline) in json.loads(snapshot).items()}
                except ValueError:
                    pass
        else:
            response = {"failure": {"message": "unsupported operation"}}

        print(json.dumps(response), flush=True)


if __name__ == "__main__":
    main()
