/* SPDX-License-Identifier: GPL-2.0 OR MIT */
/*
 * gemm0's interface to userspace. Each /dev/gemmN has one memory of
 * GEMM_SIZE bytes, its engine's, which pread and pwrite copy from and to, and
 * GEMM_RUN runs the program at a beat, 64 bytes, of it.
 */
#ifndef GEMM_H
#define GEMM_H

#include <linux/ioctl.h>
#include <linux/types.h>

#define GEMM_SIZE (1 << 20)
#define GEMM_RUN _IOW('G', 0, __u32)

#endif
