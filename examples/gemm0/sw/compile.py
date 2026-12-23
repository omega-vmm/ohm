#!/usr/bin/env python3
"""gemm0's compiler: writes a program for each shape of tests/shapes.txt,
sw/MxNxK.hex, of a 64-bit command a line. rtl/gemm0.sv says what each command does.

The programs are what is run and graded, so run this again after a change.

C = A B, of int8 A (M x K) and B (K x N) into int32 C (M x N). In the engine's
memory, each at the next multiple of 4096 bytes: A by rows, B by columns, then
C by rows. M is up to 64, N 16, 32, 48 or 64, K 64, 128, 192 or 256, and A
and B are 4096 bytes each at the most. A beat is 64 bytes."""

from pathlib import Path

PAD = 256  # beats of scratchpad
SUMS = 16
HALT, LOAD, MAC, STORE = range(4)


def layout(m, n, k):
    """The beats at which A, B and C are."""
    align = lambda beats: -(-beats // 64) * 64
    b = align(m * k // 64)
    return 0, b, b + align(n * k // 64)


def load(pad, host):
    return LOAD | pad << 8 | host << 16


def mac(total, a, b):
    return MAC | total << 4 | a << 8 | b << 16


def store(host):
    return STORE | host << 16


def compile(m, n, k):
    """B's columns stay in the scratchpad, and A's rows come through it."""
    a, b, c = layout(m, n, k)
    beats = k // 64
    assert (n + 1) * beats <= PAD, "B does not fit in the scratchpad"
    row = n * beats
    program = [load(i, b + i) for i in range(n * beats)]
    for i in range(m):
        program += [load(row + x, a + i * beats + x) for x in range(beats)]
        for block in range(n // SUMS):
            for j in range(SUMS):
                column = (block * SUMS + j) * beats
                program += [mac(j, row + x, column + x) for x in range(beats)]
            program.append(store(c + i * (n // SUMS) + block))
    return program + [HALT]


def main():
    sw = Path(__file__).resolve().parent
    for shape in (sw.parent / "tests/shapes.txt").read_text().split():
        program = compile(*map(int, shape.split("x")))
        (sw / f"{shape}.hex").write_text("".join(f"{command:016x}\n" for command in program))


if __name__ == "__main__":
    main()
