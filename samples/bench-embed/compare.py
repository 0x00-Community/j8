import argparse
import csv
import statistics as stats
import subprocess
from pathlib import Path

CASES = ("cold", "compile", "load", "loop", "objects", "classes", "closures",
         "fib", "array", "sort", "collections", "json", "json-text", "string", "regexp", "objects-gc")

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("csv_path", type=Path)
    parser.add_argument("binaries", nargs="+", help="labels and paths separated by '='")
    parser.add_argument("--rounds", default=7, type=int)
    parser.add_argument("--samples", default=3, type=int)
    parser.add_argument("--warmups", default=2, type=int)
    parser.add_argument("--cases", nargs="+", default=CASES, choices=CASES)
    parser.add_argument("--reference", type=Path,
                        default=Path(__file__).resolve().parent.parent / "benchv8/bench/expected.tsv")
    opts = parser.parse_args()
    if min(opts.rounds, opts.samples) < 1 or opts.warmups < 0:
        parser.error("rounds and samples must be positive, and warmups cannot be negative")
    binaries = [tuple(arg.split("=", 1)) for arg in opts.binaries]
    data = {(case, label): [] for case in opts.cases for label, _ in binaries}
    results = dict(line.split("\t") for line in opts.reference.read_text().splitlines())
    results["objects-gc"] = results["objects"]
    results["cold"] = "3"
    results["compile"] = "1801"
    results["load"] = "1801"
    with opts.csv_path.open("w", newline="") as out:
        writer = csv.writer(out)
        writer.writerow(["case", "round", "build", "ns", "result", "heap_bytes", "gc_ns"])
        for round_index in range(opts.rounds):
            for case in opts.cases:
                order = binaries if round_index % 2 == 0 else list(reversed(binaries))
                for label, binary in order:
                    output = subprocess.check_output(
                        [binary, case, str(opts.samples), str(opts.warmups)], text=True, timeout=90
                    )
                    observations = output.strip().splitlines()
                    if len(observations) != opts.samples:
                        raise ValueError(f"unexpected sample count in {case}, {label}")
                    for line in observations:
                        ns, result, heap, *gc = line.split("\t")
                        if results[case] != result:
                            raise ValueError(f"{case}: {label} produced {result}, expected {results[case]}")
                        writer.writerow([case, round_index, label, ns, result, heap, gc[0] if gc else ""])
                        data[case, label].append((int(ns), int(heap), int(gc[0]) if gc else 0))
                out.flush()
    for case in opts.cases:
        baseline = None
        for label, _ in binaries:
            values = data[case, label]
            ns = [item[0] for item in values]
            median = stats.median(ns)
            mad = stats.median(abs(x - median) for x in ns)
            if baseline is None:
                baseline = median
            print(f"{case:12} {label:10} n={len(ns):2} median={median / 1e6:9.4f}ms "
                  f"MAD={mad / median:6.1%} delta={median / baseline - 1:+7.1%} "
                  f"heap={stats.median(i[1] for i in values):.0f} "
                  f"gc={stats.median(i[2] for i in values) / 1e6:.4f}ms")

if __name__ == "__main__":
    main()
