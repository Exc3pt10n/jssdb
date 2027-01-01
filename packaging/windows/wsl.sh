#!/usr/bin/env bash
# For .github/workflows/windows-setup.yml: builds the setup in a fresh Ubuntu 24.04 on Windows (WSL).
set -euo pipefail
case $1 in
  tools)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -q
    apt-get install -y -q --no-install-recommends \
      ca-certificates clang curl gcc gcc-mingw-w64-x86-64 git libc6-dev lld llvm mingw-w64-x86-64-dev python3
    curl -sSfL https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init -o /tmp/rustup-init
    chmod +x /tmp/rustup-init
    /tmp/rustup-init -y --profile minimal --default-toolchain "$RUSTUP_TOOLCHAIN" --target x86_64-pc-windows-gnu
    ;;
  build)
    # build FOLDER [BRANCH], in the file system of Linux, which is much faster for this than a drive of Windows.
    git config --global --add safe.directory '*'
    git clone -q ${3:+--branch "$3"} "file://$PWD" "/root/jssdb${3:+-$3}"
    cd "/root/jssdb${3:+-$3}"
    PATH=$HOME/.cargo/bin:$PATH packaging/windows/build.sh "$2"
    ;;
esac
