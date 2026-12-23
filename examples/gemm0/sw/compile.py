#!/usr/bin/env python3
"""gemm0's compiler: compile.py M N K writes the program for that shape to
stdout, of a 64-bit command a line, in hex. rtl/gemm0.sv says what each command
does. Whoever has matrices to multiply runs it, the tests among them.

C = A B, of int8 A (M x K) and B (K x N) into int32 C (M x N). In the engine's
memory, each at the next multiple of 4096 bytes: A by rows, B by columns, then
C by rows, and the program. A beat is 64 bytes.

It is for any M of 1 to 128, N a multiple of 16 to 128 and K one of 64 to 512,
of which (N + 1) K is 16384 at most."""

import sys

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


if __name__ == "__main__":
    for command in compile(*map(int, sys.argv[1:])):
        print(f"{command:016x}")
