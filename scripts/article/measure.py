"""Linux process limits and wall/CPU/high-water metrics for one offline command."""

import argparse
import datetime
import json
import os
import resource
import subprocess
import sys
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--memory-mib", type=int, required=True)
    parser.add_argument("--cpu-seconds", type=int, required=True)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.command or min(args.memory_mib, args.cpu_seconds) < 1:
        parser.error("expected positive process limits and a command")

    def limits():
        for kind, requested in (
            (resource.RLIMIT_AS, args.memory_mib << 20),
            (resource.RLIMIT_CPU, args.cpu_seconds),
            (resource.RLIMIT_CORE, 0),
        ):
            _, hard = resource.getrlimit(kind)
            if hard != resource.RLIM_INFINITY:
                requested = min(requested, hard)
            resource.setrlimit(kind, (requested, requested))

    print(json.dumps({"start": datetime.datetime.now(datetime.UTC).isoformat(), **vars(args)}),
          file=sys.stderr, flush=True)
    start = time.monotonic()
    result = subprocess.run(args.command, check=False, preexec_fn=limits,
                            env={**os.environ, "MALLOC_ARENA_MAX": "2"})
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    print(json.dumps({"wall_s": time.monotonic() - start, "user_s": usage.ru_utime,
                      "sys_s": usage.ru_stime, "max_rss_kib": usage.ru_maxrss,
                      "exit": result.returncode}), file=sys.stderr, flush=True)
    sys.exit(result.returncode if result.returncode >= 0 else 128 - result.returncode)


if __name__ == "__main__":
    main()
