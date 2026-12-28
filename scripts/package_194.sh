#!/usr/bin/env bash
# 在 Linux 编译机上构建 ARM64 程序，并只打包可发布文件。
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
cross=${ARM_GNU_BIN:-/opt/cross-toolchain/arm-gnu-toolchain-13.2.Rel1-x86_64-aarch64-none-linux-gnu/bin}
export CC_aarch64_unknown_linux_gnu="$cross/aarch64-none-linux-gnu-gcc"
export AR_aarch64_unknown_linux_gnu="$cross/aarch64-none-linux-gnu-ar"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$CC_aarch64_unknown_linux_gnu"
export CARGO_TARGET_DIR=target
"$CC_aarch64_unknown_linux_gnu" -dumpmachine | grep -q '^aarch64'
cargo +1.96.0 build --release --locked --target aarch64-unknown-linux-gnu -j 6 "$@"
mkdir -p reports
stage=$(mktemp -d reports/pkg194.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
install -m 700 target/aarch64-unknown-linux-gnu/release/ug-agent-sessiond "$stage/"
install -m 600 config/service.example.toml "$stage/"
(
  cd "$stage"
  sha256sum ug-agent-sessiond service.example.toml > SHA256SUMS
  tar -czf bundle.tar.gz ug-agent-sessiond service.example.toml SHA256SUMS
  sha256sum -c SHA256SUMS
  cat SHA256SUMS
)
mv "$stage/bundle.tar.gz" reports/session-194.tar.gz
sha256sum reports/session-194.tar.gz
