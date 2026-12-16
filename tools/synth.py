"""Synthesize a FuseSoC core to generic gates; fail on unsynthesizable code,
latches or problems Yosys's `check` finds."""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

import yaml


def sources(core: str, libraries: list[Path], build_root: Path) -> tuple[str, list[Path]]:
    subprocess.run(
        [
            "fusesoc",
            "--config",
            Path(__file__).parent.parent / "fusesoc.conf",
            *(arg for lib in libraries for arg in ("--cores-root", lib)),
            "run",
            "--no-export",
            "--setup",
            "--target",
            "lint",
            "--build-root",
            build_root,
            core,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    # FuseSoC names the work root after the core, version included.
    edam_path = next(build_root.glob(f"{core.replace(':', '_')}_*/lint/*.eda.yml"))
    edam = yaml.safe_load(edam_path.read_text())
    sv = [f for f in edam["files"] if f["file_type"] == "systemVerilogSource"]
    path = lambda f: (edam_path.parent / f["name"]).resolve()
    files = [path(f) for f in sv if not f.get("is_include_file")]
    includes = sorted({path(f).parent for f in sv if f.get("is_include_file")})
    return edam["toplevel"], files, includes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("core", help="FuseSoC core, e.g. omega:chip:accel0")
    parser.add_argument(
        "--library", type=Path, action="append", default=[], help="another FuseSoC library"
    )
    parser.add_argument("--yosys", required=True, type=Path)
    parser.add_argument("--build-root", required=True, type=Path)
    parser.add_argument(
        "--out", required=True, type=Path, help="log and reports go here"
    )
    args = parser.parse_args()

    top, files, includes = sources(args.core, args.library, args.build_root)
    args.out.mkdir(parents=True, exist_ok=True)
    stat, ltp = args.out / "synth-stat.json", args.out / "synth-ltp.txt"
    script = "; ".join(
        [
            f"read_slang --top {top} "
            + " ".join(f"-I {d}" for d in includes)
            + " "
            + " ".join(map(str, files)),
            # synth, but RAMs marked (* ram_block *) stay memories: macros.
            f"synth -flatten -top {top} -run :fine",
            "opt -fast -full",
            "memory_map -attr !ram_block",
            "opt -full",
            "techmap",
            "opt -fast",
            "abc",
            "opt -fast",
            "hierarchy -check",
            "check -assert",
            "select -assert-none t:$_DLATCH*",
            f"tee -q -o {stat} stat -json",
            f"tee -q -o {ltp} ltp -noff",
        ]
    )
    log = args.out / "synth.log"
    yosys = subprocess.run(
        [args.yosys, "-m", "slang", "-q", "-l", log, "-p", script], check=False
    )
    if yosys.returncode:
        sys.exit(f"synthesis failed; full log: {log}")
    module = json.loads(stat.read_text())["modules"][f"\\{top}"]
    cells = module["num_cells_by_type"]
    flops = sum(n for cell, n in cells.items() if "DFF" in cell)
    rams = cells.get("$mem_v2", 0)
    depth = re.search(r"length=(\d+)", ltp.read_text()).group(1)
    print(
        f"{top}: {module['num_cells']} cells, {flops} flip-flops, {rams} RAMs, "
        f"logic depth {depth}"
    )


if __name__ == "__main__":
    main()
