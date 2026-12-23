#!/usr/bin/env python3
"""gemm0's compiler: writes a program for each shape of tests/shapes.txt,
sw/MxNxK.hex, of a 64-bit command a line. rtl/gemm0.sv says what each command does.

The programs are what is run and graded, so run this again after a change.

C = A B, of int8 A (M x K) and B (K x N) into int32 C (M x N). In the engine's
memory, each at the next multiple of 4096 bytes: A by rows, B by columns, then
C by rows. M is up to 64, N 16, 32, 48 or 64, K 64, 128, 192 or 256, and A
and B are 4096 bytes each at the most. A beat is 64 bytes."""

from pathlib import Path

GEMM = 1
PAGE = 64  # beats
ROW = 4  # beats of a row of A that the engine keeps


def layout(m, n, k):
    """The beats at which A, B and C are."""
    align = lambda beats: -(-beats // 64) * 64
    b = align(m * k // 64)
    return 0, b, b + align(n * k // 64)


def compile(m, n, k):
    """One command: the engine takes B past each row of A."""
    row = k // 64
    assert layout(m, n, k) == (0, PAGE, 2 * PAGE), "A and B are not a page each"
    assert 4 * m * n <= 4 * 64 * PAGE, "C is of more than 4 pages"
    assert row <= ROW, "a row of A does not fit in the engine"
    assert n * row % 16 == 0, "B is not of 4 bursts at the least, each of 4 beats"
    bursts = n * row // 4
    return [GEMM | row - 1 << 4 | bursts - 1 << 8 | (m + 1) * row - 1 << 16]


def main():
    sw = Path(__file__).resolve().parent
    for shape in (sw.parent / "tests/shapes.txt").read_text().split():
        program = compile(*map(int, shape.split("x")))
        (sw / f"{shape}.hex").write_text("".join(f"{command:016x}\n" for command in program))


if __name__ == "__main__":
    main()
