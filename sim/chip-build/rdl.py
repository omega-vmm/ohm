"""Elaborate a chip's SystemRDL register map to the JSON chip-build reads:
its registers, arrays, size, and the virtio PCI capabilities its nodes ask
for."""

import argparse
import json
import struct
import sys
from pathlib import Path

from systemrdl import RDLCompileError, RDLCompiler
from systemrdl.node import AddressableNode, AddrmapNode, Node, RegNode

VIRTIO_PCI_CAP_NOTIFY_CFG = 2
VIRTIO_PCI_CAP_PCI_CFG = 5


def caps(top: AddrmapNode, start: int) -> tuple[list[int], int]:
    """A virtio_pci_cap for each node with virtio_pci_cap set, linked in order, then
    a virtio_pci_cfg_cap, as config DWs from byte `start` to at most the end of the
    first 256 bytes; and the config DW of the virtio_pci_cfg_cap, 0 if none. A notify
    structure that is an array of doorbells has their stride as its multiplier."""
    nodes = [
        n
        for n in top.descendants()
        if isinstance(n, AddressableNode) and n.get_property("virtio_pci_cap", default=None)
    ]
    structures = [
        (
            n.get_property("virtio_pci_cap"),
            n.absolute_address,
            n.total_size,
            n.array_stride if n.is_array else 0,
        )
        for n in nodes
    ]
    if structures:
        structures.append((VIRTIO_PCI_CAP_PCI_CFG, 0, 0, 0))
    blob = bytearray()
    window = 0
    for i, (cfg_type, offset, size, multiplier) in enumerate(structures):
        tail = b""
        if cfg_type == VIRTIO_PCI_CAP_NOTIFY_CFG:
            tail = struct.pack("<I", multiplier)
        if cfg_type == VIRTIO_PCI_CAP_PCI_CFG:
            tail = bytes(4)  # pci_cfg_data
            window = (start + len(blob)) // 4
        length = 16 + len(tail)
        nxt = start + len(blob) + length if i + 1 < len(structures) else 0
        head = (0x09, nxt, length, cfg_type, 0, 0)  # vendor-specific, BAR0
        blob += struct.pack("<6B2xII", *head, offset, size) + tail
    if start + len(blob) > 0x100:
        sys.exit(f"{top.inst_name}: capabilities take {len(blob)} bytes, more than {0x100 - start}")
    return [int.from_bytes(blob[i : i + 4], "little") for i in range(0, len(blob), 4)], window


def doc(node: Node) -> list[str]:
    lines: list[str] = []
    name = node.get_property("name", default=None)
    desc = node.get_property("desc", default=None)
    if name:
        lines.append(name)
    if desc:
        lines += ([""] if lines else []) + [line.strip() for line in desc.strip().splitlines()]
    return lines


def path(top: AddrmapNode, node: Node) -> str:
    names = []
    while node is not top:
        names.append(node.inst_name)
        node = node.parent
    return "_".join(reversed(names))


def reset(reg: RegNode) -> int | None:
    value = 0
    for field in reg.fields():
        r = field.get_property("reset")
        if not isinstance(r, int):
            return None
        value |= r << field.low
    return value


def register(top: AddrmapNode, reg: RegNode) -> dict:
    if reg.get_property("regwidth") != 32:
        sys.exit(f"{reg.get_path()}: only 32-bit registers are supported")
    return {
        "name": path(top, reg),
        "offset": reg.raw_absolute_address,
        "reset": reset(reg),
        "doc": doc(reg),
        "fields": [
            {"name": f.inst_name, "low": f.low, "width": f.width, "doc": doc(f)}
            for f in reg.fields()
            if f.width < 32
        ],
    }


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("rdl", type=Path)
    ap.add_argument(
        "--caps", type=int, required=True, help="the config byte the capabilities start at"
    )
    ap.add_argument("-I", dest="incdirs", action="append", default=[], help="include directory")
    args = ap.parse_args()

    rdlc = RDLCompiler()
    try:
        rdlc.compile_file(str(args.rdl), incl_search_paths=args.incdirs)
        top = rdlc.elaborate().top
    except RDLCompileError:
        sys.exit(1)
    dws, window = caps(top, args.caps)
    json.dump(
        {
            "name": top.inst_name,
            "size": top.size,
            "arrays": [
                {
                    "name": path(top, n),
                    "count": n.array_dimensions[0],
                    "stride": n.array_stride,
                    "doc": doc(n),
                }
                for n in top.descendants()
                if isinstance(n, AddressableNode) and n.is_array
            ],
            "registers": [register(top, n) for n in top.descendants() if isinstance(n, RegNode)],
            "caps": dws,
            "window": window,
        },
        sys.stdout,
    )


if __name__ == "__main__":
    main()
