#!/usr/bin/env bash
# Source in WSL before cargo: Linux-FS target dir + linker override (user's cargo config wants clang/lld).
source ~/.sharezone-env
export CARGO_TARGET_DIR=~/sz/target-main
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
export RUSTFLAGS=""
